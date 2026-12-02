// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The shared pattern-note transformations for channel playback and Burn MIDI.

use std::collections::BTreeMap;

use os_model::{Channel, ChannelMisc, Note};
use os_model::arp_templates::Template;

/// The time law: a stored gate, time shift or arpeggio time `v` (1024 = one step) in ticks (spec:
/// audio/channel-misc.md "The time law").
pub fn law_ticks(v: i32, ppq: u16) -> u32 {
    let x = (f64::from(v) * (1.0 / 1024.0)) as f32;
    let e = ((f64::from(x) * 27f64.ln()).exp() - 1.0) as f32;
    let r = (f64::from(e * 48.0f32) * (1.0 / 26.0)).round_ties_even() as i64;
    (r * i64::from(ppq / 4) / 48).max(0) as u32
}

/// A stored time (450..=1447) of a knob kept as 0..=1 (the gate time, the arpeggio time).
fn time_stored(knob: f32) -> i32 {
    450 + (knob.clamp(0.0, 1.0) * 997.0).round() as i32
}

/// The value a stored time of 1447 or more means: the gate off, the arpeggio held.
const TIME_OFF: i32 = 1447;

pub(crate) fn gate_ticks(misc: &ChannelMisc, ppq: u16) -> Option<u32> {
    let gate = time_stored(misc.gate);
    (gate < TIME_OFF).then(|| law_ticks(gate, ppq).max(1))
}

/// A shift extends the note's start and end by the same number of ticks.
pub(crate) fn shift_ticks(misc: &ChannelMisc, ppq: u16) -> u32 {
    if misc.shift <= 0.0 {
        return 0;
    }
    law_ticks((misc.shift.clamp(0.0, 1.0) * 1024.0).round() as i32, ppq)
}

/// The volume and key tracking amounts add to a note's own pan and mod levels. Each side of a tracking
/// control's midpoint covers the distance between that midpoint and the corresponding end of the input range.
pub(crate) fn tracked_levels(tracking: &[os_model::Tracking; 2], key: u16, velocity: u8, mut levels: crate::NoteLevels) -> crate::NoteLevels {
    if tracking.iter().all(|t| t.pan == 0.0 && t.mod_x == 0.0 && t.mod_y == 0.0) {
        return levels;
    }
    let inputs = [(velocity.min(128), 128), (key.min(131) as u8, 131)];
    for (track, (value, max)) in tracking.iter().zip(inputs) {
        let mid = track.mid.min(max);
        let extent = if value < mid { mid } else { max - mid }.max(1);
        let amount = (f32::from(value) - f32::from(mid)) / f32::from(extent);
        levels.pan += track.pan * amount;
        levels.mod_x += track.mod_x * amount;
        levels.mod_y += track.mod_y * amount;
    }
    levels.pan = levels.pan.clamp(-1.0, 1.0);
    levels.mod_x = levels.mod_x.clamp(-1.0, 1.0);
    levels.mod_y = levels.mod_y.clamp(-1.0, 1.0);
    levels
}

/// The inverse of the level curve: the velocity (100 = 1) whose volume is `gain`.
fn uncurve(gain: f32) -> f32 {
    ((f64::from(gain.max(0.0)) * 10.0 + 1.0).ln() / 11f64.ln()) as f32
}

/// A note in play (spec: audio/channel-misc.md "What it is"), as far as a burn needs it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Play {
    start: u32,
    /// The (gated) end; for a plain step one step after its start.
    end: u32,
    /// A plain step whose end is its own (written back with no length).
    step: bool,
    /// Cents from key 0, the echoes' pitch steps included; the fine pitch apart.
    pitch: f32,
    /// The note's own levels: volume (after the level curve), pan, mod X and mod Y.
    vol: f32,
    pan: f32,
    mx: f32,
    my: f32,
    /// Where an arpeggio led by it starts in its list (-1: before entry 0).
    place: i32,
    /// A following arpeggio note can request the instrument's portamento.
    portamento: Option<bool>,
    /// The note it came from (its fine pitch, colour, flags and release).
    src: Note,
}

