// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Generator plugins as engine instruments: a channel can be played by an external instrument (a hosted CLAP plugin)
//! instead of a sample. The instance outlives engines (Lemon Studio rebuilds the engine on every edit), so it is shared
//! behind a mutex; the audio thread only ever `try_lock`s it.
//!
// spec: plugins/plugin-formats.md (hosting: threading)

use std::fmt;
use std::sync::{Arc, Mutex};

/// Frames over which a voice glides to each gain `Instrument::voice_gain` gives it after its first. The engine gives
/// an audio clip's voice its gain every this many frames of a tick, each time the gain due this many frames later.
pub const VOICE_GAIN_FRAMES: u32 = 32;

/// A note emitted by a plugin after processing a block, with a frame offset and normalized velocity.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NoteOutput {
    pub offset: u32,
    pub key: u8,
    pub channel: u8,
    pub velocity: f32,
    pub on: bool,
    pub port: u32,
    /// A plugin's own note ID. MIDI 1 note messages only identify a key and channel.
    pub voice: Option<i32>,
}

impl NoteOutput {
    pub fn releases(&self, start: &NoteOutput) -> bool {
        self.port == start.port && match self.voice {
            Some(voice) => start.voice == Some(voice),
            None => (self.channel, self.key) == (start.channel, start.key),
        }
    }
}

/// A plugin's non-note MIDI message at its sample offset within the current block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiOutput {
    pub offset: u32,
    pub port: u32,
    pub bytes: [u8; 3],
}

/// An instrument's named event output. Files store the stable ID, while events carry the current index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteOutputPort {
    pub id: u32,
    pub index: u32,
    pub name: String,
}

/// A short message on a virtual MIDI port, timed within the generator block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiPortEvent {
    pub port: u8,
    pub offset: u32,
    pub bytes: [u8; 3],
}

/// Voice IDs reserved for a MIDI channel and key on an instrument's virtual input.
pub(crate) const MIDI_PORT_NOTE_ID: u32 = 1 << 30;

pub fn midi_port_note_id(channel: u8, key: u8) -> u32 {
    MIDI_PORT_NOTE_ID | (u32::from(channel & 15) << 7) | u32::from(key & 127)
}

