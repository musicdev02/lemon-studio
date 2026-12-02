// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The channel menu's Burn MIDI to ▸ Current pattern / New pattern (spec: ui/channel-rack.md §18, Lemon Studio's
//! design): the notes a channel generates from its notes in the current pattern, written as notes. Two sources:
//!
//! - the channel's own echo delay, arpeggiator and gate (the Misc tab), applied to the pattern's loops and notes
//!   over its playback window (spec: audio/channel-misc.md). The burn switches the materialized processors off;
//! - the notes a hosted CLAP or VST 3 instrument puts out (an arpeggiator or sequencer plugin), captured while the
//!   pattern's notes (after the channel's own arpeggiator) are played into it offline.
//!
//! Current pattern replaces the channel's notes in the current pattern; New pattern puts them into the next empty
//! pattern, which becomes the current one. One undo step either way.
// spec: ui/channel-rack.md §18 "Burn MIDI to", audio/channel-misc.md

use std::sync::Arc;

use os_model::{Channel, ChannelKind, Note};

use crate::app::{App, State};
use crate::control::command::{Command, LoopIn, NoteIn};
use crate::misc::M;

pub use os_engine::channel_notes::{generate, generates, law_ticks};

/// The undo step.
pub const STEP: &str = "Burn MIDI";

/// The longest block handed to a plugin in the pass.
const PASS_BLOCK: usize = 1024;

// ---------------------------------------------------------------------------------------------------------
// The plugin pass

/// The notes the hosted plugin `plugin` puts out while `notes` (ticks at `ppq`, played at `tempo`) are played into it
/// from tick 0, on channel `channel`: note ons before tick `end`, each with its length up to its note off (or the
/// pass's end, one beat after `end`). The pass runs on a thread of its own named an audio thread, with the instance
/// locked (its channel is silent meanwhile), and resets the plugin before and after.
pub fn plugin_pass(plugin: &os_host::SharedPlugin, notes: &[Note], ppq: u16, tempo: f64, end: u32, channel: u16, sig: (u16, u16), rate: u32) -> Vec<Note> {
    let plugin = Arc::clone(plugin);
    std::thread::scope(|sc| sc.spawn(|| {
        let _audio = os_engine::parallel::AudioScope::enter();
        let Ok(mut p) = plugin.lock() else { return Vec::new() };
        capture(&mut *p, notes, ppq, tempo, end, channel, sig, rate)
    }).join().unwrap_or_default())
}

/// `plugin_pass` on an instance at hand.
pub fn capture(p: &mut dyn os_host::Plugin, notes: &[Note], ppq: u16, tempo: f64, end: u32, channel: u16, sig: (u16, u16), rate: u32) -> Vec<Note> {
    let ppq_ = u32::from(ppq.max(1));
    let step = (ppq_ / 4).max(1);
    let stop = end + ppq_;
    let per_tick = f64::from(rate) * 60.0 / (tempo.max(1.0) * f64::from(ppq_));
    // The input as the engine sends it: ons and offs by tick.
    let mut events: Vec<(u32, bool, &Note)> = Vec::with_capacity(notes.len() * 2);
    for (i, n) in notes.iter().enumerate().filter(|(_, n)| !n.muted() && !n.slide()) {
        events.push((n.position, true, n, i as u32));
        events.push((n.position + if n.length > 0 { n.length } else { step }, false, n, i as u32));
    }
    // Offs before ons on one tick.
    events.sort_by_key(|&(t, on, _, _)| (t, on));
    os_engine::Instrument::reset(p);
    p.capture_notes(true);
    let (mut l, mut r) = (vec![0.0f32; PASS_BLOCK], vec![0.0f32; PASS_BLOCK]);
    let mut open: Vec<(u32, os_host::NoteOut, u8)> = Vec::new();
    let mut out = Vec::new();
    let mut ev = 0;
    let mut frame = 0u64;
    let beats_per_bar = f64::from(sig.0.max(1)) * 4.0 / f64::from(sig.1.max(1));
    for tick in 0..stop {
        while ev < events.len() && events[ev].0 == tick {
            let (_, on, n, id) = events[ev];
            let key = n.key.min(127) as u8;
            if on {
                let levels = os_engine::NoteLevels::of_bytes(n.pan, n.mod_x, n.mod_y);
                p.scheduled_note_start(0, key, f32::from(n.velocity) / 128.0, 0.0, levels, id);
            } else {
                p.scheduled_note_off(0, key, Some(n.release), id);
            }
            ev += 1;
        }
        let to = ((f64::from(tick) + 1.0) * per_tick).round() as u64;
        let mut done = 0u64;
        while frame + done < to {
            let k = ((to - frame - done) as usize).min(PASS_BLOCK);
            let beats = f64::from(tick) / f64::from(ppq_) + done as f64 / (per_tick * f64::from(ppq_));
            let bar = (beats / beats_per_bar).floor();
            os_engine::Instrument::transport(p, &os_engine::TransportInfo {
                playing: true,
                tempo,
                frame: frame + done,
                beats,
                bar_start: bar * beats_per_bar,
                bar: bar as i32,
                numerator: sig.0,
                denominator: sig.1,
                looping: None,
            });
            os_engine::Instrument::process(p, rate, &mut l[..k], &mut r[..k]);
            for o in p.take_notes_out() {
                let at = tick + ((done as f64 + f64::from(o.offset)) / per_tick) as u32;
                if o.on && o.velocity > 0.0 {
                    if at < end {
                        let vel = (o.velocity * 128.0).round().clamp(1.0, 128.0) as u8;
                        open.push((at, o, vel));
                    }
                } else if let Some(i) = open.iter().position(|x| o.releases(&x.1)) {
                    let (start, note, vel) = open.remove(i);
                    out.push(Note { position: start, length: (at - start).max(1), key: u16::from(note.key), velocity: vel, ..Note::step(channel, start) });
                }
            }
            done += k as u64;
        }
        frame += done;
    }
    for (start, note, vel) in open {
        out.push(Note { position: start, length: (stop - start).max(1), key: u16::from(note.key), velocity: vel, ..Note::step(channel, start) });
    }
    p.capture_notes(false);
    os_engine::Instrument::reset(p);
    out.sort_by_key(|n| (n.position, n.key));
    out
}