impl Play {
    fn of(n: &Note, step_ticks: u32) -> Play {
        let len = if n.length > 0 { n.length } else { step_ticks };
        let l = crate::NoteLevels::of_bytes(n.pan, n.mod_x, n.mod_y);
        Play {
            start: n.position,
            end: n.position.saturating_add(len),
            step: n.length == 0,
            pitch: f32::from(n.key) * 100.0,
            vol: os_dsp::level::curve(f32::from(n.velocity) * 0.01),
            pan: l.pan,
            mx: l.mod_x,
            my: l.mod_y,
            place: -1,
            portamento: None,
            src: *n,
        }
    }

    fn playable(&self) -> bool {
        (0.0..=131.0).contains(&(self.pitch / 100.0).round())
    }

    /// The note written for it; the velocity, pan and mods of a note whose levels did not change stay its bytes.
    pub fn note(&self) -> Note {
        let n = &self.src;
        let key = (self.pitch / 100.0).round();
        let rest = self.pitch - key * 100.0;
        let fine = (f32::from(n.fine_pitch) + (rest / 10.0).round()).clamp(0.0, 240.0) as u8;
        let same = |a: f32, b: f32| (a - b).abs() < 1e-6;
        let l = crate::NoteLevels::of_bytes(n.pan, n.mod_x, n.mod_y);
        let velocity = if same(self.vol, os_dsp::level::curve(f32::from(n.velocity) * 0.01)) {
            n.velocity
        } else {
            (uncurve(self.vol) * 100.0).round().clamp(0.0, 128.0) as u8
        };
        let byte = |v: f32, old: f32, b: u8, mid: f32, max: f32| if same(v, old) { b } else { (mid + v * mid).round().clamp(0.0, max) as u8 };
        let mut note = Note {
            position: self.start,
            length: if self.step { 0 } else { self.end.saturating_sub(self.start).max(1) },
            key: key.clamp(0.0, 131.0) as u16,
            fine_pitch: fine,
            velocity,
            pan: byte(self.pan, l.pan, n.pan, 64.0, 128.0),
            mod_x: byte(self.mx, l.mod_x, n.mod_x, 128.0, 255.0),
            mod_y: byte(self.my, l.mod_y, n.mod_y, 128.0, 255.0),
            repeat: 0,
            ..*n
        };
        if let Some(portamento) = self.portamento {
            note.set_porta(portamento);
        }
        note
    }
}

/// Whether channel `ch`'s echo delay or arpeggiator generates notes (what Burn MIDI to works out itself).
pub fn generates(ch: &Channel) -> bool {
    let m = &ch.misc;
    let echo = m.echo.feed > 0.0 && !m.mono && (m.echo.echoes > 0 || m.echo.fat);
    m.arp.direction != 0 || echo
}

/// The notes channel `ch` plays from `notes` (its notes in a pattern, at `ppq`) through its gate time, echo delay and
/// arpeggiator; `None` when neither the echo delay nor the arpeggiator is on. Muted notes and slide notes stay as
/// they are; notes outside the key range, which make no sound, are left out.
pub fn generate(ch: &Channel, notes: &[Note], ppq: u16) -> Option<Vec<Note>> {
    generate_before(ch, notes, ppq, u32::MAX)
}

/// Burn the channel's generated notes over the same pattern window as playback.
pub fn generate_before(ch: &Channel, notes: &[Note], ppq: u16, end: u32) -> Option<Vec<Note>> {
    generates(ch).then(|| transform(ch, notes, ppq, end))
}

/// Whether a channel needs its pattern notes rewritten before placement on the timeline.
pub(crate) fn transforms(ch: &Channel) -> bool {
    generates(ch) || time_stored(ch.misc.gate) < TIME_OFF
}