/// A note-driven stereo generator.
pub trait Instrument: Send {
    /// Starts a note `offset` frames into the next `process` call. Velocity 0..=1 (FL velocity / 128).
    fn note_on(&mut self, offset: u32, key: u8, velocity: f32);
    /// Ends a note `offset` frames into the next `process` call.
    fn note_off(&mut self, offset: u32, key: u8);
    /// Ends a scheduled note with its release velocity (0..=128, 64 is neutral). Instruments without release
    /// velocity support receive their usual note off.
    fn note_release(&mut self, offset: u32, key: u8, _velocity: u8) {
        self.note_off(offset, key);
    }
    /// Releases only the scheduled note with `id` where the instrument can address individual voices. `None` is a
    /// forced stop or cut with the instrument's usual note-off velocity.
    fn scheduled_note_off(&mut self, offset: u32, key: u8, velocity: Option<u8>, _id: u32) {
        match velocity {
            Some(velocity) => self.note_release(offset, key, velocity),
            None => self.note_off(offset, key),
        }
    }
    /// Starts a note `start` (0..1) of the way into the instrument's sample (a trimmed audio clip; spec:
    /// plugins/lemon-sampler.md §7). Instruments without a sample start position play it from the top.
    fn note_on_from(&mut self, offset: u32, key: u8, velocity: f32, start: f32) {
        let _ = start;
        self.note_on(offset, key, velocity);
    }
    /// Starts a note with its own pan and mod X / Y (spec: audio/voice-levels.md "The note's own levels") and, when
    /// `start` > 0, that far into the sample (`note_on_from`). The engine starts every note of a song this way. Default:
    /// the levels are dropped (the instrument has no way to take them) and the note starts with `note_on_from` /
    /// `note_on`.
    fn note_start(&mut self, offset: u32, key: u8, velocity: f32, start: f32, levels: NoteLevels) {
        let _ = levels;
        if start > 0.0 {
            self.note_on_from(offset, key, velocity, start);
        } else {
            self.note_on(offset, key, velocity);
        }
    }
    /// Starts a note whose later note-off names `id` even when several voices use the same key.
    fn scheduled_note_start(&mut self, offset: u32, key: u8, velocity: f32, start: f32, levels: NoteLevels, _id: u32) {
        self.note_start(offset, key, velocity, start, levels);
    }
    /// Cuts a note at once, whatever its envelope (the end of an audio clip). Default: a note off.
    fn choke(&mut self, offset: u32, key: u8) {
        self.note_off(offset, key);
    }
    /// Starts an audio clip's voice as `note_start` does, named `voice` for `voice_gain` and `voice_choke` (two clips
    /// of one channel overlap on the same key). `end` (0..1 of the sample, 0 = none) is the clip's trimmed end, where
    /// an instrument that [`voice_ends`](Self::voice_ends) ends the voice. Default: `note_start`.
    fn voice_start(
        &mut self,
        offset: u32,
        key: u8,
        velocity: f32,
        start: f32,
        end: f32,
        levels: NoteLevels,
        voice: u32,
    ) {
        let _ = (voice, end);
        self.note_start(offset, key, velocity, start, levels);
    }
    /// True for an instrument that ends an audio clip's voice at the `end` `voice_start` gives it, through its declick
    /// closing (spec: audio/audio-clips.md "What a clip plays"): the engine then chokes the voice only at the song's
    /// end. Default false: the engine chokes it at the clip's end tick.
    fn voice_ends(&self) -> bool {
        false
    }
    /// True for an instrument that puts `voice_gain` on its voices one by one. Default false: the engine puts an audio
    /// clip's fades and gain on the instrument's whole output, which is right only while one clip plays at a time.
    fn voice_gains(&self) -> bool {
        false
    }
    /// The gain of voice `voice` (its audio clip's fades and gain; spec: audio/audio-clips.md "Fades and clip gain")
    /// `offset` frames into the next `process` call: the first one a voice is given (at its start) it takes at once;
    /// each later one it reaches in a straight line over the [`VOICE_GAIN_FRAMES`] frames from `offset`, from where it
    /// stands. A gain for a voice that has ended is ignored. Default: ignored.
    fn voice_gain(&mut self, offset: u32, voice: u32, gain: f32) {
        let _ = (offset, voice, gain);
    }
    /// Cuts voice `voice` of `key` as `choke` does (its audio clip's end), leaving the key's other voices. Default:
    /// `choke`.
    fn voice_choke(&mut self, offset: u32, key: u8, voice: u32) {
        let _ = voice;
        self.choke(offset, key);
    }
    /// Tunes the sounding voices of `key` to `semitones` from the key's own pitch (portamento glides; spec:
    /// audio/channel-voices.md). Default: ignored (no glide).
    fn tune(&mut self, offset: u32, key: u8, semitones: f32) {
        let _ = (offset, key, semitones);
    }
    /// Whether tuning can address a scheduled voice separately from the other voices of its key.
    fn tunes_scheduled(&self) -> bool {
        false
    }
    /// Tunes the scheduled voice named at note-on.
    fn tune_scheduled(&mut self, offset: u32, key: u8, semitones: f32, _id: u32) {
        self.tune(offset, key, semitones);
    }
    /// The pitch-bend range (semitones) the plugin wrapper keeps for the plugin (spec: flp/events/plugins.md, record
    /// 1): an instrument that cannot take a note's tuning plays `tune` as MIDI pitch bend scaled by it ([`TuningBend`]).
    /// Default: ignored.
    fn set_bend_range(&mut self, semitones: u32) {
        let _ = semitones;
    }
    /// True for an instrument that plays every `tune` it is given: a plugin channel's pitch (root note, fine tune,
    /// pitch knob, main pitch) reaches its notes as their tuning alone. Default false: the engine moves the keys it
    /// plays by the channel pitch's whole semitones and tunes only what is left, as most VST and CLAP instruments
    /// ignore a note's tuning (a VST 2 instrument has no way to take one).
    fn takes_tuning(&self) -> bool {
        false
    }
    /// True for an instrument that plays `tune` as MIDI pitch bend ([`TuningBend`]: VST 2, and CLAP or VST 3 plugins
    /// that read MIDI only). Its notes keep their keys and the bend carries the whole of the channel's pitch, as FL's
    /// wrapper sends a channel's pitch to a VST plugin (measured on FL 12: a channel at -80 cents, with the wrapper's
    /// range at 12 semitones, played a 2-semitone-range plugin 13 cents flat). Default false.
    fn tunes_by_bend(&self) -> bool {
        false
    }
    /// Renders `left.len()` frames at `rate`, overwriting both buffers.
    fn process(&mut self, rate: u32, left: &mut [f32], right: &mut [f32]);
    /// The extra outputs the instrument has besides its main one (a plugin's output buses after the first, each heard
    /// as a stereo pair; spec: audio/multi-output.md). Valid once the instrument is active. Default: none.
    fn extra_outputs(&self) -> usize {
        0
    }
    /// `process`, also filling the extra outputs: with `n = left.len()`, extra output `k`'s left side goes to
    /// `extra[2kn..(2k+1)n]` and its right side to `extra[(2k+1)n..(2k+2)n]`, for as many outputs as `extra` holds.
    /// An output the instrument doesn't have, or doesn't fill, is silence. Default: `process` and silent extras.
    fn process_extra(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], extra: &mut [f32]) {
        extra.fill(0.0);
        self.process(rate, left, right);
    }
    /// A processor with note output and no audio ports. Valid after activation.
    fn note_only(&self) -> bool {
        false
    }
    /// True while the instrument still has sound to deliver (ringing voices, a long sample): the engine keeps
    /// processing it instead of stopping after its idle tail. Valid after `process`.
    fn active(&self) -> bool {
        false
    }
    /// The voices the instrument has sounding, as far as the host knows them (spec: audio/voices.md §2). Valid after
    /// `process` and `reset`. Default: none.
    fn voices(&self) -> usize {
        0
    }
    /// Silences the instrument at once: every voice, tail and queued note is dropped (Stop). Called with no
    /// stream processing the instrument.
    fn reset(&mut self) {}
    /// Sets parameter `index` (its position in the plugin's parameter list) to normalized `value` (0..1) `offset`
    /// frames into the next `process` call (automation; spec: plugins/plugin-parameters.md §2). Default: ignored.
    fn param(&mut self, offset: u32, index: u32, value: f64) {
        let _ = (offset, index, value);
    }
    /// True for an instrument that takes automated parameter values once per tick, at offset 0 of the tick's
    /// `process` call, as the automation clip hands them on (FL native plugins: spec plugins/fruity-abi.md
    /// "Parameters"). Default false: values every few frames inside the tick (spec: plugins/plugin-parameters.md §2).
    fn tick_params(&self) -> bool {
        false
    }
    /// `tick_params` for parameter `index` alone: a channel's container's members each take theirs as their plugin does
    /// (`crate::chain`).
    fn tick_params_at(&self, index: u32) -> bool {
        let _ = index;
        self.tick_params()
    }
    /// The plain range (min, max) of parameter `index` as the plugin states it: what a pattern control point on the
    /// parameter is read against (`os_model::target::plugin_point_level`). Default: unknown (such points do nothing).
    fn param_range(&self, index: usize) -> Option<(f64, f64)> {
        let _ = index;
        None
    }
    /// The channel's levels for the next `process` call. An instrument that works the volume and pan into its voices
    /// itself returns true, and the engine then adds its output unchanged (FL native generators get them in their
    /// voices' final levels: spec plugins/fruity-abi.md "Voices"). Default: false, the engine applies the volume and
    /// pan to the output (and the mod X / Y go nowhere).
    fn channel_levels(&mut self, levels: ChannelLevels) -> bool {
        let _ = levels;
        false
    }
    /// The channel's normalized volume and pan controls at this tick, before the audio gain law.
    fn midi_control_levels(&mut self, _volume: f64, _pan: f64) {}
    /// True for a third-party plugin, which FL plays through its plugin wrapper: when the engine applies the channel's
    /// volume and pan to its output (`channel_levels` false), it splits twice the volume (`sqrt(2)` of it on each side
    /// of a centred channel). Measured on FL 12.5.1: a VST 2 plugin that plays a constant 0.25 came out of a channel
    /// exactly twice as loud as the pan split of the volume gives. Default false (Lemon Studio's own instruments, which
    /// stand in for FL's native ones).
    fn wrapper_levels(&self) -> bool {
        false
    }
    /// The channel's envelopes, LFOs and filter, given before each tick's `process` call, whose first frame starts the
    /// tick. An instrument that runs them on its voices takes them (FL native generators: spec plugins/fruity-abi.md
    /// "Voices"). Default: ignored (the instrument has envelopes of its own, or none).
    fn channel_voicing(&mut self, voicing: &ChannelVoicing) {
        let _ = voicing;
    }
    /// Where the song is during the next `process` call (playback only; without a call the transport is stopped).
    /// Default: ignored.
    fn transport(&mut self, info: &TransportInfo) {
        let _ = info;
    }
    /// A short MIDI message other than a note (status including channel, data 1, data 2):
    /// controller (0xB0), pitch bend (0xE0), channel and key pressure (0xD0, 0xA0), program change (0xC0), `offset`
    /// frames into the next `process` call (spec: ui/midi-settings.md §4). Default: ignored.
    fn midi(&mut self, offset: u32, bytes: [u8; 3]) {
        let _ = (offset, bytes);
    }
    /// Receives a message from a project's virtual MIDI port, including note messages.
    fn port_midi(&mut self, offset: u32, bytes: [u8; 3]) {
        self.midi(offset, bytes);
    }
    /// True for a generator that supplies the project's virtual MIDI ports.
    fn sends_midi_ports(&self) -> bool {
        false
    }
    /// Capture virtual output while at least one instrument listens. Turning this off discards undelivered messages.
    fn capture_midi_ports(&mut self, _enabled: bool) {}
    /// Append captured messages and keep the source's storage for subsequent blocks.
    fn drain_midi_ports(&mut self, _events: &mut Vec<MidiPortEvent>) {}
    /// Discover named output ports on the control thread.
    fn note_output_ports(&self) -> Vec<NoteOutputPort> {
        Vec::new()
    }
    /// Prepare the output collector on the control thread. Returns whether this instrument has note outputs.
    fn capture_note_output(&mut self, _enabled: bool) -> bool {
        false
    }
    /// Append this block's generated notes, keeping the plugin's allocation for the next block.
    /// False means the source has stopped supplying events.
    fn drain_note_output(&mut self, _events: &mut Vec<NoteOutput>) -> bool {
        false
    }
    /// Append the channel messages generated for an internal event cable. Uses the same capture lifetime as notes.
    fn drain_midi_output(&mut self, _events: &mut Vec<MidiOutput>) {}
    /// The delay the instrument puts its output out late by, in samples, as it reports it (a hosted plugin's latency).
    /// The engine reads it right after `process` and delays the channel's other paths to match (spec:
    /// audio/delay-compensation.md). Default: none.
    fn reported_delay(&self) -> u32 {
        0
    }
}

