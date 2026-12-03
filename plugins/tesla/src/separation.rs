// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Additive decomposition using harmonic/percussive median filters after Fitzgerald (DAFx 2010), followed by
//! low-frequency and spatial harmonic masks. The centered, pitch-tracked voice estimate is Tesla's own design.

use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::sample::{Format, Sample};
use crate::spectral::{frame_size, Stft};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stem {
    #[default]
    Voice,
    Bass,
    Percussion,
    Rest,
}

impl Stem {
    pub const ALL: [Self; 4] = [Self::Voice, Self::Bass, Self::Percussion, Self::Rest];

    pub fn name(self) -> &'static str {
        match self {
            Self::Voice => "Voice estimate",
            Self::Bass => "Bass",
            Self::Percussion => "Percussion",
            Self::Rest => "Other",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Four temporary WAVs. Analysis retains only a bounded section of spectra and separated PCM in memory.
pub(crate) struct Prepared {
    dir: PathBuf,
    files: [PathBuf; 4],
    channels: usize,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temporary_directory() -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("lemon-tesla-stems-{}-{id}", std::process::id()));
        match std::fs::create_dir(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
            Ok(()) => return Ok(path),
        }
    }
}

impl Prepared {
    pub fn analyze(sample: &Sample, from: usize, to: usize, cancel: &AtomicBool) -> io::Result<Self> {
        if from >= to || to > sample.frames() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Select audio to separate"));
        }
        let dir = temporary_directory()?;
        let files = Stem::ALL.map(|s| dir.join(format!("{}.wav", s.name())));
        let channels = sample.channels();
        let separated = Self { dir, files, channels };
        let mut writers = separated.files.iter().map(|path| {
            let mut out = BufWriter::new(std::fs::File::create_new(path)?);
            write_header(&mut out, sample.rate, channels, to - from)?;
            Ok(out)
        }).collect::<io::Result<Vec<_>>>()?;
        render(sample, from, to, cancel, |part| {
            for (stem, writer) in part.iter().zip(&mut writers) {
                for frame in 0..stem[0].len() {
                    for channel in stem {
                        writer.write_all(&channel[frame].to_le_bytes())?;
                    }
                }
            }
            Ok(())
        })?;
        for writer in &mut writers {
            writer.flush()?;
        }
        Ok(separated)
    }

    pub fn sample(&self, stem: Stem) -> io::Result<Sample> {
        let sample = os_engine::sample::load(&self.files[stem.index()]).map_err(io::Error::other)?;
        let ch = if self.channels == 1 { vec![sample.left] } else { vec![sample.left, sample.right] };
        Ok(Sample::from_channels(sample.rate, ch, Format::Float32))
    }

    /// Copies the set to a new directory beside the chosen path. Partial failures remove the new set.
    pub fn export(&self, requested: &Path) -> io::Result<PathBuf> {
        let parent = requested.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let name = requested.file_stem().and_then(|s| s.to_str()).unwrap_or("Sample");
        let target = (1..).find_map(|i| {
            let suffix = if i == 1 { " stems".to_owned() } else { format!(" stems {i}") };
            let mut end = name.len().min(255 - suffix.len());
            while !name.is_char_boundary(end) {
                end -= 1;
            }
            let target = parent.join(format!("{}{suffix}", &name[..end]));
            match std::fs::create_dir(&target) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
                Ok(()) => Some(Ok(target)),
            }
        }).unwrap()?;
        let result = self.files.iter().try_for_each(|source| {
            let name = source.file_name().expect("generated stem name");
            std::fs::copy(source, target.join(name)).map(|_| ())
        });
        if let Err(e) = result {
            let _ = std::fs::remove_dir_all(&target);
            return Err(e);
        }
        Ok(target)
    }
}

fn write_header(w: &mut impl Write, rate: u32, channels: usize, frames: usize) -> io::Result<()> {
    let bytes = u32::try_from(frames).ok().and_then(|n| n.checked_mul(4 * channels as u32))
        .filter(|&len| len <= u32::MAX - 36)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The selected range exceeds the WAV size limit"))?;
    let block = channels as u16 * 4;
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + bytes).to_le_bytes())?;
    w.write_all(b"WAVEfmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&3u16.to_le_bytes())?;
    w.write_all(&(channels as u16).to_le_bytes())?;
    w.write_all(&rate.to_le_bytes())?;
    w.write_all(&rate.saturating_mul(u32::from(block)).to_le_bytes())?;
    w.write_all(&block.to_le_bytes())?;
    w.write_all(&32u16.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&bytes.to_le_bytes())
}

type Part = [Vec<Vec<f32>>; 4];

/// The time median and pitch detector get source context on both sides of each block. Consecutive context ranges
/// start on the same hop grid, so the masks use the same analysis coordinates on their shared boundaries.
fn render(
    sample: &Sample,
    from: usize,
    to: usize,
    cancel: &AtomicBool,
    mut receive: impl FnMut(Part) -> io::Result<()>,
) -> io::Result<()> {
    let n = frame_size(sample.rate);
    let hop = n / 4;
    let step = (sample.rate as usize * 4).div_ceil(hop).max(1) * hop;
    let context = 4 * n;
    for a in (from..to).step_by(step) {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Separation cancelled"));
        }
        let b = (a + step).min(to);
        let lo = a.saturating_sub(context) / hop * hop;
        let hi = (b + context).min(sample.frames());
        let source: Vec<_> = sample.ch.iter().map(|c| &c[lo..hi]).collect();
        receive(separate(&source, sample.rate, n, a - lo, b - lo))?;
    }
    Ok(())
}