/// A configured keyboard region includes both of its endpoints.
pub(crate) fn key_in_range(misc: &ChannelMisc, key: u16) -> bool {
    (misc.key_range[0]..=misc.key_range[1]).contains(&i32::from(key))
}

/// The sounding notes, including gate-only changes on channels without a note generator.
pub(crate) fn transform(ch: &Channel, notes: &[Note], ppq: u16, before: u32) -> Vec<Note> {
    let m = &ch.misc;
    let gate = gate_ticks(m, ppq);
    let step_ticks = u32::from(ppq / 4).max(1);
    let mut kept: Vec<Note> = notes.iter().filter(|n| n.muted() || n.slide()).copied().collect();
    // The notes as the engine sends them: a note repeat's retriggers one by one (spec: audio/pattern-controls.md).
    let mut plays = Vec::new();
    for n in notes.iter().filter(|n| n.position < before && !n.muted() && !n.slide()) {
        if !key_in_range(m, n.key) {
            continue;
        }
        match n.repeat_ticks(ppq) {
            Some(iv) => {
                let span = if n.length > 0 { n.length } else { step_ticks };
                let mut off = 0;
                while off < span.min(before - n.position) {
                    let len = if n.length > 0 { n.length - off } else { 0 };
                    plays.push(Play::of(&Note { position: n.position.saturating_add(off), length: len, repeat: 0, ..*n }, step_ticks));
                    off = off.saturating_add(iv.max(1));
                }
            }
            None => plays.push(Play::of(n, step_ticks)),
        }
    }
    plays.sort_by_key(|p| p.start);
    if let Some(g) = gate {
        for p in &mut plays {
            if m.full_porta && m.porta != p.src.porta() {
                continue;
            }
            let gated = p.start.saturating_add(g);
            p.end = if p.step && m.arp.direction == 0 { gated } else { p.end.min(gated) };
            p.step = false;
        }
    }
    let plays = echoes(m, ch.pan as f32, plays, ppq);
    let mut out = if m.arp.direction != 0 { Arps::new(m, ppq, gate).run(plays, before) } else { plays };
    out.sort_by_key(|p| p.start);
    let mut notes: Vec<Note> = out.iter().filter(|p| p.start < before && p.playable()).map(Play::note).collect();
    notes.append(&mut kept);
    notes.sort_by_key(|n| n.position);
    notes
}