/// A channel's levels as its instrument gets them (spec: audio/voice-levels.md "The channel's levels").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelLevels {
    /// A gain: the level curve of the volume times that of the volume multiplier; 0 when the channel is off.
    pub volume: f32,
    /// The pan with the pan offset added, -1..1 and beyond (not clamped).
    pub pan: f32,
    /// Mod X and mod Y: the offsets of the level adjustments, plus how far automation has moved the filter's cutoff /
    /// resonance knob from its stored position.
    pub mod_x: f32,
    pub mod_y: f32,
}

impl Default for ChannelLevels {
    fn default() -> Self {
        ChannelLevels { volume: 1.0, pan: 0.0, mod_x: 0.0, mod_y: 0.0 }
    }
}

/// A channel's envelopes, LFOs and filter as an instrument that runs them on its own voices gets them (spec:
/// plugins/fruity-abi.md "Voices", the channel's envelopes, LFOs and filter; audio/envelopes-and-lfos.md,
/// audio/channel-filter.md).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelVoicing {
    /// The five records: pan, volume, mod X, mod Y, pitch.
    pub records: [os_dsp::articulator::Record; 5],
    /// The filter's cutoff and resonance knobs as stored (0..256) and its type (0..7). The channel's mod X / Y offsets
    /// and automation's moves of the two knobs are in `ChannelLevels::mod_x` / `mod_y`.
    pub cutoff: i32,
    pub resonance: i32,
    pub filter_type: i32,
    /// Ticks per quarter note.
    pub ppq: u16,
}

