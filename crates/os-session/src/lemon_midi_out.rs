// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon MIDI Out: the built-in generator that plays a "MIDI out" channel by sending its notes to a MIDI output port.
//! The channel keeps the file's plugin state (event 213) byte for byte; Lemon Studio reads its settings from it and
//! rewrites only the fields it edits. The instrument makes no sound: it puts its messages in a queue the MIDI output
//! thread (`midi_out`) sends to the output devices with the plugin's port.
//!
// spec: plugins/midi-out.md §2 (state), §3 (what it sends), §6 (Lemon MIDI Out)

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
#[cfg(not(any(test, feature = "test-util")))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crossbeam_queue::ArrayQueue;
use os_engine::{Instrument, TransportInfo};
use os_model::midi_out::{self, Controllers, KNOB_COUNT, MAX_POSITION};
use os_model::{Channel, ChannelKind};

mod controller;
pub use controller::{ControllerEdit, ControllerIn, ControllerKind};

/// What the ADD menu and a new channel call it.
pub const LEMON_MIDI_OUT: &str = "MIDI Out";
/// The plugin name project files store for it (event 201).
pub const FILE_NAME: &str = midi_out::FILE_NAME;

/// Whether a channel holds a MIDI Out.
pub fn is_midi_out(ch: &Channel) -> bool {
    midi_out::is_midi_out(ch)
}

// The state's fields (spec §2).
const VERSION: u32 = 7;
const CHANNEL: usize = 4;
const BANK: [usize; 2] = [12, 16];
const PORT: usize = 24;
const SEND_LEVELS: usize = 28;
const MAP_COLOR: usize = 29;
const PATCH: usize = 30;
/// The 72 knob values (8 pages of 9), then the controller records.
const KNOBS: usize = 34;
const RECORDS: usize = KNOBS + 4 * 72;

/// "On reset" bits: a set bit means the item is unticked.
pub const RESET_PITCH: u32 = 1;
pub const RESET_RANGE: u32 = 2;
pub const RESET_CUT: u32 = 4;
pub const RESET_PAN: u32 = 8;
pub const RESET_VOLUME: u32 = 16;
pub const RESET_PROGRAM: u32 = 32;
pub const RESET_MASK: u32 = RESET_PITCH | RESET_RANGE | RESET_CUT | RESET_PAN | RESET_VOLUME | RESET_PROGRAM;

/// The settings Lemon Studio edits (spec §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// MIDI channel, 0..=15.
    pub channel: u8,
    pub port: u8,
    /// 1..=128; 0 = none.
    pub patch: u8,
    /// The two bank boxes, 0..=127; -1 = none.
    pub bank: [i32; 2],
    /// Send pan, volume and pitch.
    pub send_levels: bool,
    /// Map each Piano Roll note color to its corresponding MIDI channel.
    pub map_color: bool,
    /// The "On reset" items unticked (`RESET_*` bits).
    pub unticked: u32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { channel: 0, port: 0, patch: 1, bank: [-1, -1], send_levels: true, map_color: false, unticked: 0 }
    }
}

