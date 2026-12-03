// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! ASIO output (Windows): the chosen driver plays the mix on its outputs, in pairs (the master on the pair it is
//! set to, a mixer track on its own: spec audio/track-io.md §2.1), at the buffer length chosen on the Audio page when it
//! takes it, else the one set in its own panel (`control_panel`). Its inputs open with the outputs (full duplex):
//! the same callback hands them to the mixer tracks that hear them (`super::input_ring`) and to the capture while One-click
//! audio recording records (`crate::capture`; spec: ui/one-click-recording.md §2).
//!
//! The driver is loaded by name through asio-sys, which builds the ASIO SDK's host files (`asiosdk`). cpal's ASIO host
//! is not used: it finds a driver by loading every driver listed before it, and one whose hardware is missing may
//! show an error box for it. A driver is loaded, used and unloaded on the audio thread only; listing them (`drivers`)
//! reads the registry and loads none.
// spec: audio/devices.md

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use asio_sys as sys;

use super::{input_ring, Errors, Mix};

static ASIO: OnceLock<sys::Asio> = OnceLock::new();

fn asio() -> &'static sys::Asio {
    ASIO.get_or_init(sys::Asio::new)
}

/// The installed drivers' names, in the registry's order (none is loaded: any thread may ask).
pub fn drivers() -> Vec<String> {
    asio().driver_names()
}

/// The open driver, playing the mix; dropping it stops the driver and unloads it.
pub struct AsioOut {
    driver: sys::Driver,
    callback: sys::BufferCallbackId,
    events: sys::DriverEventCallbackId,
}

impl Drop for AsioOut {
    fn drop(&mut self) {
        let _ = self.driver.stop();
        // The mix, and the sources in it, go with the callback (on this thread: the driver no longer calls it).
        self.driver.remove_callback(self.callback);
        input_ring().open(0, 0);
        self.driver.remove_event_callback(self.events);
        let _ = self.driver.dispose_buffers();
        // Then `driver` itself: the driver exits and is unloaded.
    }
}

/// What a driver opened as.
pub struct Opened {
    pub out: AsioOut,
    pub rate: u32,
    /// Its buffer length, and the lengths it takes.
    pub frames: u32,
    pub buffers: (u32, u32),
    pub channels: u16,
    /// Inputs open (0: none, or the driver refused them).
    pub inputs: u16,
    /// The driver's names for the outputs and inputs open.
    pub out_names: Vec<String>,
    pub in_names: Vec<String>,
    /// The rates of `audio_cfg::RATES` and the lengths of `audio_cfg::BUFFERS` it takes.
    pub rates: Vec<u32>,
    pub sizes: Vec<u32>,
    /// Its output and input latencies, frames (`ASIOGetLatencies`).
    pub latency: Option<u32>,
    pub input_latency: Option<u32>,
}

/// Bound memory and real-time work for a driver reporting an unreasonable channel count.
const MAX_CHANNELS: i32 = 256;
const LEGACY_INPUTS: usize = 8;
const LEGACY_OUTPUTS: usize = 16;

/// Try the full layout first, preserving input and output routes when an older driver rejects the wider duplex layout.
fn layouts(inputs: usize, outputs: usize) -> [(usize, usize); 6] {
    let old_inputs = inputs.min(LEGACY_INPUTS);
    let old_outputs = outputs.min(LEGACY_OUTPUTS);
    [(inputs, outputs), (old_inputs, outputs), (inputs, old_outputs), (old_inputs, old_outputs), (0, outputs), (0, old_outputs)]
}