/// The echo delay (spec: audio/channel-misc.md "Echo delay"): each note followed by its echoes. A mono channel has
/// none.
fn echoes(misc: &ChannelMisc, pan: f32, plays: Vec<Play>, ppq: u16) -> Vec<Play> {
    let e = &misc.echo;
    let feed = (e.feed.clamp(0.0, 1.0) * 25600.0).round();
    if feed <= 0.0 || misc.mono {
        return plays;
    }
    let s = feed * (1.0f32 / 12800.0);
    let n = e.echoes.min(10);
    let step0 = (e.pan.clamp(-1.0, 1.0) * 12800.0).round() * (1.0f32 / 6400.0);
    let pitch = (e.pitch.clamp(-1.0, 1.0) * 1200.0).round();
    let time = (e.time.clamp(0.0, 1.0) * 384.0).round() as u64;
    let mods = [e.mod_x, e.mod_y].map(|m| (128.0 + m.clamp(-1.0, 1.0) * 128.0).round());
    let chan_pan = (pan + misc.levels[0]).clamp(-2.0, 2.0);
    let delay = |k: u32| (u64::from(k) * time * u64::from(ppq / 4) / 48) as u32;
    let moved = |v: f32, m: f32| {
        if m < 128.0 {
            (v + 1.0) * m * (1.0f32 / 128.0) - 1.0
        } else if m > 128.0 {
            1.0 - (1.0 - v) * (256.0 - m) * (1.0f32 / 128.0)
        } else {
            v
        }
    };
    let mut out = Vec::with_capacity(plays.len() * (n as usize + 1));
    for p in plays {
        // One row of echoes from the note's levels `from`, stepping by `sign`; `vol` the volume of each (fat mode),
        // else the volume falls by the feed.
        let row = |from: Play, sign: f32, fat: Option<f32>, first_place: i32, out: &mut Vec<Play>| {
            let (mut e2, mut step) = (from, step0 * sign);
            for k in 1..=n {
                let x = (e2.pan + step + chan_pan).clamp(-1.0, 1.0);
                if e.ping_pong && x.abs() == 1.0 {
                    step = -step;
                }
                e2.pan = x - chan_pan;
                e2.vol = match fat {
                    Some(v) => v,
                    None => e2.vol * s,
                };
                e2.pitch += pitch * sign;
                e2.mx = moved(e2.mx, mods[0]);
                e2.my = moved(e2.my, mods[1]);
                let d = delay(k);
                let place = if fat.is_some() { first_place + 2 * k as i32 } else { from.place };
                out.push(Play { start: p.start.saturating_add(d), end: p.end.saturating_add(d), place, ..e2 });
            }
        };
        if e.fat {
            let s2 = (f64::from(s) / ((f64::from(n) * 1.5 + 1.0) * 2.0)) as f32;
            let vol = p.vol;
            let own = Play { vol: (f64::from(vol) * (1.5 - f64::from(s2 * n as f32 * 2.0))) as f32, ..p };
            out.push(own);
            let mut rows = Vec::new();
            row(p, 1.0, Some(vol * s2), -1, &mut rows);
            let mut second = Vec::new();
            row(p, -1.0, Some(vol * s2), -2, &mut second);
            // Of the two echoes of one tick the second row's is played first.
            for (a, b) in rows.into_iter().zip(second) {
                out.push(b);
                out.push(a);
            }
        } else {
            out.push(p);
            row(p, 1.0, None, -1, &mut out);
        }
    }
    out.sort_by_key(|p| p.start);
    out
}

/// One entry of an arpeggio's note list: its pitch (cents: an offset from the leading note for a chord, the held
/// key itself for chord -1) and, for chord -1, the held note's levels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Entry {
    pitch: f32,
    held: Option<Play>,
}

/// A leading voice (spec: audio/channel-misc.md "Arpeggiator").
#[derive(Debug, Clone)]
struct Lead {
    play: Play,
    /// Chord -1: the colour whose held list it plays.
    colour: Option<u8>,
    list: Vec<Entry>,
    index: i32,
    release: u32,
    next: u32,
    /// The list was rebuilt since this voice last chose.
    marked: bool,
    chosen: bool,
    /// The pitch it played last (cents, as the list holds them), and the one that would have come next.
    last: f32,
    upcoming: Option<f32>,
    /// The note it has sounding.
    sounding: Option<Play>,
    /// Hold: it chose once.
    held_once: bool,
}

/// The arpeggiator of one channel over a pattern's notes in play.
struct Arps {
    direction: u8,
    range: u32,
    repeat: u32,
    chord: i32,
    template: Option<Template>,
    /// Arpeggio time in ticks, the note length (gate) in ticks; hold; slide.
    t: u32,
    g: u32,
    hold: bool,
    slide: bool,
    channel_porta: bool,
    /// The channel's gate time, which the arpeggio's notes pass too.
    gate: Option<u32>,
    full_porta: Option<bool>,
    rng: crate::engine::Mt19937,
}

impl Arps {
    fn new(misc: &ChannelMisc, ppq: u16, gate: Option<u32>) -> Arps {
        let a = &misc.arp;
        let time = time_stored(a.time);
        let t = law_ticks(time.min(TIME_OFF - 1), ppq).max(1);
        let gate_stored = (a.gate.clamp(0.0, 1.0) * 48.0).round() as u32;
        Arps {
            direction: a.direction,
            range: a.range.min(6),
            repeat: a.repeat.clamp(1, 6),
            chord: match a.template {
                Some(Template::RetriggerHeld) => -1,
                Some(_) => 0,
                None => a.chord,
            },
            template: a.template,
            t,
            g: (t * gate_stored / 48).max(1),
            hold: time >= TIME_OFF,
            slide: a.slide,
            channel_porta: misc.porta,
            gate,
            full_porta: misc.full_porta.then_some(misc.porta),
            rng: crate::engine::Mt19937::for_playback(),
        }
    }