impl Settings {
    /// Resolve the channel for a score note, or the configured channel for an uncolored note.
    pub fn note_channel(self, color: Option<u8>) -> u8 {
        color.filter(|_| self.map_color).unwrap_or(self.channel) & 0x0f
    }
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn put_u32(b: &mut [u8], at: usize, v: u32) {
    if let Some(d) = b.get_mut(at..at + 4) {
        d.copy_from_slice(&v.to_le_bytes());
    }
}

/// Whether `b` is a state this page describes (version 7, the fixed part whole); others are kept but not edited.
pub fn known(b: &[u8]) -> bool {
    u32_at(b, 0) == Some(VERSION) && b.len() > RECORDS + 4
}

/// The settings a state holds; a state Lemon Studio doesn't know gives the defaults.
pub fn settings(b: &[u8]) -> Settings {
    let d = Settings::default();
    if !known(b) {
        return d;
    }
    let bank = |i: usize| u32_at(b, BANK[i]).map_or(-1, |v| (v as i32).clamp(-1, 127));
    Settings {
        channel: u32_at(b, CHANNEL).map_or(0, |v| v.min(15) as u8),
        port: u32_at(b, PORT).map_or(0, |v| v.min(255) as u8),
        patch: b[PATCH].min(128),
        bank: [bank(0), bank(1)],
        send_levels: b[SEND_LEVELS] != 0,
        map_color: b[MAP_COLOR] != 0,
        unticked: u32_at(b, b.len() - 4).unwrap_or(0) & RESET_MASK,
    }
}

/// Writes `s` into state `b` in place, leaving the other bytes (knobs, records, page names) as they are. A state Lemon
/// Studio doesn't know is replaced by the default one first.
pub fn write(b: &mut Vec<u8>, s: &Settings) {
    if !known(b) {
        *b = default_state();
    }
    put_u32(b, CHANNEL, u32::from(s.channel.min(15)));
    put_u32(b, PORT, u32::from(s.port));
    for i in 0..2 {
        put_u32(b, BANK[i], s.bank[i].clamp(-1, 127) as u32);
    }
    b[SEND_LEVELS] = u8::from(s.send_levels);
    b[MAP_COLOR] = u8::from(s.map_color);
    b[PATCH] = s.patch.min(128);
    let end = b.len() - 4;
    let rest = u32_at(b, end).unwrap_or(0) & !RESET_MASK;
    put_u32(b, end, rest | (s.unticked & RESET_MASK));
}

fn pascal(b: &mut Vec<u8>, s: &str) {
    b.push(s.len() as u8);
    b.extend_from_slice(s.as_bytes());
}

/// The state of a new MIDI Out (spec §2): 967 bytes, the default controller records and page names.
pub fn default_state() -> Vec<u8> {
    let mut b = Vec::with_capacity(967);
    b.extend_from_slice(&VERSION.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    for _ in 0..3 {
        b.extend_from_slice(&(-1i32).to_le_bytes());
    }
    debug_assert_eq!(b.len(), 20);
    b.extend_from_slice(&0u32.to_le_bytes()); // the page shown
    b.extend_from_slice(&0u32.to_le_bytes()); // port
    b.extend_from_slice(&[1, 0, 1, 0, 0, 0]); // send levels, map colour, patch 1, 0, u16 0
    b.resize(RECORDS, 0);
    for (knob, cc, full, short) in midi_out::STANDARD_CC {
        b.push(knob);
        b.extend_from_slice(&u16::from(cc).to_le_bytes());
        b.extend_from_slice(&[0, 0x80]);
        b.extend_from_slice(&0u32.to_le_bytes()); // CC
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&127u32.to_le_bytes());
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        pascal(&mut b, full);
        pascal(&mut b, short);
    }
    b.push(0xff);
    for name in midi_out::PAGE_NAMES {
        pascal(&mut b, name);
    }
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}

/// A default state with `s` written in.
pub fn state_with(s: &Settings) -> Vec<u8> {
    let mut b = default_state();
    write(&mut b, s);
    b
}

/// The General MIDI program names, patch 1 to 128.
pub const GM_NAMES: [&str; 128] = [
    "Acoustic Grand Piano", "Bright Acoustic Piano", "Electric Grand Piano", "Honky-tonk Piano", "Electric Piano 1", "Electric Piano 2", "Harpsichord", "Clavinet",
    "Celesta", "Glockenspiel", "Music Box", "Vibraphone", "Marimba", "Xylophone", "Tubular Bells", "Dulcimer",
    "Drawbar Organ", "Percussive Organ", "Rock Organ", "Church Organ", "Reed Organ", "Accordion", "Harmonica", "Tango Accordion",
    "Acoustic Guitar (nylon)", "Acoustic Guitar (steel)", "Electric Guitar (jazz)", "Electric Guitar (clean)", "Electric Guitar (muted)", "Overdriven Guitar", "Distortion Guitar", "Guitar Harmonics",
    "Acoustic Bass", "Electric Bass (finger)", "Electric Bass (pick)", "Fretless Bass", "Slap Bass 1", "Slap Bass 2", "Synth Bass 1", "Synth Bass 2",
    "Violin", "Viola", "Cello", "Contrabass", "Tremolo Strings", "Pizzicato Strings", "Orchestral Harp", "Timpani",
    "String Ensemble 1", "String Ensemble 2", "Synth Strings 1", "Synth Strings 2", "Choir Aahs", "Voice Oohs", "Synth Voice", "Orchestra Hit",
    "Trumpet", "Trombone", "Tuba", "Muted Trumpet", "French Horn", "Brass Section", "Synth Brass 1", "Synth Brass 2",
    "Soprano Sax", "Alto Sax", "Tenor Sax", "Baritone Sax", "Oboe", "English Horn", "Bassoon", "Clarinet",
    "Piccolo", "Flute", "Recorder", "Pan Flute", "Blown Bottle", "Shakuhachi", "Whistle", "Ocarina",
    "Lead 1 (square)", "Lead 2 (sawtooth)", "Lead 3 (calliope)", "Lead 4 (chiff)", "Lead 5 (charang)", "Lead 6 (voice)", "Lead 7 (fifths)", "Lead 8 (bass + lead)",
    "Pad 1 (new age)", "Pad 2 (warm)", "Pad 3 (polysynth)", "Pad 4 (choir)", "Pad 5 (bowed)", "Pad 6 (metallic)", "Pad 7 (halo)", "Pad 8 (sweep)",
    "FX 1 (rain)", "FX 2 (soundtrack)", "FX 3 (crystal)", "FX 4 (atmosphere)", "FX 5 (brightness)", "FX 6 (goblins)", "FX 7 (echoes)", "FX 8 (sci-fi)",
    "Sitar", "Banjo", "Shamisen", "Koto", "Kalimba", "Bagpipe", "Fiddle", "Shanai",
    "Tinkle Bell", "Agogo", "Steel Drums", "Woodblock", "Taiko Drum", "Melodic Tom", "Synth Drum", "Reverse Cymbal",
    "Guitar Fret Noise", "Breath Noise", "Seashore", "Bird Tweet", "Telephone Ring", "Helicopter", "Applause", "Gunshot",
];

/// "1 Acoustic Grand Piano", or "---" for none.
pub fn patch_text(patch: u8) -> String {
    match patch {
        1..=128 => format!("{patch} {}", GM_NAMES[usize::from(patch - 1)]),
        _ => "---".into(),
    }
}

/// General MIDI percussion names, keys 35 through 81 on MIDI channel 10.
pub fn drum_name(key: i32) -> Option<&'static str> {
    const DRUMS: [&str; 47] = [
        "Acoustic Bass Drum", "Bass Drum 1", "Side Stick", "Acoustic Snare", "Hand Clap",
        "Electric Snare", "Low Floor Tom", "Closed Hi-Hat", "High Floor Tom", "Pedal Hi-Hat",
        "Low Tom", "Open Hi-Hat", "Low-Mid Tom", "Hi-Mid Tom", "Crash Cymbal 1", "High Tom",
        "Ride Cymbal 1", "Chinese Cymbal", "Ride Bell", "Tambourine", "Splash Cymbal", "Cowbell",
        "Crash Cymbal 2", "Vibraslap", "Ride Cymbal 2", "Hi Bongo", "Low Bongo", "Mute Hi Conga",
        "Open Hi Conga", "Low Conga", "High Timbale", "Low Timbale", "High Agogo", "Low Agogo",
        "Cabasa", "Maracas", "Short Whistle", "Long Whistle", "Short Guiro", "Long Guiro",
        "Claves", "Hi Wood Block", "Low Wood Block", "Mute Cuica", "Open Cuica", "Mute Triangle",
        "Open Triangle",
    ];
    DRUMS.get(usize::try_from(key.checked_sub(35)?).ok()?).copied()
}

/// A message for the output: the port it goes to and its bytes (`len` of them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Out {
    pub port: u8,
    pub bytes: [u8; 3],
    pub len: u8,
}

impl Out {
    pub fn data(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len.min(3))]
    }
}

/// Where the app's instruments put their messages; the MIDI output thread takes them.
pub fn queue() -> &'static Arc<ArrayQueue<Out>> {
    static Q: OnceLock<Arc<ArrayQueue<Out>>> = OnceLock::new();
    Q.get_or_init(|| Arc::new(ArrayQueue::new(8192)))
}

/// A render or export is running: no messages go to physical devices (`Plugins::set_offline`).
#[cfg(not(any(test, feature = "test-util")))]
static OFFLINE: AtomicBool = AtomicBool::new(false);

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    /// Tests: the switch for this thread, so tests running side by side don't see each other's exports.
    static OFFLINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_offline(offline: bool) {
    #[cfg(not(any(test, feature = "test-util")))]
    OFFLINE.store(offline, Ordering::Relaxed);
    #[cfg(any(test, feature = "test-util"))]
    OFFLINE.with(|o| o.set(offline));
}

fn offline() -> bool {
    #[cfg(not(any(test, feature = "test-util")))]
    return OFFLINE.load(Ordering::Relaxed);
    #[cfg(any(test, feature = "test-util"))]
    OFFLINE.with(|o| o.get())
}

/// What the channel gives its instrument besides the settings: the channel volume knob (0..1), pan (-1..1) and the
/// pitch knob's range in semitones.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Live {
    pub settings: Settings,
    pub volume: f64,
    pub pan: f64,
    pub bend_range: u8,
}