/// Loads driver `name` and plays `mix` on it: at `rate` when the driver takes it (else its own), at `buffer` frames
/// when it takes that (else its own, the length set in its panel). Overloads and requests to be reset (a buffer length
/// changed in its panel) go to `errors`. An error says why in a few words, for "Couldn't open <driver>: <why>".
pub fn open(name: &str, rate: Option<u32>, buffer: Option<u32>, mut mix: Mix, errors: Errors) -> Result<Opened, String> {
    if !drivers().iter().any(|d| d == name) {
        return Err("not installed".into());
    }
    let driver = asio().load_driver(name).map_err(|e| match e {
        sys::LoadDriverError::LoadDriverFailed => "in use by another program, or its device is missing".to_string(),
        sys::LoadDriverError::DriverAlreadyExists => "another ASIO driver is open".to_string(),
        sys::LoadDriverError::InitializationFailed(e) => format!("the driver did not start ({e})"),
    })?;
    let rates = crate::audio_cfg::RATES.into_iter().filter(|&r| driver.can_sample_rate(f64::from(r)).unwrap_or(false)).collect();
    let now = driver.sample_rate().unwrap_or(0.0);
    if let Some(r) = rate.map(f64::from).filter(|&r| (now - r).abs() >= 1.0) {
        if driver.can_sample_rate(r).unwrap_or(false) {
            let _ = driver.set_sample_rate(r);
        }
    }
    let mut now = driver.sample_rate().map_err(|e| e.to_string())?;
    if now < 1.0 {
        // Some drivers know no rate until one is set.
        let _ = driver.set_sample_rate(f64::from(rate.unwrap_or(48000)));
        now = driver.sample_rate().map_err(|e| e.to_string())?;
    }
    if now < 1.0 {
        return Err("the driver has no sample rate".into());
    }
    let counts = driver.channels().map_err(|e| e.to_string())?;
    let output_channels = channels(counts.outs, false);
    let input_channels = channels(counts.ins, true);
    let outputs = match output_channels.len() {
        0 => return Err("the driver has no supported PCM outputs".into()),
        1 => 1,
        n => n / 2 * 2,
    };
    let range = driver.buffersize_range().map_err(|e| e.to_string())?;
    let sizes = sizes(&range);
    // A length it refuses after all: its own.
    let ask = buffer.filter(|b| sizes.contains(b)).map(|b| b as i32);
    let prepare = |ins: usize, outs: usize, ask: Option<i32>| {
        let input = if ins == 0 { None } else { driver.prepare_input_stream(None, ins, ask)?.input };
        let streams = driver.prepare_output_stream(input, outs, ask)?;
        let output = streams.output.as_ref();
        let input = streams.input.as_ref();
        let aligned = input.zip(output).is_none_or(|(i, o)| i.buffer_size == o.buffer_size);
        if !usable(output, outs) || !usable(input, ins) || !aligned {
            return Err(sys::AsioError::HardwareMalfunction);
        }
        Ok(streams)
    };
    let choices = layouts(input_channels.len(), outputs);
    let mut streams = Err(sys::AsioError::NoDrivers);
    'layout: for (i, &(ins, outs)) in choices.iter().enumerate() {
        if choices[..i].contains(&(ins, outs)) {
            continue;
        }
        for length in ask.into_iter().map(Some).chain([None]) {
            streams = prepare(ins, outs, length);
            if streams.is_ok() {
                break 'layout;
            }
        }
    }
    let streams = streams.map_err(|e| e.to_string())?;
    let stream = streams.output.ok_or("the driver made no output buffers")?;
    let frames = stream.buffer_size.max(1) as usize;
    let out_halves = halves(&stream.buffer_infos, &output_channels);
    let in_halves = streams.input.map_or_else(Vec::new, |input| halves(&input.buffer_infos, &input_channels));
    let outputs = out_halves.len();
    let inputs = in_halves.len();
    let out_names = output_channels.into_iter().take(outputs).map(|c| c.name).collect();
    let in_names = input_channels.into_iter().take(inputs).map(|c| c.name).collect();
    let width = 2 * (outputs / 2).max(1);
    mix.set_width_for_device((outputs / 2).max(1), frames);
    let input = input_ring().open(inputs, frames);
    let callback = driver.add_callback(move |info| {
        let half = (info.buffer_index & 1) as usize;
        // Feed mixer monitoring and the independent One-click recording path.
        if let Some(input) = &input {
            let at = |ch: usize, f: usize| {
                let Some(b) = in_halves.get(ch) else { return 0.0 };
                let bytes = b.format.bytes();
                let p = b.addresses[half] as *const u8;
                // Safety: the driver holds `frames` samples in this channel's reported format.
                let raw = unsafe { std::slice::from_raw_parts(p.add(f * bytes), bytes) };
                decode(raw, b.format, b.big_endian)
            };
            input.push(frames, at);
            let cap = crate::capture::capture();
            if cap.on() {
                cap.push(frames, at);
            }
        }
        let sum = mix.block(frames);
        let mono = out_halves.len() == 1;
        for (ch, b) in out_halves.iter().enumerate() {
            let side = if mono { Side::Both } else { Side::One(ch) };
            // Safety: the driver holds `frames` samples of this channel's reported format until AsioOut drops.
            unsafe { write(b.addresses[half] as *mut u8, sum, width, side, frames, b.format, b.big_endian) };
        }
    });
    // Drivers may ask to be reset while they start; that is not a reason to open them anew.
    let started = Arc::new(AtomicBool::new(false));
    let events = driver.add_event_callback({
        let started = started.clone();
        move |e| {
            use sys::AsioMessageSelectors::*;
            let on = started.load(Ordering::Acquire);
            match e {
                // The messages this host takes besides the ones asio-sys answers for itself.
                sys::AsioDriverEvent::Message { selector: kAsioSelectorSupported, value } => value == kAsioOverload as i32,
                sys::AsioDriverEvent::Message { selector: kAsioResetRequest, .. } if on => {
                    errors.fail("the driver asked to be reset".into());
                    true
                }
                sys::AsioDriverEvent::Message { selector: kAsioResyncRequest, .. } if on => {
                    errors.fail("the driver lost its sync".into());
                    true
                }
                sys::AsioDriverEvent::Message { selector: kAsioOverload, .. } => {
                    errors.xrun();
                    true
                }
                sys::AsioDriverEvent::SampleRateChanged(r) if on && (r - now).abs() >= 1.0 => {
                    errors.fail(format!("the driver changed to {r} Hz"));
                    false
                }
                _ => false,
            }
        }
    });
    let out = AsioOut { driver, callback, events };
    out.driver.start().map_err(|e| e.to_string())?;
    started.store(true, Ordering::Release);
    let buffers = (range.min.max(1) as u32, range.max.max(1) as u32);
    let lat = out.driver.latencies().ok();
    let latency = lat.as_ref().map(|l| l.output).filter(|&l| l > 0).map(|l| l as u32);
    let input_latency = lat.map(|l| l.input).filter(|&l| l > 0 && inputs > 0).map(|l| l as u32);
    Ok(Opened { out, rate: now.round() as u32, frames: frames as u32, buffers, channels: outputs as u16, inputs: inputs as u16, out_names, in_names, rates, sizes, latency, input_latency })
}