impl Default for ChannelVoicing {
    /// A new channel's: its records, the filter open.
    fn default() -> Self {
        ChannelVoicing { records: os_dsp::articulator::Record::new_channel_records(), cutoff: 256, resonance: 0, filter_type: 0, ppq: 96 }
    }
}

impl ChannelVoicing {
    /// A channel's, from the project. A volume record exactly as the model fills a record the file does not have is
    /// taken as a new channel's (its flag of value 4 keeps the volume at 1 while the envelope is off; a Lemon Studio
    /// choice: channels made here, or read without records, must not fall silent).
    pub fn of(ch: &os_model::Channel, ppq: u16) -> ChannelVoicing {
        use os_dsp::articulator::Record;
        let records = std::array::from_fn(|k| {
            let e = &ch.envelopes[k];
            if k == Record::VOLUME && *e == os_model::Envelope::default() {
                return Record::new_channel(k);
            }
            Record {
                flags: e.flags,
                on: e.enabled,
                delay: e.delay,
                attack: e.attack,
                hold: e.hold,
                decay: e.decay,
                sustain: e.sustain,
                release: e.release,
                amount: e.amount,
                lfo_delay: e.lfo_delay,
                lfo_attack: e.lfo_attack,
                lfo_amount: e.lfo_amount,
                lfo_speed: e.lfo_speed,
                lfo_shape: e.lfo_shape,
                attack_tension: e.attack_tension,
                decay_tension: e.decay_tension,
                release_tension: e.release_tension,
            }
        });
        ChannelVoicing { records, cutoff: ch.sound.cutoff, resonance: ch.sound.resonance, filter_type: ch.sound.filter_type, ppq }
    }
}