impl Live {
    /// Channel `ch`'s (a MIDI Out channel).
    pub fn of(ch: &Channel) -> Live {
        let settings = ch.plugin_state.as_deref().map_or_else(Settings::default, settings);
        Live { settings, volume: ch.volume, pan: ch.pan, bend_range: ch.misc.pitch_range }
    }
}

/// The reset bundle (spec §3, the order measured; bank select is Lemon Studio's): pan, volume and pitch bend when
/// Send pan, volume and pitch is on, the pitch-bend range, the bank and the program change, as the On reset checks
/// allow.
pub fn reset_messages(l: &Live) -> Vec<([u8; 3], u8)> {
    let s = &l.settings;
    let ch = s.channel & 0x0f;
    let on = |bit: u32| s.unticked & bit == 0;
    let cc = |n: u8, v: u8| ([0xb0 | ch, n, v.min(127)], 3u8);
    let mut v = Vec::new();
    let [volume, pan] = control_values(l.volume, l.pan);
    if s.send_levels && on(RESET_PAN) {
        v.push(cc(10, pan));
    }
    if s.send_levels && on(RESET_VOLUME) {
        v.push(cc(7, volume));
    }
    if s.send_levels && on(RESET_PITCH) {
        v.push(([0xe0 | ch, 0x00, 0x40], 3));
    }
    if on(RESET_RANGE) {
        v.extend([cc(101, 0), cc(100, 0), cc(6, l.bend_range.clamp(1, 127))]);
    }
    if on(RESET_PROGRAM) {
        if s.bank[0] >= 0 {
            v.push(cc(0, s.bank[0] as u8));
        }
        if s.bank[1] >= 0 {
            v.push(cc(32, s.bank[1] as u8));
        }
        if s.patch > 0 {
            v.push(([0xc0 | ch, s.patch - 1, 0], 2));
        }
    }
    v
}

fn control_values(volume: f64, pan: f64) -> [u8; 2] {
    [
        (volume * 128.0).round().clamp(0.0, 127.0) as u8,
        (64.0 + pan * 64.0).round().clamp(0.0, 127.0) as u8,
    ]
}

/// A channel's hardware output and timed messages for instruments in the project.
struct Output {
    sink: Arc<ArrayQueue<Out>>,
    capture_ports: bool,
    messages: Vec<os_engine::MidiPortEvent>,
}

impl Output {
    fn sending(&self) -> bool {
        self.capture_ports || !offline()
    }

    fn send(&mut self, offset: u32, message: Out) {
        if self.capture_ports {
            self.messages.push(os_engine::MidiPortEvent { port: message.port, offset, bytes: message.bytes });
        }
        if !offline() {
            let _ = self.sink.push(message);
        }
    }
}

/// The instrument of one MIDI Out channel.
pub struct MidiOutInstrument {
    pub live: Live,
    output: Output,
    /// The keys sounding (note on sent, no note off yet), with the channel and port they went to.
    held: Vec<HeldNote>,
    pending: Option<NoteAttack>,
    routes: Vec<RouteState>,
    controllers: Option<Box<controller::Bank>>,
    /// The song is playing (the last `transport` said so) and where it was.
    playing: bool,
    last_frame: u64,
    /// `transport` was called since the last `process`.
    told: bool,
}

#[derive(Clone, Copy)]
struct HeldNote {
    channel: u8,
    key: u8,
    port: u8,
    id: Option<u32>,
}

struct NoteAttack {
    note: HeldNote,
    offset: u32,
    velocity: u8,
    tuning: f32,
}

#[derive(Clone, Copy)]
struct RouteState {
    port: u8,
    channel: u8,
    range: Option<u8>,
    value: u16,
    controls: [u8; 2],
}

const BEND_CENTER: u16 = 8192;

impl MidiOutInstrument {
    pub fn new(live: Live, sink: Arc<ArrayQueue<Out>>) -> MidiOutInstrument {
        MidiOutInstrument {
            live, output: Output { sink, capture_ports: false, messages: Vec::with_capacity(512) },
            held: Vec::with_capacity(16), pending: None, routes: Vec::with_capacity(16), controllers: None,
            playing: false, last_frame: 0, told: false,
        }
    }

    fn set_controller_pages(&mut self, pages: Option<&Controllers>, send_changes: bool) {
        if let Some(pages) = pages {
            let bank = self.controllers.get_or_insert_with(Box::default);
            bank.sync(&mut self.output, self.live.settings, pages, send_changes);
        } else if let Some(mut bank) = self.controllers.take() {
            bank.cut(&mut self.output);
        }
    }

    /// Apply the current transport reset choices to the MIDI device without starting playback.
    pub fn send_current_settings(&mut self) {
        if !self.output.sending() {
            return;
        }
        if self.live.settings.unticked & RESET_CUT == 0 {
            self.pending = None;
            self.cut();
        }
        self.send_reset();
        self.center_bends();
    }

    fn send(&mut self, bytes: [u8; 3], len: u8) {
        self.push(0, self.live.settings.port, bytes, len);
    }

    fn push(&mut self, offset: u32, port: u8, bytes: [u8; 3], len: u8) {
        self.output.send(offset, Out { port, bytes, len });
    }

    fn send_reset(&mut self) {
        if !self.output.sending() {
            return;
        }
        for (b, n) in reset_messages(&self.live) {
            self.send(b, n);
        }
        if let Some(bank) = &mut self.controllers {
            bank.resend(&mut self.output);
        }
        let s = self.live.settings;
        let range = self.live.bend_range.clamp(1, 127);
        let [volume, pan] = control_values(self.live.volume, self.live.pan);
        let state = self.route_state(s.port, s.note_channel(None));
        if s.unticked & RESET_RANGE == 0 {
            state.range = Some(range);
        }
        if s.send_levels && s.unticked & RESET_PITCH == 0 {
            state.value = BEND_CENTER;
        }
        if s.send_levels && s.unticked & RESET_VOLUME == 0 {
            state.controls[0] = volume;
        }
        if s.send_levels && s.unticked & RESET_PAN == 0 {
            state.controls[1] = pan;
        }
    }

    /// Note off for every key still sounding.
    fn cut(&mut self) {
        for i in 0..self.held.len() {
            let note = self.held[i];
            self.push(0, note.port, [0x80 | note.channel, note.key, 64], 3);
        }
        self.held.clear();
        if let Some(bank) = &mut self.controllers {
            bank.cut(&mut self.output);
        }
    }

    /// The engine supplies initial tuning just after the attack callback. Keep that attack pending until all its
    /// input is known so an external device receives pitch bend before Note On.
    fn queue_note(&mut self, offset: u32, key: u8, velocity: f32, color: Option<u8>, id: Option<u32>) {
        if !self.output.sending() {
            return;
        }
        self.flush_note();
        let port = self.live.settings.port;
        let channel = self.live.settings.note_channel(color);
        let key = key & 0x7f;
        let velocity = (velocity * 128.0).round().clamp(1.0, 127.0) as u8;
        self.pending = Some(NoteAttack { note: HeldNote { channel, key, port, id }, offset, velocity, tuning: 0.0 });
    }