/// A driver may refuse a width or return unusable native pointers. Reject it before the callback can access it.
fn usable(stream: Option<&sys::AsioStream>, count: usize) -> bool {
    match stream {
        None => count == 0,
        Some(s) => {
            s.buffer_size > 0 && s.buffer_infos.len() == count
                && s.buffer_infos.iter().all(|info| {
                    let addresses = info.buffers;
                    addresses.into_iter().all(|p| !p.is_null())
                })
        }
    }
}

/// The lengths of `audio_cfg::BUFFERS` a driver takes: within its range, and a power of two or a whole number of steps
/// past its smallest as it says (`ASIOGetBufferSize`'s granularity; asio-sys gives -1, powers of two, as `Only`). A
/// driver with one length (its smallest is its largest, or no granularity): none, its own being the one.
fn sizes(r: &sys::BufferSizeRange) -> Vec<u32> {
    let (min, max) = (r.min.max(1) as u32, r.max.max(1) as u32);
    let takes = |b: u32| match r.preferred {
        sys::BufferPreference::Only(_) => b.is_power_of_two(),
        sys::BufferPreference::Preferred(_) => false,
        sys::BufferPreference::Stepped { step, .. } => (b - min) % step.max(1) == 0,
    };
    if min >= max {
        return Vec::new();
    }
    crate::audio_cfg::BUFFERS.into_iter().filter(|&b| (min..=max).contains(&b) && takes(b)).collect()
}

/// Opens the open driver's own settings window (the driver's panel: its buffer length, its device). A buffer length
/// changed there comes back as a request to be reset, which opens the driver anew.
pub fn control_panel() -> Result<(), String> {
    unsafe extern "C" {
        // `ASIOError ASIOControlPanel(void)` in the SDK's common/asio.cpp, which asio-sys builds and links; it has C++
        // linkage, hence the MSVC name.
        #[link_name = "\u{1}?ASIOControlPanel@@YAJXZ"]
        fn asio_control_panel() -> i32;
    }
    if asio().loaded_driver().is_none() {
        return Err("no ASIO driver is open".into());
    }
    // Safety: a driver is loaded (on this thread, the one that drives it).
    match unsafe { asio_control_panel() } {
        0 => Ok(()),
        -1000 => Err("the driver has no panel".into()),
        e => Err(format!("the driver's panel did not open (error {e})")),
    }
}