    /// The template or chord's offsets in cents from the input note, or the pitches of the held notes.
    fn chord_notes(&self, held: Option<&[Play]>) -> Vec<Entry> {
        if let Some(offsets) = self.template.and_then(Template::offsets) {
            return offsets.iter().map(|&offset| Entry { pitch: f32::from(offset) * 100.0, held: None }).collect();
        }
        if let Some(h) = held.filter(|h| !h.is_empty()) {
            return h.iter().map(|p| Entry { pitch: p.pitch, held: Some(*p) }).collect();
        }
        let k = if held.is_some() { 1 } else { self.chord };
        let mut v = vec![Entry { pitch: 0.0, held: None }];
        if let Some(e) = usize::try_from(k).ok().filter(|&k| k >= 1).and_then(os_model::chords::entry) {
            let mut at = 0.0;
            for &i in e.intervals {
                at += f32::from(i) * 100.0;
                v.push(Entry { pitch: at, held: None });
            }
        }
        v
    }

    /// The note list built from the chord's notes (spec: "The note list").
    fn list(&self, chord: Vec<Entry>) -> Vec<Entry> {
        let c = chord.len() as i64;
        let per = c * i64::from(self.repeat);
        let total = i64::from(self.range.max(1)) * per;
        let len = match self.direction {
            3 if total > 1 => 2 * total - 2,
            4 if total > 1 => 2 * total,
            _ => total,
        };
        (0..len)
            .map(|i| {
                let j = match self.direction {
                    2 => total - 1 - i,
                    3 if i >= total => 2 * total - i - 2,
                    4 if i >= total => 2 * total - i - 1,
                    _ => i,
                };
                let mut octave = j / per;
                let note = (j % per) % c;
                if self.range == 0 {
                    octave += note.min(5);
                }
                let e = chord[note as usize];
                Entry { pitch: e.pitch + octave as f32 * 1200.0, ..e }
            })
            .collect()
    }

    /// The next entry of `lead` (spec: "Choosing the next note").
    fn choose(&mut self, lead: &mut Lead) -> Entry {
        let count = lead.list.len() as i32;
        if lead.marked && lead.chosen {
            lead.index = anchor(&lead.list, lead.last, lead.upcoming);
        }
        lead.marked = false;
        lead.index = if self.direction == 5 {
            (f64::from(self.rng.next_u32()) * 2f64.powi(-32) * f64::from(count)) as i32
        } else {
            (lead.index + count + 1).rem_euclid(count.max(1))
        };
        let e = lead.list[lead.index as usize];
        lead.chosen = true;
        lead.last = e.pitch;
        lead.upcoming = (self.direction != 5).then(|| lead.list[((lead.index + 1) % count) as usize].pitch);
        e
    }

    /// The note `lead` plays for entry `e` from tick `at`.
    fn note_for(&self, lead: &Lead, e: Entry, at: u32) -> Play {
        let l = &lead.play;
        match e.held {
            // Chord -1: the held note's levels; its fine pitch is not played.
            Some(h) => Play { start: at, end: at, step: false, pitch: e.pitch, place: -1, src: Note { fine_pitch: 120, group: l.src.group, flags: l.src.flags, ..h.src }, ..h },
            None => Play { start: at, end: at, step: false, pitch: l.pitch + e.pitch, place: -1, ..*l },
        }
    }