    fn flush_note(&mut self) {
        let Some(attack) = self.pending.take() else { return };
        if !self.output.sending() {
            return;
        }
        let HeldNote { port, channel, key, .. } = attack.note;
        // MIDI 1.0 shares one key on a port and channel. Retrigger that key without cutting it on other channels.
        if let Some(i) = self.held.iter().position(|note| (note.port, note.channel, note.key) == (port, channel, key)) {
            self.end_note(attack.offset, i, 64);
        }
        self.apply_bend(attack.offset, port, channel, attack.tuning);
        self.push(attack.offset, port, [0x90 | channel, key, attack.velocity], 3);
        self.held.push(attack.note);
    }

    fn route_state(&mut self, port: u8, channel: u8) -> &mut RouteState {
        let index = self.routes.iter().position(|r| (r.port, r.channel) == (port, channel)).unwrap_or_else(|| {
            let controls = control_values(self.live.volume, self.live.pan);
            self.routes.push(RouteState { port, channel, range: None, value: BEND_CENTER, controls });
            self.routes.len() - 1
        });
        &mut self.routes[index]
    }

    fn apply_bend(&mut self, offset: u32, port: u8, channel: u8, semitones: f32) {
        if !self.live.settings.send_levels || !self.output.sending() {
            return;
        }
        let range = self.live.bend_range.clamp(1, 127);
        let center = f64::from(BEND_CENTER);
        let value = (center + f64::from(semitones) * center / f64::from(range)).round().clamp(0.0, 16383.0) as u16;
        let may_set_range = self.live.settings.unticked & RESET_RANGE == 0;
        let state = self.route_state(port, channel);
        let set_range = may_set_range && value != BEND_CENTER && state.range != Some(range);
        if set_range {
            state.range = Some(range);
        }
        let changed = std::mem::replace(&mut state.value, value) != value;
        if set_range {
            for (cc, data) in [(101, 0), (100, 0), (6, range)] {
                self.push(offset, port, [0xb0 | channel, cc, data], 3);
            }
        }
        if changed {
            self.push(offset, port, [0xe0 | channel, (value & 127) as u8, (value >> 7) as u8], 3);
        }
    }

    fn tune_note(&mut self, offset: u32, key: u8, semitones: f32, id: Option<u32>) {
        let key = key & 127;
        if let Some(attack) = self.pending.as_mut().filter(|a| (a.offset, a.note.key, a.note.id) == (offset, key, id)) {
            attack.tuning = semitones;
            return;
        }
        self.flush_note();
        if let Some(held) = self.held.iter().find(|note| (note.key, note.id) == (key, id)) {
            self.apply_bend(offset, held.port, held.channel, semitones);
        }
    }

    fn center_bends(&mut self) {
        if self.live.settings.unticked & RESET_PITCH != 0 {
            return;
        }
        for i in 0..self.routes.len() {
            let bend = self.routes[i];
            if bend.value != BEND_CENTER {
                self.push(0, bend.port, [0xe0 | bend.channel, 0, 64], 3);
                self.routes[i].value = BEND_CENTER;
            }
        }
    }

    fn end_note(&mut self, offset: u32, index: usize, velocity: u8) {
        let note = self.held.remove(index);
        self.push(offset, note.port, [0x80 | note.channel, note.key, velocity.min(127)], 3);
    }
}

impl Drop for MidiOutInstrument {
    fn drop(&mut self) {
        self.cut();
        self.center_bends();
    }
}

impl Instrument for MidiOutInstrument {
    fn sends_midi_ports(&self) -> bool {
        true
    }

    fn capture_midi_ports(&mut self, enabled: bool) {
        self.output.capture_ports = enabled;
        if !enabled {
            self.output.messages.clear();
        }
    }

    fn drain_midi_ports(&mut self, events: &mut Vec<os_engine::MidiPortEvent>) {
        events.append(&mut self.output.messages);
    }

    fn active(&self) -> bool {
        !self.held.is_empty()
    }

    fn param(&mut self, offset: u32, index: u32, value: f64) {
        if let Some(bank) = &mut self.controllers {
            let position = (value.clamp(0.0, 1.0) * f64::from(MAX_POSITION)).round() as u16;
            bank.automate(&mut self.output, offset, index, position);
        }
    }

    fn param_range(&self, index: usize) -> Option<(f64, f64)> {
        (index < KNOB_COUNT).then_some((0.0, f64::from(MAX_POSITION)))
    }

    fn tick_params(&self) -> bool {
        true
    }

    fn midi_control_levels(&mut self, volume: f64, pan: f64) {
        let settings = self.live.settings;
        if !settings.send_levels || !self.output.sending() {
            return;
        }
        let channel = settings.note_channel(None);
        let current = control_values(volume, pan);
        let state = self.route_state(settings.port, channel);
        let previous = std::mem::replace(&mut state.controls, current);
        for (i, controller) in [7, 10].into_iter().enumerate() {
            if previous[i] != current[i] {
                self.push(0, settings.port, [0xb0 | channel, controller, current[i]], 3);
            }
        }
    }

    fn note_on(&mut self, offset: u32, key: u8, velocity: f32) {
        self.queue_note(offset, key, velocity, None, None);
        self.flush_note();
    }

    fn note_start(&mut self, offset: u32, key: u8, velocity: f32, _: f32, levels: os_engine::NoteLevels) {
        self.queue_note(offset, key, velocity, Some(levels.channel), None);
    }

    fn scheduled_note_start(&mut self, offset: u32, key: u8, velocity: f32, _: f32, levels: os_engine::NoteLevels, id: u32) {
        self.queue_note(offset, key, velocity, Some(levels.channel), Some(id));
    }

    fn tunes_scheduled(&self) -> bool {
        true
    }

    fn tune(&mut self, offset: u32, key: u8, semitones: f32) {
        self.tune_note(offset, key, semitones, None);
    }

    fn tune_scheduled(&mut self, offset: u32, key: u8, semitones: f32, id: u32) {
        self.tune_note(offset, key, semitones, Some(id));
    }

    fn note_off(&mut self, offset: u32, key: u8) {
        self.note_release(offset, key, 64);
    }

    fn note_release(&mut self, offset: u32, key: u8, velocity: u8) {
        self.flush_note();
        let key = key & 0x7f;
        let at = self.held.iter().position(|note| note.key == key && note.id.is_none());
        if let Some(i) = at.or_else(|| self.held.iter().position(|note| note.key == key)) {
            self.end_note(offset, i, velocity);
        }
    }

    fn scheduled_note_off(&mut self, offset: u32, key: u8, velocity: Option<u8>, id: u32) {
        self.flush_note();
        let key = key & 0x7f;
        if let Some(i) = self.held.iter().position(|note| note.key == key && note.id == Some(id)) {
            self.end_note(offset, i, velocity.unwrap_or(64));
        }
    }