struct Channel {
    name: String,
    format: Format,
    big_endian: bool,
}

/// Describe the contiguous PCM channels ASIOCreateBuffers can open by index. A channel of unknown format cannot
/// safely be accessed using its neighbor's sample stride.
fn channels(count: i32, input: bool) -> Vec<Channel> {
    (0..count.clamp(0, MAX_CHANNELS)).map_while(|index| channel(index, input)).collect()
}

fn channel(index: i32, input: bool) -> Option<Channel> {
    #[repr(C)]
    struct ChannelInfo {
        channel: i32,
        is_input: i32,
        is_active: i32,
        channel_group: i32,
        sample_type: i32,
        name: [std::ffi::c_char; 32],
    }
    const _: () = assert!(std::mem::size_of::<ChannelInfo>() == 52);
    unsafe extern "C" {
        // `ASIOError ASIOGetChannelInfo(ASIOChannelInfo *info)` in the SDK's common/asio.cpp, as `control_panel`'s.
        #[link_name = "\u{1}?ASIOGetChannelInfo@@YAJPEAUASIOChannelInfo@@@Z"]
        fn asio_get_channel_info(info: *mut ChannelInfo) -> i32;
    }
    let mut info = ChannelInfo { channel: index, is_input: input.into(), is_active: 0, channel_group: 0, sample_type: 0, name: [0; 32] };
    // Safety: the caller holds the driver on this thread, and `info` matches the SDK's layout.
    if unsafe { asio_get_channel_info(&mut info) } != 0 {
        return None;
    }
    let (format, big_endian) = Format::of(info.sample_type)?;
    let bytes: Vec<u8> = info.name.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    let mut name = String::from_utf8_lossy(&bytes).trim().to_string();
    if name.is_empty() {
        name = format!("{} {}", if input { "In" } else { "Out" }, index + 1);
    }
    Some(Channel { name, format, big_endian })
}

/// The two device buffer halves for a channel. Each channel can have its own PCM representation.
struct Halves {
    addresses: [usize; 2],
    format: Format,
    big_endian: bool,
}

fn halves(infos: &[sys::AsioBufferInfo], channels: &[Channel]) -> Vec<Halves> {
    infos.iter().zip(channels).map(|(b, c)| Halves {
        addresses: b.buffers.map(|p| p as usize),
        format: c.format,
        big_endian: c.big_endian,
    }).collect()
}

/// How a driver takes its samples (`ASIOSampleType`): an integer of `bits` in a word of `bytes`, or a float; each
/// either way round (`big`: most significant byte first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Int { bytes: usize, bits: u32 },
    F32,
    F64,
}

impl Format {
    fn of(raw: i32) -> Option<(Format, bool)> {
        use sys::AsioSampleType::*;
        let int = |bytes, bits| Format::Int { bytes, bits };
        Some(match raw {
            value if value == ASIOSTInt16LSB as i32 => (int(2, 16), false),
            value if value == ASIOSTInt24LSB as i32 => (int(3, 24), false),
            value if value == ASIOSTInt32LSB as i32 => (int(4, 32), false),
            value if value == ASIOSTInt32LSB16 as i32 => (int(4, 16), false),
            value if value == ASIOSTInt32LSB18 as i32 => (int(4, 18), false),
            value if value == ASIOSTInt32LSB20 as i32 => (int(4, 20), false),
            value if value == ASIOSTInt32LSB24 as i32 => (int(4, 24), false),
            value if value == ASIOSTFloat32LSB as i32 => (Format::F32, false),
            value if value == ASIOSTFloat64LSB as i32 => (Format::F64, false),
            value if value == ASIOSTInt16MSB as i32 => (int(2, 16), true),
            value if value == ASIOSTInt24MSB as i32 => (int(3, 24), true),
            value if value == ASIOSTInt32MSB as i32 => (int(4, 32), true),
            value if value == ASIOSTInt32MSB16 as i32 => (int(4, 16), true),
            value if value == ASIOSTInt32MSB18 as i32 => (int(4, 18), true),
            value if value == ASIOSTInt32MSB20 as i32 => (int(4, 20), true),
            value if value == ASIOSTInt32MSB24 as i32 => (int(4, 24), true),
            value if value == ASIOSTFloat32MSB as i32 => (Format::F32, true),
            value if value == ASIOSTFloat64MSB as i32 => (Format::F64, true),
            _ => return None,
        })
    }