    /// Ends the note `lead` has sounding at tick `at`, into `out`.
    fn close(&self, lead: &mut Lead, at: u32, out: &mut Vec<Play>) {
        if let Some(mut p) = lead.sounding.take() {
            p.end = at.max(p.start.saturating_add(1));
            if let Some(g) = self.gate.filter(|_| self.full_porta.is_none_or(|porta| porta == p.src.porta())) {
                p.end = p.end.min(p.start.saturating_add(g));
            }
            out.push(p);
        }
    }

    /// One tick of a leading voice (spec: "Timing").
    fn work(&mut self, lead: &mut Lead, tick: u32, out: &mut Vec<Play>) {
        if self.hold || self.slide {
            // Each slide-mode choice lasts until the next; after the first, the instrument's portamento
            // glides between the pitches on instruments with tuning support. A held arpeggio chooses once.
            let due = if self.hold { !lead.held_once } else { tick >= lead.next };
            if due {
                let glides = self.slide && lead.chosen;
                lead.held_once = true;
                let e = self.choose(lead);
                self.close(lead, tick, out);
                let mut note = self.note_for(lead, e, tick);
                if glides {
                    note.portamento = Some(!self.channel_porta);
                }
                lead.sounding = Some(note);
                lead.next = tick.saturating_add(self.t);
            }
            return;
        }
        if tick < lead.release {
            return;
        }
        // Chord -1: one held key whose pitch is sounding is one held note.
        if self.holds_only_sounding_key(lead) {
            if lead.marked {
                lead.marked = false;
            }
            return;
        }
        self.close(lead, tick, out);
        if tick >= lead.next {
            let e = self.choose(lead);
            lead.sounding = Some(self.note_for(lead, e, tick));
            lead.release = tick.saturating_add(self.g);
            lead.next = tick.saturating_add(self.t);
        }
    }

    fn holds_only_sounding_key(&self, lead: &Lead) -> bool {
        self.template != Some(Template::RetriggerHeld) && lead.colour.is_some() && lead.list.len() == 1
            && lead.sounding.is_some_and(|s| lead.list[0].held.is_some_and(|h| h.pitch == s.pitch))
    }

    fn next_work(&self, lead: &Lead) -> Option<u32> {
        if self.hold || (!self.slide && self.holds_only_sounding_key(lead)) {
            return None;
        }
        Some(if self.slide || lead.sounding.is_none() { lead.next } else { lead.release })
    }

    /// Update the held chords, then advance each playing arpeggio. New notes are already ordered by onset.
    fn advance(&mut self, state: &mut ArpState, tick: u32, arrivals: impl IntoIterator<Item = Play>, out: &mut Vec<Play>) {
        let ArpState { leads, held } = state;
        if self.chord < 0 {
            for (&colour, list) in held.iter_mut() {
                let before = list.len();
                list.retain(|p| p.end > tick);
                if list.len() != before {
                    for lead in leads.iter_mut().filter(|l| l.colour == Some(colour)) {
                        lead.marked = true;
                    }
                }
            }
        }
        leads.retain_mut(|lead| {
            let playing = match lead.colour {
                Some(colour) => held.get(&colour).is_some_and(|notes| !notes.is_empty()),
                None => lead.play.end > tick,
            };
            if !playing {
                self.close(lead, tick, out);
            }
            playing
        });
        for play in arrivals {
            if self.chord < 0 {
                let colour = play.src.colour();
                let list = held.entry(colour).or_default();
                let first = list.is_empty();
                let at = list.partition_point(|h| h.pitch < play.pitch);
                list.insert(at, play);
                if first {
                    leads.push(Lead::new(play, Some(colour)));
                } else {
                    for lead in leads.iter_mut().filter(|l| l.colour == Some(colour)) {
                        lead.marked = true;
                    }
                }
            } else {
                leads.push(Lead::new(play, None));
            }
        }
        for lead in leads {
            if lead.list.is_empty() || (self.chord < 0 && lead.marked) {
                let held = lead.colour.map(|c| held.get(&c).map_or(&[][..], Vec::as_slice));
                lead.list = self.list(self.chord_notes(held));
            }
            if !lead.list.is_empty() {
                self.work(lead, tick, out);
            }
        }
    }