    fn process(&mut self, _rate: u32, left: &mut [f32], right: &mut [f32]) {
        self.flush_note();
        left.fill(0.0);
        right.fill(0.0);
        if !std::mem::take(&mut self.told) {
            self.playing = false;
        }
    }

    fn transport(&mut self, info: &TransportInfo) {
        // Playback starts, loops or jumps back: the reset bundle.
        if info.playing && (!self.playing || info.frame < self.last_frame) {
            self.send_reset();
        }
        self.playing = info.playing;
        self.last_frame = info.frame;
        self.told = true;
    }

    fn reset(&mut self) {
        self.pending = None;
        if self.live.settings.unticked & RESET_CUT == 0 {
            self.cut();
        } else {
            self.held.clear();
        }
        self.center_bends();
        self.playing = false;
    }
}

/// The settings the channel window shows as knobs (spec §6.3), each over its values: Channel 1..16, Port 0..255, Patch
/// none and 1..128, the two Bank boxes none and 0..127, and the two checks.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum MoKnob {
    Channel,
    Port,
    Patch,
    Bank,
    Bank2,
    SendLevels,
    MapColor,
}

impl MoKnob {
    pub const ALL: [MoKnob; 7] = [MoKnob::Channel, MoKnob::Port, MoKnob::Patch, MoKnob::Bank, MoKnob::Bank2, MoKnob::SendLevels, MoKnob::MapColor];

    /// A check a click flips.
    pub fn switch(self) -> bool {
        matches!(self, MoKnob::SendLevels | MoKnob::MapColor)
    }

    /// The number of steps between its first and last value.
    fn steps(self) -> f32 {
        match self {
            MoKnob::Channel => 15.0,
            MoKnob::Port => 255.0,
            MoKnob::Patch | MoKnob::Bank | MoKnob::Bank2 => 128.0,
            MoKnob::SendLevels | MoKnob::MapColor => 1.0,
        }
    }

    /// One value per wheel notch.
    pub fn notch(self) -> f32 {
        1.0 / self.steps()
    }

    fn raw(self, s: &Settings) -> i32 {
        match self {
            MoKnob::Channel => i32::from(s.channel),
            MoKnob::Port => i32::from(s.port),
            MoKnob::Patch => i32::from(s.patch),
            MoKnob::Bank => s.bank[0] + 1,
            MoKnob::Bank2 => s.bank[1] + 1,
            MoKnob::SendLevels => i32::from(s.send_levels),
            MoKnob::MapColor => i32::from(s.map_color),
        }
    }

    /// The control's 0..1 position for `s`.
    pub fn pos(self, s: &Settings) -> f32 {
        (self.raw(s) as f32 / self.steps()).clamp(0.0, 1.0)
    }

    /// Stores position `v` (0..1) into `s`.
    pub fn store(self, s: &mut Settings, v: f32) {
        let n = (v.clamp(0.0, 1.0) * self.steps()).round() as i32;
        match self {
            MoKnob::Channel => s.channel = n as u8,
            MoKnob::Port => s.port = n as u8,
            MoKnob::Patch => s.patch = n as u8,
            MoKnob::Bank => s.bank[0] = n - 1,
            MoKnob::Bank2 => s.bank[1] = n - 1,
            MoKnob::SendLevels => s.send_levels = n != 0,
            MoKnob::MapColor => s.map_color = n != 0,
        }
    }

    /// Its row's caption in the channel window.
    pub fn caption(self) -> &'static str {
        match self {
            MoKnob::Channel => "Channel",
            MoKnob::Port => "Port",
            MoKnob::Patch => "Patch",
            MoKnob::Bank => "Bank",
            MoKnob::Bank2 => "Bank 2",
            MoKnob::SendLevels => "Send pan, volume and pitch",
            MoKnob::MapColor => "Map note color to MIDI channel",
        }
    }

    /// Its value as the window shows it: "10", "1 Acoustic Grand Piano", "---".
    pub fn value(self, s: &Settings) -> String {
        let bank = |b: i32| if b < 0 { "---".to_string() } else { b.to_string() };
        let on = |b: bool| if b { "on" } else { "off" }.to_string();
        match self {
            MoKnob::Channel => (s.channel + 1).to_string(),
            MoKnob::Port => s.port.to_string(),
            MoKnob::Patch => patch_text(s.patch),
            MoKnob::Bank => bank(s.bank[0]),
            MoKnob::Bank2 => bank(s.bank[1]),
            MoKnob::SendLevels => on(s.send_levels),
            MoKnob::MapColor => on(s.map_color),
        }
    }

    /// The hint text: "MIDI Out channel: 10", "MIDI Out patch: 1 Acoustic Grand Piano".
    pub fn text(self, s: &Settings) -> String {
        let name = match self {
            MoKnob::Channel => "MIDI Out channel",
            MoKnob::Port => "MIDI Out port",
            MoKnob::Patch => "MIDI Out patch",
            MoKnob::Bank => "MIDI Out bank",
            MoKnob::Bank2 => "MIDI Out bank 2",
            k => k.caption(),
        };
        format!("{name}: {}", self.value(s))
    }
}

/// The settings of rack row `row` when it is a MIDI Out channel.
pub fn row_settings(p: &os_model::Project, row: usize) -> Option<Settings> {
    let ch = p.channels.get(row).filter(|c| is_midi_out(c))?;
    Some(ch.plugin_state.as_deref().map_or_else(Settings::default, settings))
}

/// The existing controller page configuration, or the standard unassigned/default controls of a MIDI Out.
pub fn row_controller_pages(p: &os_model::Project, row: usize) -> Option<&Controllers> {
    static DEFAULT: OnceLock<Controllers> = OnceLock::new();
    let ch = p.channels.get(row).filter(|c| is_midi_out(c))?;
    Some(ch.midi_out_controllers.as_deref().unwrap_or_else(|| DEFAULT.get_or_init(Controllers::default)))
}

/// Writes `s` into rack row `row`'s state (a MIDI Out channel); whether anything changed.
pub fn set_row_settings(p: &mut os_model::Project, row: usize, s: &Settings) -> bool {
    let Some(ch) = p.channels.get_mut(row).filter(|c| is_midi_out(c)) else { return false };
    let st = ch.plugin_state.get_or_insert_with(default_state);
    let before = settings(st);
    write(st, s);
    before != *s
}