    fn bytes(self) -> usize {
        match self {
            Format::Int { bytes, .. } => bytes,
            Format::F32 => 4,
            Format::F64 => 8,
        }
    }
}

/// One sample (clipped to ±1) as the driver takes it, into `out` (`format.bytes()` long).
fn encode(x: f32, format: Format, big: bool, out: &mut [u8]) {
    let x = x.clamp(-1.0, 1.0);
    let mut b = [0u8; 8];
    match format {
        Format::Int { bits, .. } => {
            let full = ((1i64 << (bits - 1)) - 1) as f64;
            b = ((f64::from(x) * full).round() as i64).to_le_bytes();
        }
        Format::F32 => b[..4].copy_from_slice(&x.to_le_bytes()),
        Format::F64 => b = f64::from(x).to_le_bytes(),
    }
    let b = &mut b[..format.bytes()];
    if big {
        b.reverse();
    }
    out.copy_from_slice(b);
}

/// One sample from the driver's `format` (`bytes` long) as a float.
fn decode(b: &[u8], format: Format, big: bool) -> f32 {
    let mut w = [0u8; 8];
    let n = format.bytes();
    w[..n].copy_from_slice(&b[..n]);
    if big {
        w[..n].reverse();
    }
    match format {
        Format::Int { bytes, bits } => {
            // Sign-extend the word, then scale by the bits used (low bits of the word).
            let shift = 64 - 8 * bytes as u32;
            let v = (i64::from_le_bytes(w) << shift) >> shift;
            let full = ((1i64 << (bits - 1)) - 1) as f64;
            (v as f64 / full) as f32
        }
        Format::F32 => f32::from_le_bytes([w[0], w[1], w[2], w[3]]),
        Format::F64 => f64::from_le_bytes(w) as f32,
    }
}

/// Which of the mix an output gets: its own channel, or the first pair's sides summed and halved (a driver with one
/// output).
#[derive(Clone, Copy)]
enum Side {
    One(usize),
    Both,
}