// ---------------------------------------------------------------------------------------------------------
// The command

/// Burn MIDI to ▸ on rack row `row`: enabled on a channel that plays notes (not an automation clip's).
pub fn can_burn(s: &State, row: usize) -> bool {
    s.session.project.channels.get(row).is_some_and(|c| c.kind != ChannelKind::Automation)
}

impl App {
    /// Burn MIDI to ▸ Current pattern (`new` false) or New pattern on rack row `row`. Returns the hint bar's message.
    pub fn burn_midi(&mut self, row: usize, new: bool) -> Option<String> {
        if !can_burn(&self.state, row) {
            return None;
        }
        let s = &self.state;
        let ch = &s.session.project.channels[row];
        let name = crate::edit::rack::channel_name(&s.session, row);
        let (ppq, cur) = (s.session.project.ppq.max(4), s.pattern().max(1));
        let to = if new { crate::edit::patterns::next_empty(&s.session, cur) } else { cur };
        if new && crate::edit::patterns::is_used(&s.session, to) {
            return Some("There is no empty pattern after the current one".into());
        }
        let playing = crate::edit::rack::play_project_in(&s.session);
        let end = playing.pattern_length(cur);
        let src: Vec<Note> = playing.pattern(cur).map(|p| p.notes.iter().filter(|n| n.channel == ch.index).copied().collect()).unwrap_or_default();
        if !src.iter().any(|n| !n.muted() && !n.slide()) {
            return Some(format!("{name} has no notes in this pattern to burn"));
        }
        let own = os_engine::channel_notes::generate_before(ch, &src, ppq, end);
        let rack_generated = own.is_some();
        // A hosted instrument plays what the channel's own arpeggiator made, and what it puts out is what is burnt. One
        // that declares no note output (Lemon Sampler on every sampler channel, most instruments) is not played: the
        // pass would only keep the channel silent for nothing.
        let hosted = self.state.session.plugins.hosted.get(&row).map(|h| Arc::clone(&h.plugin)).filter(|h| h.lock().is_ok_and(|p| p.puts_out_notes()));
        let from_plugin = hosted.map(|h| {
            let input = own.as_deref().unwrap_or(&src);
            let end = end.max(input.iter().map(|n| n.position.saturating_add(n.length.max(1))).max().unwrap_or(0));
            plugin_pass(&h, input, ppq, s.tempo(), end, ch.index, s.session.project.signature().unwrap_or((4, 4)), s.session.plugins.rate())
        });
        let notes = match (from_plugin, own) {
            (Some(p), _) if !p.is_empty() => p,
            (_, Some(o)) => o,
            (Some(_), None) => return Some(format!("{name} generates no notes: its arpeggiator and echo delay are off, and its plugin put out none")),
            (None, None) => return Some(format!("{name} generates no notes: its arpeggiator and echo delay are off")),
        };
        let index = ch.index;
        let count = notes.iter().filter(|n| !n.muted() && !n.slide()).count();
        let s = &mut self.state;
        crate::mixer::track_ids(s);
        let channel = s.session.project.channels[row].id.0;
        let first = if s.session.project.pattern(to).is_none() { vec![Command::AddPattern { name: None, color: None, number: Some(to) }] } else { Vec::new() };
        let r = crate::control_ui::command_then(s, STEP, first, |s, _| {
            let p = &s.session.project;
            let Some(pat) = p.pattern(to) else { return Vec::new() };
            let burnt = notes.iter().filter(|n| !new || (!n.muted() && !n.slide()));
            let mut commands = Vec::new();
            // Keep the original window when writing the notes would change the automatic length.
            let last = pat.notes.iter().filter(|n| n.channel != index).chain(burnt.clone())
                .map(|n| n.position.saturating_add(n.length.max(1))).max().unwrap_or(0);
            let length = pat.length.filter(|&ticks| ticks > 0).unwrap_or_else(|| p.pattern_bar_end(to, last));
            if rack_generated && length != end {
                commands.push(Command::SetPattern { pattern: pat.id.0, name: None, color: None, length: Some(end) });
            }
            if let Some(mode) = pat.loop_mode {
                commands.push(Command::SetLoops { pattern: pat.id.0, mode: None, loops: vec![LoopIn { channel, value: (mode != 3).then_some(0) }] });
            }
            commands.push(Command::SetNotes { pattern: pat.id.0, channel: Some(channel), notes: burnt.map(|n| NoteIn::of(n, channel)).collect() });
            let mut values = vec![(M::ArpDir.key(), 0.0), (M::EchoFeed.key(), 0.0)];
            if rack_generated {
                values.push((M::TimeGate.key(), 1.0));
            }
            // Time shift stays with the channel so the scheduler applies it after swing as before.
            commands.push(Command::SetMisc { channel, values: values.into_iter().collect() });
            commands
        });
        let msg = match r {
            Err(e) => e,
            Ok(_) => {
                s.set_pattern(to);
                if new { format!("{count} notes of {name} burnt to {}", crate::edit::patterns::name_of(&s.session, to)) } else { format!("{count} notes of {name} burnt") }
            }
        };
        self.invalidate();
        Some(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use os_model::Arpeggio;

    /// A note of channel 0 at `pos`, `len` ticks long, on `key`.
    pub fn note(pos: u32, len: u32, key: u16) -> Note {
        Note { length: len, key, ..Note::step(0, pos) }
    }

    fn keys(v: &[Note]) -> Vec<(u32, u32, u16)> {
        v.iter().map(|n| (n.position, n.length, n.key)).collect()
    }

    fn arp_channel(f: impl FnOnce(&mut Arpeggio)) -> Channel {
        let mut ch = crate::projects::sampler_channel(0, "Ch", 0);
        f(&mut ch.misc.arp);
        ch
    }

    /// The time law's table at 96 PPQ (spec: audio/channel-misc.md "The time law").
    #[test]
    fn the_time_law() {
        let want = [(100, 0), (200, 1), (300, 1), (400, 2), (450, 3), (512, 4), (600, 5), (700, 8), (800, 11), (900, 16), (1024, 24), (1100, 31), (1200, 43), (1446, 96)];
        for (v, t) in want {
            assert_eq!(law_ticks(v, 96), t, "{v}");
        }
        assert_eq!(law_ticks(700, 192), 16);
    }

    /// Off: nothing generated.
    #[test]
    fn nothing_without_the_arpeggiator_or_echoes() {
        assert_eq!(generate(&crate::projects::sampler_channel(0, "Ch", 0), &[note(0, 96, 60)], 96), None);
    }

    /// A major chord upwards, one step a note: a note four steps long plays C E G C (spec: "The note list", "Timing").
    #[test]
    fn a_chord_arpeggio() {
        let ch = arp_channel(|a| (a.direction, a.chord) = (1, 1));
        let got = generate(&ch, &[note(0, 96, 60)], 96).unwrap();
        assert_eq!(keys(&got), [(0, 24, 60), (24, 24, 64), (48, 24, 67), (72, 24, 60)]);
        // Down, two octaves, half-step gate.
        let ch = arp_channel(|a| (a.direction, a.chord, a.range, a.gate) = (2, 1, 2, 0.5));
        let got = generate(&ch, &[note(0, 72, 60)], 96).unwrap();
        assert_eq!(keys(&got), [(0, 12, 79), (24, 12, 76), (48, 12, 72)]);
        // Bounce: no repeated ends.
        let ch = arp_channel(|a| (a.direction, a.chord) = (3, 1));
        let got = generate(&ch, &[note(0, 120, 60)], 96).unwrap();
        assert_eq!(got.iter().map(|n| n.key).collect::<Vec<_>>(), [60, 64, 67, 64, 60]);
    }

    /// Chord -1 plays the held notes in order of pitch, with their own levels, one held key as one note (spec: "Notes
    /// that start and end").
    #[test]
    fn an_arpeggio_over_the_held_notes() {
        let ch = arp_channel(|a| a.direction = 1);
        let mut e = note(0, 96, 64);
        e.velocity = 50;
        let got = generate(&ch, &[note(0, 96, 67), e, note(0, 96, 60)], 96).unwrap();
        assert_eq!(keys(&got), [(0, 24, 60), (24, 24, 64), (48, 24, 67), (72, 24, 60)]);
        assert_eq!(got[1].velocity, 50, "the held note's levels");
        // A note joining a held one: the arpeggio goes on from the pitch it played.
        let got = generate(&ch, &[note(0, 96, 60), note(24, 72, 72)], 96).unwrap();
        assert_eq!(got.iter().map(|n| n.key).collect::<Vec<_>>(), [60, 72, 60, 72]);
        // One held key is one held note.
        let got = generate(&ch, &[note(0, 96, 60)], 96).unwrap();
        assert_eq!(keys(&got), [(0, 96, 60)]);
    }

    /// The echo delay: each echo later by the time, quieter by the feed, its pitch stepped (spec: "Echo delay").
    #[test]
    fn echoes() {
        let mut ch = crate::projects::sampler_channel(0, "Ch", 0);
        let e = &mut ch.misc.echo;
        (e.feed, e.echoes, e.time, e.pitch) = (0.25, 2, 48.0 / 384.0, 100.0 / 1200.0);
        let got = generate(&ch, &[note(0, 12, 60)], 96).unwrap();
        assert_eq!(keys(&got), [(0, 12, 60), (24, 12, 61), (48, 12, 62)]);
        // Volume times 0.5, then 0.25 (feed 6400): the velocity whose curve gives that.
        let v = |n: &Note| os_dsp::level::curve(f32::from(n.velocity) * 0.01);
        assert!((v(&got[1]) - 0.5).abs() < 0.02 && (v(&got[2]) - 0.25).abs() < 0.02, "{got:?}");
        // A mono channel has no echoes.
        ch.misc.mono = true;
        assert_eq!(generate(&ch, &[note(0, 12, 60)], 96), None);
    }

    /// Muted and slide notes stay; a note outside the key range goes.
    #[test]
    fn kept_and_dropped_notes() {
        let mut ch = arp_channel(|a| (a.direction, a.chord) = (1, 0));
        ch.misc.key_range = [48, 72];
        let mut muted = note(0, 24, 62);
        muted.set_muted(true);
        let got = generate(&ch, &[note(0, 24, 60), muted, note(0, 24, 90)], 96).unwrap();
        assert_eq!(got.len(), 2);
        assert!(got.iter().any(|n| n.muted() && n.key == 62) && got.iter().any(|n| !n.muted() && n.key == 60));
    }

    // -----------------------------------------------------------------------------------------------------
    // The command

    /// An app whose rack holds no hosted plugins (the plugin pass is tested on its own below), its current pattern
    /// holding `notes` of rack row 0's channel and a step of row 1's.
    fn app_with(notes: &[Note]) -> App {
        let mut app = App::new(None);
        app.state.session.plugins = crate::plugins::Plugins::default();
        let (a, b) = (app.state.session.project.channels[0].index, app.state.session.project.channels[1].index);
        let cur = app.state.pattern().max(1);
        app.state.set_pattern(cur);
        let p = crate::edit::patterns::pat_mut(&mut app.state.session, cur);
        p.notes = notes.iter().map(|n| Note { channel: a, ..*n }).collect();
        p.notes.push(Note::step(b, 0));
        app
    }

    /// The notes of channel row `row` in pattern `pat`.
    fn notes_of(app: &App, pat: u16, row: usize) -> Vec<Note> {
        let ch = app.state.session.project.channels[row].index;
        app.state.session.project.pattern(pat).map(|p| p.notes.iter().filter(|n| n.channel == ch).copied().collect()).unwrap_or_default()
    }

    /// Current pattern: the arpeggio's notes replace the channel's notes in the pattern, another channel's stay, the
    /// arpeggiator is switched off, and it is one undo step.
    #[test]
    fn burning_an_arpeggio_into_the_current_pattern() {
        let mut app = app_with(&[note(0, 96, 60)]);
        assert_eq!(app.state.session.project.ppq, 96);
        (app.state.session.project.get_mut().channels[0].misc.arp.direction, app.state.session.project.get_mut().channels[0].misc.arp.chord) = (1, 1);
        let cur = app.state.pattern();
        let msg = crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, false));
        assert_eq!(keys(&notes_of(&app, cur, 0)), [(0, 24, 60), (24, 24, 64), (48, 24, 67), (72, 24, 60)]);
        assert!(msg.is_some_and(|m| m.starts_with("4 notes of ")), "the hint bar's message");
        assert_eq!(notes_of(&app, cur, 1).len(), 1, "another channel's notes stay");
        assert_eq!(app.state.session.project.channels[0].misc.arp.direction, 0, "the arpeggiator is off: not generated twice");
        assert_eq!(app.state.pattern(), cur);
        crate::history_ui::undo(&mut app.state);
        assert_eq!(keys(&notes_of(&app, cur, 0)), [(0, 96, 60)], "one undo step");
        assert_eq!(app.state.session.project.channels[0].misc.arp.direction, 1);
    }