/// A note's own levels besides its velocity and pitch (spec: audio/voice-levels.md "The note's own levels"): pan
/// -1..1 (`(pan byte - 64) / 64`), mod X / mod Y -1..0.992 (`(byte - 128) / 128`), and the MIDI channel it is played on.
/// Default: centred, no offsets, MIDI channel 1.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NoteLevels {
    pub pan: f32,
    pub mod_x: f32,
    pub mod_y: f32,
    /// The MIDI channel, 0..15 (0 = channel 1): a MIDI device's own for a live note on a channel with MIDI channel
    /// through ticked (spec: ui/channel-rack.md §18), else 0. A hosted plugin gets the note, and its end, on it.
    pub channel: u8,
}

impl NoteLevels {
    /// The levels of a note's pan, mod X and mod Y bytes.
    pub fn of_bytes(pan: u8, mod_x: u8, mod_y: u8) -> NoteLevels {
        NoteLevels { pan: (f32::from(pan) - 64.0) / 64.0, mod_x: (f32::from(mod_x) - 128.0) / 128.0, mod_y: (f32::from(mod_y) - 128.0) / 128.0, channel: 0 }
    }
}

/// The song position and tempo a hosted plugin sees (tempo-synced delays, arpeggiators, LFOs). The engine gives it
/// before each `process` while it plays; it describes the call's first frame.
// spec: plugins/vst3-hosting.md §1 (transport)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransportInfo {
    pub playing: bool,
    /// Beats (quarter notes) per minute.
    pub tempo: f64,
    /// Position in frames from the start of the song / pattern.
    pub frame: u64,
    /// The same position in quarter notes.
    pub beats: f64,
    /// Start of the bar the position is in, in quarter notes.
    pub bar_start: f64,
    /// Bar number of that bar, from 0.
    pub bar: i32,
    pub numerator: u16,
    pub denominator: u16,
    /// The loop being played (pattern playback), in quarter notes.
    pub looping: Option<(f64, f64)>,
}