/// Writes `side` of `mix` (interleaved, `width` channels) into a driver buffer of `frames` samples.
///
/// Safety: `dst` holds `frames` samples of `format`, and nothing else uses it meanwhile.
unsafe fn write(dst: *mut u8, mix: &[f32], width: usize, side: Side, frames: usize, format: Format, big: bool) {
    let n = format.bytes();
    let out = unsafe { std::slice::from_raw_parts_mut(dst, frames * n) };
    for (i, s) in out.chunks_exact_mut(n).enumerate() {
        let x = match side {
            Side::One(ch) => mix[width * i + ch],
            Side::Both => 0.5 * (mix[width * i] + mix[width * i + 1]),
        };
        encode(x, format, big, s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(x: f32, t: sys::AsioSampleType) -> Vec<u8> {
        let (f, big) = Format::of(t as i32).expect("a format we write");
        let mut out = vec![0; f.bytes()];
        encode(x, f, big, &mut out);
        out
    }

    /// Each sample format the drivers use, either way round, full scale and clipped.
    #[test]
    fn samples_are_written_as_the_driver_takes_them() {
        use sys::AsioSampleType::*;
        assert_eq!(bytes(1.0, ASIOSTInt16LSB), [0xff, 0x7f]);
        assert_eq!(bytes(-1.0, ASIOSTInt16LSB), [0x01, 0x80]);
        assert_eq!(bytes(4.0, ASIOSTInt16MSB), [0x7f, 0xff], "clipped");
        assert_eq!(bytes(0.5, ASIOSTInt24LSB), [0x00, 0x00, 0x40]);
        assert_eq!(bytes(-1.0, ASIOSTInt24MSB), [0x80, 0x00, 0x01]);
        assert_eq!(bytes(1.0, ASIOSTInt32LSB), i32::MAX.to_le_bytes());
        assert_eq!(bytes(-1.0, ASIOSTInt32LSB), (-i32::MAX).to_le_bytes());
        // 24 bits in a 32-bit word, in its low bits.
        assert_eq!(bytes(1.0, ASIOSTInt32LSB24), 0x7f_ffffi32.to_le_bytes());
        assert_eq!(bytes(-1.0, ASIOSTInt32LSB16), (-0x7fffi32).to_le_bytes());
        assert_eq!(bytes(0.25, ASIOSTFloat32LSB), 0.25f32.to_le_bytes());
        assert_eq!(bytes(0.25, ASIOSTFloat32MSB), 0.25f32.to_be_bytes());
        assert_eq!(bytes(-0.5, ASIOSTFloat64LSB), (-0.5f64).to_le_bytes());
        assert_eq!(Format::of(ASIOSTDSDInt8LSB1 as i32), None, "DSD is not written");
    }

    /// Input samples read back as written, every format either way round.
    #[test]
    fn samples_are_read_as_the_driver_gives_them() {
        use sys::AsioSampleType::*;
        for t in [ASIOSTInt16LSB, ASIOSTInt24MSB, ASIOSTInt32LSB, ASIOSTInt32LSB24, ASIOSTInt32MSB16, ASIOSTFloat32MSB, ASIOSTFloat64LSB] {
            let t = t as i32;
            let (f, big) = Format::of(t).expect("a format");
            for x in [0.5f32, -0.25, -1.0, 0.0] {
                let mut b = vec![0; f.bytes()];
                encode(x, f, big, &mut b);
                assert!((decode(&b, f, big) - x).abs() < 1e-4, "{t:?} {x}");
            }
        }
    }

    /// A buffer gets its channel of the mix; a driver's only output gets both sides, halved.
    #[test]
    fn a_buffer_gets_its_side() {
        let mix = [0.5, -0.5, 0.25, 0.75];
        let mut buf = [0u8; 8];
        unsafe { write(buf.as_mut_ptr(), &mix, 2, Side::One(1), 2, Format::F32, false) };
        assert_eq!(buf[..4], (-0.5f32).to_le_bytes());
        assert_eq!(buf[4..], 0.75f32.to_le_bytes());
        unsafe { write(buf.as_mut_ptr(), &mix, 2, Side::Both, 2, Format::F32, false) };
        assert_eq!(buf[..4], 0.0f32.to_le_bytes());
        assert_eq!(buf[4..], 0.5f32.to_le_bytes());
        // Two pairs: output 3 is the second pair's left.
        let wide = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        unsafe { write(buf.as_mut_ptr(), &wide, 4, Side::One(2), 2, Format::F32, false) };
        assert_eq!(buf[..4], 0.3f32.to_le_bytes());
        assert_eq!(buf[4..], 0.7f32.to_le_bytes());
    }

    #[test]
    fn wide_layout_keeps_narrow_duplex_ahead_of_output_only() {
        assert_eq!(layouts(32, 24), [(32, 24), (8, 24), (32, 16), (8, 16), (0, 24), (0, 16)]);
    }

    #[test]
    fn higher_output_buffers_use_their_own_pcm_formats() {
        let width = 24;
        let mut mix = [0.0; 48];
        mix[20] = 0.25;
        mix[width + 20] = -0.125;
        mix[21] = 0.5;
        mix[width + 21] = -0.5;
        let mut float = [0u8; 8];
        let mut integer = [0u8; 4];
        unsafe {
            write(float.as_mut_ptr(), &mix, width, Side::One(20), 2, Format::F32, false);
            write(integer.as_mut_ptr(), &mix, width, Side::One(21), 2, Format::Int { bytes: 2, bits: 16 }, true);
        }
        assert_eq!(&float[..4], &0.25f32.to_le_bytes());
        assert_eq!(&float[4..], &(-0.125f32).to_le_bytes());
        assert_eq!(integer, [0x40, 0, 0xc0, 0]);
    }

    /// The buffer lengths offered for a driver: those of the usual list it takes.
    #[test]
    fn a_driver_offers_the_lengths_it_takes() {
        use sys::BufferPreference::*;
        let range = |min, max, preferred| sys::BufferSizeRange { min, max, preferred };
        assert_eq!(sizes(&range(64, 2048, Stepped { preferred: 512, step: 8 })), [64, 128, 256, 512, 1024, 2048]);
        assert_eq!(sizes(&range(96, 2048, Stepped { preferred: 512, step: 32 })), [128, 256, 512, 1024, 2048]);
        assert_eq!(sizes(&range(100, 1000, Only(256))), [128, 256, 512], "powers of two");
        assert_eq!(sizes(&range(512, 512, Preferred(512))), [] as [u32; 0], "its own only");
        assert_eq!(sizes(&range(256, 2048, Preferred(512))), [] as [u32; 0], "no granularity: its own only");
    }
}