fn median(scratch: &mut [f32; 17], values: impl Iterator<Item = f32>) -> f32 {
    let mut n = 0;
    for value in values {
        scratch[n] = value;
        n += 1;
    }
    *scratch[..n].select_nth_unstable_by(n / 2, f32::total_cmp).1
}

fn voice_pitches(source: &[&[f32]], rate: u32, n: usize, frames: usize) -> Vec<Option<f64>> {
    let stride = (rate / 12_000).max(1) as usize;
    let speed = rate / stride as u32;
    let left = source[0].chunks_exact(stride);
    let right = source.last().unwrap().chunks_exact(stride);
    // Two simple high-pass stages reduce the influence of bass over the pitch estimate.
    let lowpass = 1.0 - (-std::f64::consts::TAU * 155.0 / f64::from(speed.max(1))).exp() as f32;
    let mut low = [0.0; 2];
    let mid: Vec<_> = left.zip(right).map(|(l, r)| {
        let mut v = l.iter().zip(r).map(|(&l, &r)| 0.5 * (l + r)).sum::<f32>() / stride as f32;
        for avg in &mut low {
            *avg += (v - *avg) * lowpass;
            v -= *avg;
        }
        v
    }).collect();
    let half = (speed as usize / 43).max(4);
    (0..frames).map(|t| {
        let center = ((t * (n / 4)).saturating_sub(n / 2) / stride).min(mid.len());
        let a = center.saturating_sub(half);
        let b = (center + half).min(mid.len());
        os_dsp::pitch::yin(&mid[a..b], speed).filter(|f| (115.0..=1100.0).contains(f))
    }).collect()
}

fn separate(source: &[&[f32]], rate: u32, n: usize, from: usize, to: usize) -> Part {
    let st: Vec<_> = source.iter().map(|c| Stft::analyze(c, n)).collect();
    let (frames, bins) = (st[0].frames, st[0].bins());
    let size = frames * bins;
    let sum: Vec<_> = (0..size).map(|i| {
        st.iter().map(|s| s.re[i] * s.re[i] + s.im[i] * s.im[i]).sum::<f32>()
    }).collect();
    let mag: Vec<_> = sum.iter().map(|p| p.sqrt()).collect();
    let pitch = voice_pitches(source, rate, n, frames);
    let mut weights = vec![[0.0; 3]; size];
    let mut scratch = [0.0; 17];
    for (t, fundamental) in pitch.into_iter().enumerate() {
        for k in 0..bins {
            let i = t * bins + k;
            if sum[i] <= 1e-20 {
                continue;
            }
            let h = median(&mut scratch, (t.saturating_sub(8)..=(t + 8).min(frames - 1)).map(|j| mag[j * bins + k]));
            let p = median(&mut scratch, (k.saturating_sub(8)..=(k + 8).min(bins - 1)).map(|j| mag[t * bins + j]));
            let hp = (1.5 * h).powi(2);
            let percussion = p * p / (hp + p * p + 1e-20);
            let hz = k as f64 * f64::from(rate) / n as f64;
            let bass = (1.0 - percussion) * (1.0 / (1.0 + (hz / 165.0).powi(12))) as f32;
            let (re, im) = st.iter().fold((0.0f32, 0.0f32), |(re, im), s| (re + s.re[i], im + s.im[i]));
            let centered = ((re * re + im * im) / (st.len() as f32 * sum[i])).clamp(0.0, 1.0);
            let voice = fundamental.map_or(0.0, |f| {
                let partial = (hz / f).round();
                let tolerance = (f64::from(rate) * 1.6 / n as f64).max(hz * 0.015);
                let line = ((1.0 - (hz - f * partial).abs() / tolerance).clamp(0.0, 1.0) as f32).sqrt();
                if partial < 1.0 || hz > 7500.0 { 0.0 } else { line }
            });
            let voice = (1.0 - percussion - bass).max(0.0) * centered.powi(3) * voice;
            weights[i] = [voice, bass, percussion];
        }
    }
    let mut out: Part = std::array::from_fn(|_| Vec::with_capacity(source.len()));
    for (original, spectrum) in source.iter().zip(st) {
        let mut rest = original[from..to].to_vec();
        for (k, dest) in out[..3].iter_mut().enumerate() {
            let mut masked = spectrum.clone();
            for (i, g) in weights.iter().map(|mask| mask[k]).enumerate() {
                masked.re[i] *= g;
                masked.im[i] *= g;
            }
            let signal = masked.synthesize();
            let signal = &signal[from..to];
            for (sum, &value) in rest.iter_mut().zip(signal) {
                *sum -= value;
            }
            dest.push(signal.to_vec());
        }
        out[Stem::Rest.index()].push(rest);
    }
    out
}