impl TransportInfo {
    /// Frames per quarter note at `rate`.
    pub fn frames_per_beat(&self, rate: u32) -> f64 {
        f64::from(rate) * 60.0 / self.tempo.max(1.0)
    }

    /// The same transport `frames` frames later (a block split into chunks).
    pub fn advanced(&self, frames: u64, rate: u32) -> TransportInfo {
        if frames == 0 {
            return *self;
        }
        self.at_position(self.frame + frames, self.beats + frames as f64 / self.frames_per_beat(rate))
    }

    /// Sets the independent sample and musical positions, including the musical position of the bar.
    pub(crate) fn at_position(self, frame: u64, beats: f64) -> TransportInfo {
        let bar_len = f64::from(self.numerator.max(1)) * 4.0 / f64::from(self.denominator.max(1));
        let bar = (beats / bar_len).floor();
        TransportInfo { frame, beats, bar_start: bar * bar_len, bar: bar as i32, ..self }
    }
}

/// The pitch-bend range a plugin is given when its wrapper keeps none: 12 semitones, what FL Studio's wrapper stores
/// for new plugins.
pub const DEFAULT_BEND_RANGE: u32 = 12;

/// Glides for an instrument that cannot take a note's tuning (a VST 2 plugin, a CLAP plugin that reads MIDI only, a
/// VST 3 plugin without a tuning note expression): the keys' tunings become one MIDI pitch bend, ±`range` semitones
/// over the full wheel. A Lemon Studio choice (spec: audio/channel-voices.md, "Plugins that cannot take a tuning"). A
/// bend moves every note of the channel, so it follows the key tuned or started last: right for a mono or portamento
/// line and for slide notes, which move all voices by the same amount; a glide under a held chord moves the chord too.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TuningBend {
    range: u32,
    /// The bend last sent (14 bits, 8192 = centre).
    sent: u16,
    /// The key the bend follows and its tuning in semitones.
    key: Option<u8>,
    tune: f32,
    /// The bend was set for `key` ahead of its note (`tune` before `note_on`): the note keeps it.
    ahead: bool,
}

impl Default for TuningBend {
    fn default() -> Self {
        TuningBend { range: DEFAULT_BEND_RANGE, sent: 8192, key: None, tune: 0.0, ahead: false }
    }
}

impl TuningBend {
    /// The range in semitones (1..=48; others are taken as the default).
    pub fn set_range(&mut self, semitones: u32) {
        self.range = if (1..=48).contains(&semitones) { semitones } else { DEFAULT_BEND_RANGE };
    }