/// Every MIDI Out channel has its instrument, with the channel's settings and levels; rows that are no longer MIDI
/// Out channels lose theirs. Runs every tick.
pub fn sync_midi_outs(s: &mut crate::session::Session) {
    let rows: Vec<_> = s.project.channels.iter().enumerate().filter(|(_, c)| is_midi_out(c))
        .map(|(row, c)| (row, Live::of(c), c.midi_out_controllers.as_deref())).collect();
    let outs = &mut s.plugins.midi_outs;
    if rows.is_empty() && outs.is_empty() {
        return;
    }
    let before = outs.len();
    outs.retain(|r, _| rows.iter().any(|(x, _, _)| x == r));
    let mut changed = outs.len() != before;
    for (row, live, pages) in rows {
        match outs.get(&row) {
            Some(i) => {
                if let Ok(mut i) = i.lock() {
                    if i.live != live {
                        i.live = live;
                    }
                    i.set_controller_pages(pages, true);
                }
            }
            None => {
                let mut instrument = MidiOutInstrument::new(live, queue().clone());
                instrument.set_controller_pages(pages, false);
                outs.insert(row, Arc::new(std::sync::Mutex::new(instrument)));
                changed = true;
            }
        }
    }
    if changed {
        s.transport.set_instruments(s.plugins.instruments());
    }
}

/// TOOLS' entry and its undo step.
pub const PREP_LABEL: &str = "Set up for MIDI export";
/// The question it asks (the original's words, without "(no undo)": here it is one undo step).
pub const PREP_CONFIRM: &str = "All of the channels are about to be turned into MIDI Out channels in order to allow output to a MIDI file.";
/// A MIDI Out channel's colour (spec: ui/menus.md, event 128 = 0x0073725E).
pub const COLOR: os_model::Rgb = os_model::Rgb::new(0x5e, 0x72, 0x73);

/// Channel `ch` becomes a MIDI Out channel with settings `s`: the plugin and its state, no sample, the MIDI Out colour,
/// the master track.
pub fn make_midi_out(ch: &mut Channel, s: &Settings) {
    ch.kind = ChannelKind::Plugin;
    ch.plugin = Some(FILE_NAME.into());
    ch.plugin_state = Some(state_with(s));
    ch.midi_out_controllers = None;
    ch.clear_sample();
    ch.color = Some(COLOR);
    ch.mixer_track = 0;
}