    /// The notes the arpeggiator plays over `plays`, with the notes that lead no arpeggio as they are.
    fn run(mut self, plays: Vec<Play>, before: u32) -> Vec<Play> {
        let mut out = Vec::new();
        let Some(first) = plays.first().map(|p| p.start) else { return out };
        let mut state = ArpState::default();
        let mut at = 0;
        let mut tick = first;
        while tick < before {
            let count = plays[at..].partition_point(|p| p.start <= tick);
            self.advance(&mut state, tick, plays[at..at + count].iter().copied(), &mut out);
            at += count;
            // Nothing changes between new starts, input ends, and the next arpeggio choice or gate release.
            let starts = plays.get(at).map(|p| p.start);
            let ends = if self.chord < 0 {
                state.held.values().flatten().map(|p| p.end).min()
            } else {
                state.leads.iter().map(|l| l.play.end).min()
            };
            let work = state.leads.iter().filter_map(|l| self.next_work(l)).min();
            tick = [starts, ends, work].into_iter().flatten().filter(|&next| next > tick).min().unwrap_or(before);
        }
        for mut lead in state.leads {
            self.close(&mut lead, before, &mut out);
        }
        out
    }
}

#[derive(Default)]
struct ArpState {
    leads: Vec<Lead>,
    /// Chord -1 uses the held notes of each colour or MIDI channel, in order of pitch.
    held: BTreeMap<u8, Vec<Play>>,
}

impl Lead {
    fn new(play: Play, colour: Option<u8>) -> Lead {
        Lead {
            play,
            colour,
            list: Vec::new(),
            index: play.place,
            release: play.start,
            next: play.start,
            marked: false,
            chosen: false,
            last: 0.0,
            upcoming: None,
            sounding: None,
            held_once: false,
        }
    }
}

/// After the list was rebuilt: the place before the entry to go on from (spec: "Choosing the next note"). The entry
/// nearest the pitch played last (the later of equally near ones), or, when one is strictly nearer the pitch that would
/// have come next, the entry before that one.
fn anchor(list: &[Entry], last: f32, upcoming: Option<f32>) -> i32 {
    let nearest = |p: f32| {
        let mut best = (0usize, f32::INFINITY);
        for (i, e) in list.iter().enumerate() {
            let d = (e.pitch - p).round().abs();
            if d <= best.1 {
                best = (i, d);
            }
        }
        best
    };
    let (a, da) = nearest(last);
    if let Some(u) = upcoming {
        let (b, db) = nearest(u);
        if db < da {
            return b as i32 - 1;
        }
    }
    a as i32
}

/// A live output note. Its raw key is only used to find the notes started by an input release; arpeggios and echoes
/// deliver their own keys and MIDI channel to the instrument.
pub(crate) struct LiveEvent {
    pub(crate) channel: usize,
    pub(crate) note: Note,
    pub(crate) started: bool,
}

/// The keyboard and MIDI side of the note processors. Its tick advances even when the song is paused or jumps.
#[derive(Default)]
pub(crate) struct LiveNotes {
    tick: u32,
    next_id: u32,
    channels: BTreeMap<usize, LiveChannel>,
}

struct LiveChannel {
    input: BTreeMap<(u16, u8), (u32, u32)>,
    pending: Vec<Play>,
    plain: Vec<Play>,
    arp: Option<(Arps, ArpState)>,
    ended: Vec<Play>,
}