    /// A note of `key` starts: the bend follows it, untuned until its `tune`, unless it was tuned just before
    /// (the engine tunes a key ahead of its note). The pitch-bend message to send before the note, if the bend moves.
    pub fn note_on(&mut self, key: u8) -> Option<[u8; 3]> {
        if std::mem::take(&mut self.ahead) && self.key == Some(key) {
            return None;
        }
        self.key = Some(key);
        self.tune = 0.0;
        self.bend()
    }

    /// Key `key` is tuned to `semitones`: the message to send, if the bend moves. A note of `key` that starts next
    /// keeps it.
    pub fn tune(&mut self, key: u8, semitones: f32) -> Option<[u8; 3]> {
        self.key = Some(key);
        self.tune = semitones;
        self.ahead = true;
        self.bend()
    }

    /// Stop: the bend is centred; the message to send if it was not.
    pub fn reset(&mut self) -> Option<[u8; 3]> {
        self.key = None;
        self.tune = 0.0;
        self.ahead = false;
        self.bend()
    }

    fn bend(&mut self) -> Option<[u8; 3]> {
        let v = (8192.0 + f64::from(self.tune) / f64::from(self.range) * 8192.0).round().clamp(0.0, 16383.0) as u16;
        if v == self.sent {
            return None;
        }
        self.sent = v;
        Some([0xE0, (v & 0x7F) as u8, (v >> 7) as u8])
    }
}

pub type SharedInstrument = Arc<Mutex<dyn Instrument>>;

/// A channel's instrument, if it has one.
#[derive(Clone, Default)]
pub struct Slot(pub Option<SharedInstrument>);

impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Slot(instrument)" } else { "Slot(none)" })
    }
}

/// One auxiliary input of a hosted effect, with a slice for each side of the current block.
pub type EffectInput<'a> = (&'a [f32], &'a [f32]);

/// An insert effect plugin hosted in a mixer slot (a CLAP effect): stereo in, stereo out. Shared like instruments,
/// because the instance outlives engine rebuilds; the audio thread only `try_lock`s it (a busy instance passes the
/// sound through unchanged).
// spec: ui/mixer.md §7 (effect slots)
pub trait HostedEffect: Send {
    /// Whether a silent slot owes the host a processing block. This check must never wait or call plug-in code.
    fn process_requested_fx(&self) -> bool {
        false
    }
    /// Processes `left.len()` frames at `rate` in place.
    fn process_fx(&mut self, rate: u32, left: &mut [f32], right: &mut [f32]);
    /// `process_fx` with the slot's sidechain input `key` (left, right; as long as `left`) for the plugin's first
    /// auxiliary input bus (spec: audio/sidechain.md "Hosted plugins' input buses"). A plugin without one ignores it.
    fn process_fx_keyed(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], key: (&[f32], &[f32])) {
        let _ = key;
        self.process_fx(rate, left, right);
    }
    /// Whether an unassigned first auxiliary input hears the effect's main input.
    fn key_from_main_fx(&self) -> bool {
        true
    }
    /// Number of stereo output pairs after the main output. Valid after plugin activation.
    fn extra_outputs_fx(&self) -> usize {
        0
    }
    /// Processes the main signal, with optional sidechain input, and fills the extra output pairs in
    /// [`Instrument::process_extra`]'s layout. An empty `extra` requests only the main signal.
    /// Returns false if processing was unavailable, so the mixer can discard pending auxiliary samples.
    fn process_fx_extra(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], key: Option<(&[f32], &[f32])>, extra: &mut [f32]) -> bool {
        extra.fill(0.0);
        match key {
            Some(key) => self.process_fx_keyed(rate, left, right, key),
            None => self.process_fx(rate, left, right),
        }
        true
    }
    /// Processes independent auxiliary inputs and optional extra outputs. Auxiliary input index zero is the first
    /// key bus. An absent index or `None` supplies silence. The default preserves legacy first-key processing.
    fn process_fx_buses(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], inputs: &[Option<EffectInput<'_>>], extra: &mut [f32]) -> bool {
        self.process_fx_extra(rate, left, right, inputs.first().copied().flatten(), extra)
    }
    /// Drops tails and delay lines (Stop).
    fn reset_fx(&mut self) {}
    /// [`Instrument::param`] for effects: parameter `index` to normalized `value`, `offset` frames into the next
    /// `process_fx` call.
    fn param_fx(&mut self, offset: u32, index: u32, value: f64) {
        let _ = (offset, index, value);
    }
    /// [`Instrument::tick_params`] for effects.
    fn tick_params_fx(&self) -> bool {
        false
    }
    /// `tick_params_fx` for parameter `index` alone: a container's members each take theirs as their effect does
    /// (`crate::chain`).
    fn tick_params_at(&self, index: u32) -> bool {
        let _ = index;
        self.tick_params_fx()
    }
    /// [`Instrument::param_range`] for effects.
    fn param_range_fx(&self, index: usize) -> Option<(f64, f64)> {
        let _ = index;
        None
    }
    /// [`Instrument::transport`] for effects: the song position during the next `process_fx` call.
    fn transport_fx(&mut self, info: &TransportInfo) {
        let _ = info;
    }
    /// [`Instrument::reported_delay`] for effects: the samples the effect puts its output out late by, read right
    /// after `process_fx` (spec: audio/delay-compensation.md).
    fn reported_delay_fx(&self) -> u32 {
        0
    }
    /// A controller plugin's output `k` (0..1) as its last block left it, for the links that read it (spec:
    /// plugins/lemon-peak-controller.md "Links"). `None`: no such output (yet).
    fn control_fx(&self, k: usize) -> Option<f32> {
        let _ = k;
        None
    }
}