/// The cut groups of the channels Set up for MIDI export converts, from their groups now (spec §4): a group from 1 to
/// the number of channels stays with the first channel that has it, the others get the lowest numbers not taken, in
/// order.
pub fn cut_groups(now: &[u32]) -> Vec<u32> {
    let n = now.len() as u32;
    let mut taken = std::collections::BTreeSet::new();
    let mut out: Vec<Option<u32>> = now.iter().map(|&g| ((1..=n).contains(&g) && taken.insert(g)).then_some(g)).collect();
    let mut free = (1..).filter(|g| !taken.contains(g));
    for g in out.iter_mut().filter(|g| g.is_none()) {
        *g = free.next();
    }
    out.into_iter().map(|g| g.unwrap_or(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;


    /// The default state as the original writes it (spec §2): the fixed part, the first record and the end.
    #[test]
    fn default_state_layout() {
        let b = default_state();
        assert_eq!(b.len(), 967);
        assert_eq!(&b[..32], &[7, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0]);
        assert!(b[32..RECORDS].iter().all(|&x| x == 0));
        assert_eq!(&b[RECORDS..RECORDS + 28], &[0, 1, 0, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0x7f, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0x10, b'M', b'o']);
        assert_eq!(&b[b.len() - 11..], b"\x06Page 8\0\0\0\0");
        assert_eq!(settings(&b), Settings::default());
    }

    #[test]
    fn settings_round_trip_in_place() {
        let mut b = default_state();
        // A knob value and a record flag the editor doesn't touch.
        b[KNOBS] = 9;
        let s = Settings { channel: 2, port: 5, patch: 126, bank: [1, 2], send_levels: false, map_color: true, unticked: RESET_PAN | RESET_PROGRAM };
        write(&mut b, &s);
        assert_eq!(settings(&b), s);
        assert_eq!(b.len(), 967);
        assert_eq!(b[KNOBS], 9);
        assert_eq!(&b[..32], &[7, 0, 0, 0, 2, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0, 1, 126, 0]);
        assert_eq!(u32_at(&b, b.len() - 4), Some(40));
        // A state of another version is not read.
        assert_eq!(settings(&[1, 2, 3]), Settings::default());
    }

    fn live() -> Live {
        Live { settings: Settings::default(), volume: 0.78125, pan: -0.5, bend_range: 12 }
    }

    /// The bundle of the measured export (spec §3): pan 32 for -50 %, volume 100 for 78 %, centre bend, RPN 0 = 12,
    /// program 0.
    #[test]
    fn reset_bundle() {
        let v: Vec<Vec<u8>> = reset_messages(&live()).into_iter().map(|(b, n)| b[..usize::from(n)].to_vec()).collect();
        assert_eq!(v, vec![vec![0xb0, 10, 32], vec![0xb0, 7, 100], vec![0xe0, 0, 0x40], vec![0xb0, 101, 0], vec![0xb0, 100, 0], vec![0xb0, 6, 12], vec![0xc0, 0]]);
        let mut l = live();
        l.settings = Settings { channel: 9, patch: 34, bank: [1, -1], send_levels: false, unticked: RESET_RANGE, ..Settings::default() };
        let v: Vec<Vec<u8>> = reset_messages(&l).into_iter().map(|(b, n)| b[..usize::from(n)].to_vec()).collect();
        assert_eq!(v, vec![vec![0xb9, 0, 1], vec![0xc9, 33]]);
    }

    #[test]
    fn notes_reach_the_queue() {
        let q = Arc::new(ArrayQueue::new(64));
        let mut l = live();
        l.settings.channel = 3;
        l.settings.port = 7;
        let mut i = MidiOutInstrument::new(l, q.clone());
        let info = TransportInfo { playing: true, tempo: 120.0, frame: 0, beats: 0.0, bar_start: 0.0, bar: 0, numerator: 4, denominator: 4, looping: None };
        i.transport(&info);
        let bundle: Vec<Out> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(bundle.len(), 7);
        assert!(bundle.iter().all(|o| o.port == 7 && o.bytes[0] & 0x0f == 3));
        i.note_on(0, 60, 100.0 / 128.0);
        i.note_on(0, 64, 1.0);
        i.note_off(0, 60);
        let got: Vec<Out> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(got.iter().map(|o| o.data().to_vec()).collect::<Vec<_>>(), vec![vec![0x93, 60, 100], vec![0x93, 64, 127], vec![0x83, 60, 64]]);
        // Stop cuts the note still sounding; the next start sends the bundle again.
        i.reset();
        assert_eq!(q.pop().map(|o| o.data().to_vec()), Some(vec![0x83, 64, 64]));
        assert!(q.pop().is_none());
        i.transport(&info);
        assert_eq!(std::iter::from_fn(|| q.pop()).count(), 7);
        // A render sends nothing.
        set_offline(true);
        i.note_on(0, 60, 0.5);
        set_offline(false);
        assert!(q.pop().is_none());
    }

    #[test]
    fn scheduled_releases_keep_the_original_color_and_port() {
        use os_engine::NoteLevels;
        let q = Arc::new(ArrayQueue::new(64));
        let mut l = live();
        l.settings.map_color = true;
        l.settings.port = 7;
        let mut inst = MidiOutInstrument::new(l, q.clone());
        let levels = |channel| NoteLevels { channel, ..NoteLevels::default() };
        inst.scheduled_note_start(0, 60, 1.0, 0.0, levels(2), 11);
        inst.scheduled_note_start(0, 60, 0.5, 0.0, levels(9), 12);
        inst.live.settings.port = 6;
        inst.live.settings.channel = 4;
        inst.live.settings.map_color = false;
        inst.scheduled_note_off(0, 60, Some(45), 12);
        inst.reset();
        inst.scheduled_note_start(0, 60, 1.0, 0.0, levels(2), 13);
        inst.scheduled_note_start(0, 60, 0.5, 0.0, levels(9), 14);
        inst.scheduled_note_off(0, 60, None, 13);
        inst.scheduled_note_off(0, 60, Some(33), 14);
        let got: Vec<_> = std::iter::from_fn(|| q.pop()).map(|o| (o.port, o.bytes)).collect();
        assert_eq!(got, [
            (7, [0x92, 60, 127]), (7, [0x99, 60, 64]),
            (7, [0x89, 60, 45]), (7, [0x82, 60, 64]),
            (6, [0x94, 60, 127]), (6, [0x84, 60, 64]), (6, [0x94, 60, 64]), (6, [0x84, 60, 33]),
        ]);
    }

    #[test]
    fn virtual_midi_controller_messages_keep_offsets_during_offline_render() {
        use os_model::midi_out::{Controllers, Knob, Message};

        let device = Arc::new(ArrayQueue::new(16));
        let mut conf = live();
        conf.settings.port = 42;
        let mut inst = MidiOutInstrument::new(conf, device.clone());
        let mut pages = Controllers::default();
        pages.knobs.insert(0, Knob {
            channel: Some(6), enabled: true, ..Knob::new(Message::Cc(7))
        });
        pages.knobs.insert(1, Knob {
            channel: Some(9), low: 60, high: 60,
            enabled: true, ..Knob::new(Message::Note { velocity: 91 })
        });
        inst.set_controller_pages(Some(&pages), false);
        inst.capture_midi_ports(true);
        set_offline(true);
        inst.param(12, 1, 0.5);
        inst.param(31, 0, 0.5);
        inst.param(49, 1, 0.0);
        let mut messages = Vec::new();
        inst.drain_midi_ports(&mut messages);
        set_offline(false);
        assert!(device.is_empty());
        assert_eq!(messages, [(12, [0x99, 60, 91]), (31, [0xb6, 7, 64]), (49, [0x89, 60, 64])]
            .map(|(offset, bytes)| os_engine::MidiPortEvent { port: 42, offset, bytes }));
    }

    #[test]
    fn live_bends_follow_the_sounding_note_and_clear_on_stop() {
        use os_engine::NoteLevels;

        let q = Arc::new(ArrayQueue::new(64));
        let mut l = live();
        l.settings.map_color = true;
        l.settings.port = 7;
        l.bend_range = 2;
        let mut inst = MidiOutInstrument::new(l, q.clone());
        let levels = |channel| NoteLevels { channel, ..NoteLevels::default() };
        inst.scheduled_note_start(3, 60, 0.5, 0.0, levels(2), 11);
        inst.tune_scheduled(3, 60, 0.25, 11);
        inst.process(48_000, &mut [0.0; 32], &mut [0.0; 32]);
        inst.live.settings.port = 9;
        inst.tune_scheduled(5, 60, -0.5, 11);
        inst.scheduled_note_start(6, 64, 0.5, 0.0, levels(12), 12);
        inst.reset();
        let got: Vec<_> = std::iter::from_fn(|| q.pop()).map(|o| (o.port, o.bytes)).collect();
        assert_eq!(got, [
            (7, [0xb2, 101, 0]), (7, [0xb2, 100, 0]), (7, [0xb2, 6, 2]),
            (7, [0xe2, 0, 72]), (7, [0x92, 60, 64]), (7, [0xe2, 0, 48]),
            (7, [0x82, 60, 64]), (7, [0xe2, 0, 64]),
        ]);

        inst.live.settings.unticked = RESET_RANGE | RESET_PITCH;
        inst.scheduled_note_start(0, 60, 0.5, 0.0, levels(5), 13);
        inst.tune_scheduled(0, 60, 0.25, 13);
        inst.process(48_000, &mut [0.0; 32], &mut [0.0; 32]);
        inst.reset();
        let got: Vec<_> = std::iter::from_fn(|| q.pop()).map(|o| (o.port, o.bytes)).collect();
        assert_eq!(got, [(9, [0xe5, 0, 72]), (9, [0x95, 60, 64]), (9, [0x85, 60, 64])]);

        inst.live.settings.send_levels = false;
        inst.midi_control_levels(0.25, -0.5);
        inst.note_start(6, 64, 0.5, 0.0, levels(2));
        inst.tune(6, 64, -0.25);
        inst.process(48_000, &mut [0.0; 32], &mut [0.0; 32]);
        assert_eq!(q.pop().map(|o| (o.port, o.bytes)), Some((9, [0x92, 64, 64])));
        assert!(q.pop().is_none());
    }

    #[test]
    fn color_mapped_project_runs_same_key_notes_and_bends_on_independent_channels() {
        use crate::{project_io, session::Session, settings_file::SettingsStore, transport::Transport};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::{ControlPoint, Note, Project};

        let dir = std::env::temp_dir().join(format!("lemon-midi-out-colors-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Color channels.lemon");
        let mut p = crate::projects::test_project();
        p.tempo = Some(120.0);
        make_midi_out(&mut p.channels[0], &Settings { channel: 4, port: 7, map_color: true, ..Settings::default() });
        p.channels[0].volume = 0.5;
        p.channels[0].pan = 0.0;
        p.channels[0].misc.pitch_range = 2;
        let index = p.channels[0].index;
        let note = |position, color, fine_pitch| {
            let mut note = Note { key: 69, length: 24, fine_pitch, ..Note::step(index, position) };
            note.set_colour(color);
            note
        };
        p.patterns[0].notes = vec![note(0, 2, 124), note(12, 9, 116)];
        p.patterns[0].controls = vec![
            ControlPoint::new(4, index, ControlPoint::VOLUME, 3600),
            ControlPoint::new(8, index, ControlPoint::PAN, 9600),
            ControlPoint::new(9, index, ControlPoint::VOLUME, 3600),
            ControlPoint::new(20, index, ControlPoint::VOLUME, 10_000),
        ];
        let state = p.channels[0].plugin_state.clone();
        let mut session = Session::new(p, Transport::new(None), SettingsStore::memory());
        let (saved, message) = project_io::save(&mut session, &path);
        assert!(saved.is_ok(), "{message}");
        let mut opened = Session::new(Project::default(), Transport::new(None), SettingsStore::memory());
        project_io::open_headless(&mut opened, &path).unwrap();
        assert_eq!(opened.project.channels[0].plugin_state, state);
        let q = Arc::new(ArrayQueue::new(64));
        let inst = MidiOutInstrument::new(Live::of(&opened.project.channels[0]), q.clone());
        let mut samples = SampleLibrary::new(None);
        let mut engine = Engine::new(&opened.project, &mut samples, 48_000, PlayMode::Pattern(1));
        engine.set_instrument(0, Arc::new(std::sync::Mutex::new(inst)));
        let mut notes = Vec::new();
        let mut bends = Vec::new();
        let mut controls = Vec::new();
        for tick in 0..40 {
            engine.process(&mut [0.0; 500]);
            while let Some(out) = q.pop() {
                match out.bytes {
                    [status, key, _] if matches!(status & 0xf0, 0x80 | 0x90) => {
                        notes.push((tick, out.port, status, key, bends.len()));
                    }
                    [0xe2 | 0xe9, ..] => bends.push((tick, out.port, out.bytes)),
                    [0xb4, 7 | 10, _] => controls.push((tick, out.port, out.bytes)),
                    _ => {}
                }
            }
        }
        assert_eq!(bends, [(0, 7, [0xe2, 102, 76]), (12, 7, [0xe9, 26, 51])]);
        assert_eq!(notes, [(0, 7, 0x92, 69, 1), (12, 7, 0x99, 69, 2), (24, 7, 0x82, 69, 2), (36, 7, 0x89, 69, 2)]);
        assert_eq!(controls, [
            (0, 7, [0xb4, 10, 64]), (0, 7, [0xb4, 7, 64]), (4, 7, [0xb4, 7, 36]),
            (8, 7, [0xb4, 10, 96]), (20, 7, [0xb4, 7, 100]),
        ]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_midi_out_controller_pages_send_saved_assignments_and_song_automation() {
        use crate::{project_io, session::Session, settings_file::SettingsStore, transport::Transport};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::{ControlPoint, Project, midi_out::{Knob, Message}, target::PLUGIN_PARAM};

        let dir = std::env::temp_dir().join(format!("lemon-midi-controls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("MIDI controls.lemon");
        let mut p = crate::projects::test_project();
        p.tempo = Some(120.0);
        let ch = &mut p.channels[0];
        make_midi_out(ch, &Settings { channel: 4, port: 7, unticked: RESET_MASK & !RESET_CUT, ..Settings::default() });
        let mut pages = Controllers::default();
        pages.page_names[2] = "Expression ♫".into();
        for (slot, message, channel, position) in [
            (0, Message::Cc(11), None, 0),
            (1, Message::Rpn(327), Some(2), 4096),
            (2, Message::Nrpn(451), Some(8), 8192),
            (3, Message::ChannelPressure, None, 4096),
            (4, Message::Note { velocity: 99 }, Some(11), 0),
        ] {
            let mut knob = Knob::new(message);
            knob.enabled = true;
            knob.position = position;
            knob.channel = channel;
            knob.label = format!("Control {slot}");
            pages.knobs.insert(slot, knob);
        }
        pages.knobs.get_mut(&4).unwrap().low = 36;
        pages.knobs.get_mut(&4).unwrap().high = 48;
        ch.midi_out_controllers = Some(Box::new(pages.clone()));
        let raw = ch.plugin_state.clone();
        let index = ch.index;
        p.patterns[0].controls = [
            (4, 0, MAX_POSITION),
            (8, 4, MAX_POSITION),
            (12, 4, 8192),
            (16, 4, 0),
        ].into_iter().map(|(tick, slot, value)| {
            ControlPoint::new(tick, index, PLUGIN_PARAM + slot, i32::from(value))
        }).collect();
        let mut current = Session::new(p, Transport::new(None), SettingsStore::memory());
        let (saved, message) = project_io::save(&mut current, &path);
        assert!(saved.is_ok(), "{message}");
        let mut opened = Session::new(Project::default(), Transport::new(None), SettingsStore::memory());
        project_io::open_headless(&mut opened, &path).unwrap();
        let ch = &opened.project.channels[0];
        assert_eq!(ch.midi_out_controllers.as_deref(), Some(&pages));
        assert_eq!(ch.plugin_state, raw);

        let queue = Arc::new(ArrayQueue::new(64));
        let mut inst = MidiOutInstrument::new(Live::of(ch), queue.clone());
        inst.set_controller_pages(ch.midi_out_controllers.as_deref(), false);
        assert!(queue.pop().is_none());
        let mut samples = SampleLibrary::new(None);
        let mut engine = Engine::new(&opened.project, &mut samples, 48_000, PlayMode::Pattern(1));
        engine.set_instrument(0, Arc::new(std::sync::Mutex::new(inst)));
        let mut received = Vec::new();
        for tick in 0..20 {
            engine.process(&mut [0.0; 500]);
            received.extend(std::iter::from_fn(|| queue.pop()).map(|out| {
                assert_eq!(out.port, 7);
                (tick, out.bytes, out.len)
            }));
        }
        assert_eq!(received, [
            (0, [0xb4, 11, 0], 3),
            (0, [0xb2, 101, 2], 3), (0, [0xb2, 100, 71], 3), (0, [0xb2, 6, 32], 3), (0, [0xb2, 38, 0], 3),
            (0, [0xb2, 101, 127], 3), (0, [0xb2, 100, 127], 3),
            (0, [0xb8, 99, 3], 3), (0, [0xb8, 98, 67], 3), (0, [0xb8, 6, 64], 3), (0, [0xb8, 38, 0], 3),
            (0, [0xb8, 99, 127], 3), (0, [0xb8, 98, 127], 3),
            (0, [0xd4, 32, 0], 2),
            (4, [0xb4, 11, 127], 3),
            (8, [0x9b, 48, 99], 3), (12, [0x8b, 48, 64], 3), (12, [0x9b, 42, 99], 3),
            (16, [0x8b, 42, 64], 3),
        ]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The groups of the measured conversion (spec §4): 1, 2 and 4 kept, none, 15 and 19 given 3, 5, 6, 7, 8.
    #[test]
    fn cut_groups_as_measured() {
        assert_eq!(cut_groups(&[0, 4, 15, 0, 1, 0, 19, 2]), vec![3, 4, 5, 6, 1, 7, 8, 2]);
        assert_eq!(cut_groups(&[2, 2]), vec![2, 1]);
    }


}