impl LiveNotes {
    /// Returns true when the rack processors own this key, including a key excluded by the channel's zone.
    pub(crate) fn start(&mut self, channel: usize, mut note: Note, input_channel: u8, misc: &ChannelMisc, pan: f32, ppq: u16, is_layer: bool) -> bool {
        let gate = gate_ticks(misc, ppq);
        let shift = shift_ticks(misc, ppq);
        let echo = !misc.mono && misc.echo.feed > 0.0 && (misc.echo.echoes > 0 || misc.echo.fat);
        if !is_layer && gate.is_none() && shift == 0 && !echo && misc.arp.direction == 0 {
            return false;
        }
        if !key_in_range(misc, note.key) {
            return true;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let now = self.tick;
        let lane = self.channels.entry(channel).or_insert_with(|| LiveChannel {
            input: BTreeMap::new(),
            pending: Vec::new(),
            plain: Vec::new(),
            arp: (misc.arp.direction != 0).then(|| {
                let mut arp = Arps::new(misc, ppq, gate);
                if misc.arp.direction == 5 {
                    // Distinct live gestures get a different deterministic seed, even after all keys have gone up.
                    arp.rng = crate::engine::Mt19937::new(crate::engine::Mt19937::SEED.wrapping_add(id));
                }
                (arp, ArpState::default())
            }),
            ended: Vec::new(),
        });
        lane.input.insert((note.key, input_channel), (id, now));
        note.id = os_model::Id(id);
        note.position = now.saturating_add(shift);
        let end = match gate {
            Some(g) if !misc.full_porta || !misc.porta => note.position.saturating_add(g),
            _ => u32::MAX,
        };
        let play = Play { end, ..Play::of(&note, 1) };
        if echo {
            lane.pending.extend(echoes(misc, pan, vec![play], ppq));
        } else {
            lane.pending.push(play);
        }
        lane.pending.sort_by_key(|p| p.start);
        true
    }

    pub(crate) fn release(&mut self, channel: usize, key: u16, input_channel: u8) {
        let Some(lane) = self.channels.get_mut(&channel) else { return };
        let Some((id, start)) = lane.input.remove(&(key, input_channel)) else { return };
        let length = self.tick.saturating_sub(start).max(1);
        let release = |play: &mut Play| {
            if play.src.id.0 == id {
                play.end = play.end.min(play.start.saturating_add(length));
            }
        };
        lane.pending.iter_mut().chain(&mut lane.plain).for_each(release);
        if let Some((_, arp)) = &mut lane.arp {
            arp.held.values_mut().flatten().for_each(release);
            arp.leads.iter_mut().for_each(|lead| release(&mut lead.play));
        }
    }

    pub(crate) fn active(&self) -> bool {
        !self.channels.is_empty()
    }

    pub(crate) fn channels(&self) -> impl Iterator<Item = usize> + '_ {
        self.channels.keys().copied()
    }

    pub(crate) fn retain_channels(&mut self, channels: usize) {
        self.channels.retain(|&ch, _| ch < channels);
    }

    pub(crate) fn advance(&mut self, out: &mut Vec<LiveEvent>) {
        let tick = self.tick;
        self.channels.retain(|&channel, lane| {
            let count = lane.pending.partition_point(|p| p.start <= tick);
            let starts = lane.pending.drain(..count);
            let event = |play: &Play, started| {
                let note = play.note();
                LiveEvent { channel, note, started }
            };
            if let Some((arp, state)) = &mut lane.arp {
                arp.advance(state, tick, starts, &mut lane.ended);
                out.extend(lane.ended.drain(..).filter(Play::playable).map(|p| event(&p, false)));
                out.extend(state.leads.iter().filter_map(|l| l.sounding.as_ref().filter(|p| p.start == tick && p.playable())).map(|p| event(p, true)));
                return !lane.pending.is_empty() || !state.leads.is_empty();
            }
            lane.plain.retain(|p| {
                if p.end <= tick {
                    if p.playable() {
                        out.push(event(p, false));
                    }
                    return false;
                }
                true
            });
            for p in starts.filter(Play::playable) {
                out.push(event(&p, true));
                lane.plain.push(p);
            }
            !lane.pending.is_empty() || !lane.plain.is_empty()
        });
        self.tick = if self.channels.is_empty() { 0 } else { self.tick.saturating_add(1) };
    }
}