pub type SharedEffect = Arc<Mutex<dyn HostedEffect>>;

#[cfg(test)]
mod tests {
    use super::*;

    /// Tunings become a pitch bend over the range, centred again for a new note; nothing is sent while it stays.
    #[test]
    fn tunings_as_a_pitch_bend() {
        let mut b = TuningBend::default();
        assert_eq!(b.note_on(60), None, "centred already");
        assert_eq!(b.tune(60, 6.0), Some([0xE0, 0x00, 0x60]), "half the range up: 12288");
        assert_eq!(b.tune(60, 6.0), None);
        assert_eq!(b.tune(60, -12.0), Some([0xE0, 0x00, 0x00]));
        assert_eq!(b.tune(60, -30.0), None, "clamped at the bottom");
        assert_eq!(b.tune(60, 12.0), Some([0xE0, 0x7F, 0x7F]), "the top is 16383");
        assert_eq!(b.note_on(64), Some([0xE0, 0x00, 0x40]), "a new note starts centred");
        b.set_range(2);
        assert_eq!(b.tune(64, 1.0), Some([0xE0, 0x00, 0x60]));
        b.set_range(0);
        assert_eq!(b.tune(64, 3.0), Some([0xE0, 0x00, 0x50]), "an unusable range is the default 12: 10240");
        assert_eq!(b.reset(), Some([0xE0, 0x00, 0x40]));
    }

    /// A key tuned just before its note keeps the bend when the note starts (nothing is sent); a note of another key,
    /// or a second note of the key, starts centred.
    #[test]
    fn a_bend_set_ahead_of_its_note_stays() {
        let mut b = TuningBend::default();
        assert_eq!(b.tune(60, -0.8), Some([0xE0, 94, 59]), "8192 - 0.8 / 12 * 8192 = 7646");
        assert_eq!(b.note_on(60), None, "kept for its note");
        assert_eq!(b.note_on(60), Some([0xE0, 0x00, 0x40]), "the next note starts centred");
        assert_eq!(b.tune(62, -0.8), Some([0xE0, 94, 59]));
        assert_eq!(b.note_on(64), Some([0xE0, 0x00, 0x40]), "another key starts centred");
    }
}