    #[test]
    fn burning_a_sequence_template_is_one_undoable_edit() {
        use os_model::arp_templates::Template;
        let mut app = app_with(&[note(0, 96, 60)]);
        let cur = app.state.pattern();
        let a = &mut app.state.session.project.get_mut().channels[0].misc.arp;
        a.template = Some(Template::RootPulse);
        a.direction = 1;
        crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, false));
        assert_eq!(keys(&notes_of(&app, cur, 0)), [(0, 24, 60), (24, 24, 72), (48, 24, 60), (72, 24, 67)]);
        assert_eq!(notes_of(&app, cur, 1).len(), 1);
        assert_eq!(app.state.session.project.channels[0].misc.arp.direction, 0);
        crate::history_ui::undo(&mut app.state);
        assert_eq!(keys(&notes_of(&app, cur, 0)), [(0, 96, 60)]);
        let a = &app.state.session.project.channels[0].misc.arp;
        assert_eq!((a.direction, a.template), (1, Some(Template::RootPulse)));
    }

    /// New pattern: the echoes go into the next empty pattern, which becomes the current one; the pattern burnt from
    /// keeps its notes. One undo step.
    #[test]
    fn burning_echoes_into_a_new_pattern() {
        let mut app = app_with(&[note(0, 12, 60)]);
        let e = &mut app.state.session.project.get_mut().channels[0].misc.echo;
        (e.feed, e.echoes, e.time, e.pitch) = (0.25, 2, 48.0 / 384.0, 100.0 / 1200.0);
        let cur = app.state.pattern();
        let to = crate::edit::patterns::next_empty(&app.state.session, cur);
        assert_ne!(to, cur);
        crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, true));
        assert_eq!(app.state.pattern(), to, "the new pattern is the current one");
        assert_eq!(keys(&notes_of(&app, to, 0)), [(0, 12, 60), (24, 12, 61), (48, 12, 62)]);
        assert!(notes_of(&app, to, 1).is_empty(), "only the burnt channel's notes");
        assert_eq!(keys(&notes_of(&app, cur, 0)), [(0, 12, 60)], "the pattern burnt from keeps its notes");
        assert_eq!(app.state.session.project.channels[0].misc.echo.feed, 0.0, "the echo delay is off");
        crate::history_ui::undo(&mut app.state);
        assert!(notes_of(&app, to, 0).is_empty(), "one undo step");
        assert_eq!(app.state.session.project.channels[0].misc.echo.feed, 0.25);
    }

    #[test]
    fn rack_burns_keep_the_scheduled_notes_and_undo_in_one_step() {
        use os_engine::{PlayMode, scheduled_notes};

        for new in [false, true] {
            let mut app = app_with(&[note(0, 96, 60)]);
            let cur = app.state.pattern();
            let index = app.state.session.project.channels[0].index;
            let pat = crate::edit::patterns::pat_mut(&mut app.state.session, cur);
            (pat.length, pat.loop_mode, pat.loops) = (Some(144), Some(2), vec![(index, 4)]);
            let misc = &mut app.state.session.project.get_mut().channels[0].misc;
            (misc.arp.direction, misc.arp.chord) = (1, 1);
            (misc.echo.feed, misc.echo.echoes, misc.echo.time) = (0.25, 2, 0.125);
            (misc.gate, misc.shift) = (0.8, 1.0);
            let original_misc = *misc;
            crate::control_ui::settle_ids(&mut app.state);
            let original = app.state.session.project.pattern(cur).unwrap().clone();
            let other = notes_of(&app, cur, 1)[0];
            assert_ne!(other.id.0, 0);
            let scheduled = |app: &App, pattern, row: Option<usize>| {
                let project = crate::rack::play_project(&app.state);
                let mut notes = scheduled_notes(&project, PlayMode::Pattern(pattern));
                notes.retain(|n| row.is_none_or(|row| n.2 == row));
                notes.sort_unstable();
                notes
            };
            let full = scheduled(&app, cur, None);
            let selected = scheduled(&app, cur, Some(0));
            assert!(selected.iter().any(|n| n.0 == 120));
            assert!(selected.iter().all(|n| (24..144).contains(&n.0)));
            assert!(selected.iter().any(|n| n.3 != 60));

            app.state.rack.sel = [0].into_iter().collect();
            crate::rack::run(&mut app, crate::rack::RCmd::Burn(false));
            assert_eq!(scheduled(&app, cur, None), full);
            assert!(crate::history_ui::undo(&mut app.state).is_some());
            assert_eq!(app.state.session.project.pattern(cur), Some(&original));

            crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, new));
            let target = app.state.pattern();
            assert_eq!(target != cur, new);
            assert_eq!(scheduled(&app, target, Some(0)), selected);
            assert_eq!(scheduled(&app, cur, Some(1)), full.into_iter().filter(|n| n.2 == 1).collect::<Vec<_>>());
            let kept = notes_of(&app, cur, 1)[0];
            assert_eq!(kept, other);
            assert_eq!(kept.id.0, other.id.0);
            let misc = &app.state.session.project.channels[0].misc;
            assert_eq!((misc.arp.direction, misc.echo.feed, misc.gate, misc.shift), (0, 0.0, 1.0, 1.0));
            if new {
                assert!(notes_of(&app, target, 1).is_empty());
                assert_eq!(app.state.session.project.pattern(cur), Some(&original));
            }
            assert!(crate::history_ui::undo(&mut app.state).is_some());
            assert_eq!(app.state.session.project.pattern(cur), Some(&original));
            assert_eq!(app.state.session.project.channels[0].misc, original_misc);
            assert_eq!(scheduled(&app, cur, Some(0)), selected);
            if new {
                assert!(app.state.session.project.pattern(target).is_none());
            }
        }
    }

    /// A channel with no notes in the pattern, or one that generates none, says so in the hint bar and changes
    /// nothing; an automation clip's channel has no burn.
    #[test]
    fn nothing_to_burn() {
        let mut app = app_with(&[note(0, 96, 60)]);
        let cur = app.state.pattern();
        let before = app.state.session.project.pattern(cur).unwrap().notes.clone();
        let steps = app.state.session.history.len();
        let msg = crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, false)).unwrap();
        assert!(msg.ends_with("its arpeggiator and echo delay are off"), "{msg}");
        let msg = crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(2, true)).unwrap();
        assert!(msg.ends_with("has no notes in this pattern to burn"), "{msg}");
        assert_eq!(app.state.session.project.pattern(cur).unwrap().notes, before);
        assert_eq!((app.state.pattern(), app.state.session.history.len()), (cur, steps), "no undo step");
        assert!(can_burn(&app.state, 0) && !can_burn(&app.state, app.state.session.project.channels.len()));
        app.state.session.project.get_mut().channels[0].kind = ChannelKind::Automation;
        assert!(!can_burn(&app.state, 0));
        assert_eq!(crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, false)), None);
    }

    /// A hosted instrument that puts out every note it is played a fifth up, with its velocity, and its note off.
    struct Fifths {
        desc: os_host::Descriptor,
        capture: bool,
        out: Vec<os_host::NoteOut>,
        resets: u32,
        process_rate: u32,
        /// Whether it declares a note output.
        outputs: bool,
    }

    impl Fifths {
        fn put(&mut self, key: u8, velocity: f32, on: bool) {
            if self.capture {
                self.out.push(os_host::NoteOut { key: key + 7, velocity, on, ..os_host::NoteOut::default() });
            }
        }
    }

    impl os_engine::Instrument for Fifths {
        fn note_on(&mut self, _: u32, key: u8, velocity: f32) {
            self.put(key, velocity, true);
        }
        fn note_off(&mut self, _: u32, key: u8) {
            self.put(key, 0.0, false);
        }
        fn process(&mut self, rate: u32, _: &mut [f32], _: &mut [f32]) {
            self.process_rate = rate;
        }
        fn reset(&mut self) {
            self.resets += 1;
        }
    }

    impl os_engine::HostedEffect for Fifths {
        fn process_fx(&mut self, _: u32, _: &mut [f32], _: &mut [f32]) {}
    }

    impl os_host::Plugin for Fifths {
        fn desc(&self) -> &os_host::Descriptor {
            &self.desc
        }
        fn activate(&mut self, _: u32) -> bool {
            true
        }
        fn idle(&mut self) {}
        fn has_editor(&self) -> bool {
            false
        }
        fn editor_open(&self) -> bool {
            false
        }
        fn open_editor(&mut self, _: *mut std::ffi::c_void, _: f32) -> Result<(u32, u32), String> {
            Err(String::new())
        }
        fn editor_size(&self) -> Option<(u32, u32)> {
            None
        }
        fn close_editor(&mut self) {}
        fn save_state(&self) -> Option<Vec<u8>> {
            None
        }
        fn load_state(&mut self, _: &[u8]) -> bool {
            false
        }
        fn capture_notes(&mut self, on: bool) {
            self.capture = on;
            self.out.clear();
        }
        fn take_notes_out(&mut self) -> Vec<os_host::NoteOut> {
            std::mem::take(&mut self.out)
        }
        fn puts_out_notes(&self) -> bool {
            self.outputs
        }
    }

    /// A hosted instrument's notes are what is burnt: it is played the pattern's notes after the channel's own
    /// arpeggiator, and its note ons and offs come back as notes at their ticks. The pass resets it before and after,
    /// and leaves it not capturing.
    #[test]
    fn burning_the_notes_a_plugin_puts_out() {
        let mut app = app_with(&[note(0, 48, 60), note(48, 0, 62)]);
        app.state.session.plugins.set_rate(44_100);
        let desc = crate::plugins::builtin()[0].desc.clone();
        let fifths = Arc::new(std::sync::Mutex::new(Fifths { desc, capture: false, out: Vec::new(), resets: 0, process_rate: 0, outputs: true }));
        let mut h = crate::plugins::Hosted::new(fifths.clone());
        h.owner = app.state.session.project.channels[0].id;
        app.state.session.plugins.hosted.insert(0, h);
        let cur = app.state.pattern();
        crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, false));
        // A step plays a step long (24 ticks at 96 PPQ).
        assert_eq!(keys(&notes_of(&app, cur, 0)), [(0, 48, 67), (48, 24, 69)]);
        assert_eq!(notes_of(&app, cur, 0)[0].velocity, 100, "the velocity it put out");
        {
            let f = fifths.lock().unwrap();
            assert_eq!((f.capture, f.resets), (false, 2), "reset before and after, not capturing");
            assert_eq!(f.process_rate, 44_100, "capture runs at the active host rate");
        }
        crate::history_ui::undo(&mut app.state);
        // With the channel's arpeggiator on, the plugin is played the arpeggio.
        (app.state.session.project.get_mut().channels[0].misc.arp.direction, app.state.session.project.get_mut().channels[0].misc.arp.chord) = (1, 1);
        let ch = app.state.session.project.channels[0].index;
        crate::edit::patterns::pat_mut(&mut app.state.session, cur).notes.retain(|n| n.position == 0 || n.channel != ch);
        crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, false));
        assert_eq!(keys(&notes_of(&app, cur, 0)), [(0, 24, 67), (24, 24, 71)]);
        assert_eq!(app.state.session.project.channels[0].misc.arp.direction, 0);
    }

    #[test]
    #[ignore = "requires the installed NIH MIDI Inverter in both tested formats"]
    fn scanned_midi_inverter_runs_from_the_rack_and_burns_its_silent_output() {
        use os_host::Format;
        use os_session::plugin_db::{Cache, FileScan, Status};
        let files = std::path::PathBuf::from(std::env::var_os("OS_MIDI_INVERTER_FIXTURES").expect("set OS_MIDI_INVERTER_FIXTURES to the MIDI Inverter bundle folder"));
        let formats = [Format::Clap, #[cfg(feature = "vst3")] Format::Vst3];
        for format in formats {
            let path = files.join(format!("MIDI Inverter.{}", format.as_str()));
            let scanned = os_session::plugin_scan::scan_here(&path, format);
            assert_eq!(scanned.status, Status::Ok, "{}", scanned.error);
            let record = &scanned.plugins[0];
            assert_eq!(record.kind, "instrument", "{format:?}");
            assert!(record.usable());
            let uid = format!("{}:{}", format.as_str(), record.id);
            let cache = Cache { version: 1, files: vec![FileScan {
                path: path.to_string_lossy().into_owned(), format: format.as_str().into(), size: 0, modified: 0,
                status: scanned.status, error: scanned.error, plugins: scanned.plugins,
            }] };
            for rate in [44_100, 48_000] {
                let mut app = app_with(&[]);
                app.state.session.plugins.merge(&cache);
                app.state.session.plugins.set_rate(rate);
                let index = app.state.session.plugins.index_of_uid(&uid).expect("in the generator list");
                crate::plugin_menu::add_generator(&mut app, index, None);
                let row = app.state.selected_channel;
                assert_eq!(app.state.session.pending_plugin, Some((row, index)));
                os_session::control::host::pending_plugin(&mut app.state.session);
                let synth = app.state.session.plugins.hosted[&row].plugin.clone();
                assert!(synth.lock().unwrap().note_only(), "{format:?} declares note output and no audio ports");

                let cur = app.state.pattern();
                let ch = app.state.session.project.channels[row].index;
                crate::edit::patterns::pat_mut(&mut app.state.session, cur).notes = [
                    Note { channel: ch, ..note(0, 48, 60) },
                    Note { channel: ch, ..note(48, 0, 62) },
                ].to_vec();
                let mut engine = os_engine::Engine::new(&app.state.session.project, &mut os_engine::SampleLibrary::new(None), rate, os_engine::PlayMode::Pattern(cur));
                engine.set_instrument(row, synth as os_engine::SharedInstrument);
                let mut audio = Vec::new();
                engine.render_ticks(100, &mut audio);
                assert!(!audio.is_empty() && audio.iter().all(|sample| *sample == 0.0), "{format:?} is MIDI-only");
                drop(engine);

                let hint = app.burn_midi(row, false).unwrap();
                let burnt = notes_of(&app, cur, row);
                assert!(hint.starts_with("2 notes"), "{format:?} {rate}: {hint}, notes {burnt:?}");
                assert_eq!(keys(&burnt), [(0, 48, 67), (48, 24, 65)], "{format:?} at {rate}");
                assert!(burnt.iter().all(|note| note.velocity == 28), "{format:?}: {burnt:?}");
                crate::history_ui::undo(&mut app.state);
                assert_eq!(keys(&notes_of(&app, cur, row)), [(0, 48, 60), (48, 0, 62)]);

                crate::edit::patterns::pat_mut(&mut app.state.session, cur).notes = vec![
                    Note { channel: ch, velocity: 32, ..note(0, 48, 60) },
                    Note { channel: ch, velocity: 96, ..note(12, 12, 60) },
                ];
                assert!(app.burn_midi(row, false).unwrap().starts_with("2 notes"));
                let overlap = notes_of(&app, cur, row);
                assert_eq!(keys(&overlap), [(0, 48, 67), (12, 12, 67)], "{format:?} retained both same-key gates");
                assert_eq!(overlap.iter().map(|note| note.velocity).collect::<Vec<_>>(), [96, 32]);
                crate::history_ui::undo(&mut app.state);
                assert_eq!(keys(&notes_of(&app, cur, row)), [(0, 48, 60), (12, 12, 60)]);
            }
        }
    }

    /// A hosted instrument that declares no note output (Lemon Sampler, most instruments) is not played: the channel's
    /// own arpeggio is what is burnt, and the instrument is never reset.
    #[test]
    fn an_instrument_without_note_outputs_is_not_played() {
        let mut app = app_with(&[note(0, 48, 60), note(0, 48, 64)]);
        let desc = crate::plugins::builtin()[0].desc.clone();
        let silent = Arc::new(std::sync::Mutex::new(Fifths { desc, capture: false, out: Vec::new(), resets: 0, process_rate: 0, outputs: false }));
        let mut h = crate::plugins::Hosted::new(silent.clone());
        h.owner = app.state.session.project.channels[0].id;
        app.state.session.plugins.hosted.insert(0, h);
        (app.state.session.project.get_mut().channels[0].misc.arp.direction, app.state.session.project.get_mut().channels[0].misc.arp.chord) = (1, 1);
        let cur = app.state.pattern();
        let own = generate(&app.state.session.project.channels[0], &notes_of(&app, cur, 0), app.state.session.project.ppq).expect("an arpeggio");
        crate::rack::run(&mut app, crate::rack::RCmd::BurnMidi(0, false));
        assert_eq!(keys(&notes_of(&app, cur, 0)), keys(&own), "the channel's own arpeggio, nothing a fifth up");
        assert_eq!(silent.lock().unwrap().resets, 0, "never played");
    }
}
