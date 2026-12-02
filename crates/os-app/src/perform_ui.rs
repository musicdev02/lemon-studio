// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::perform` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::collections::BTreeMap;
use os_model::{Clip, PerfSettings, Project, TimeMarker};
use crate::app::State;
use crate::app::App;
use crate::playlist::{Bars, arr_mut, clips, markers, start_marker, track_info};
#[allow(unused_imports)]
use crate::perform::*;

pub fn on(s: &State) -> bool {
    s.session.project.performance == Some(true)
}

/// The performance zone's end (the Start marker), while performance mode is on (§2).
pub fn zone(s: &State) -> Option<u32> {
    zone_in(&s.session)
}

fn ppq(s: &State) -> u32 {
    u32::from(s.session.project.ppq.max(4))
}

/// The zone's columns: where each starts (§2). Meter markers set the bar grid. Other markers before Start lay out
/// explicit columns. With none, each bar starts a column. Tick zero starts the first column.
pub fn columns(s: &State) -> Vec<u32> {
    let Some(z) = zone(s) else { return Vec::new() };
    let mut at: Vec<u32> = markers(&s.session).iter()
        .filter(|m| m.position < z && !matches!(m.kind, TimeMarker::START | TimeMarker::SIGNATURE))
        .map(|m| m.position).collect();
    if at.is_empty() {
        return Bars::new(&s.session).lines(0, z).into_iter().map(|(_, tick, _)| tick).collect();
    }
    at.sort_unstable();
    at.dedup();
    if at.first() != Some(&0) {
        at.insert(0, 0);
    }
    at
}

/// An unnamed plain marker in the zone is drawn as "Pad #n", its column's number (§1).
pub fn pad_name(s: &State, m: &TimeMarker) -> Option<String> {
    zone(s).filter(|&z| m.kind == TimeMarker::PLAIN && m.name.is_empty() && m.position < z)?;
    let cols = columns(s);
    cols.binary_search(&m.position).ok().map(|k| format!("Pad #{}", k + 1))
}

/// Clip `i`'s slot (track, column) when it lies in the zone.
pub fn slot_of(s: &State, i: usize) -> Option<(u16, usize)> {
    let z = zone(s)?;
    let c = clips(&s.session).get(i).filter(|c| c.position < z)?;
    Some((c.track, column_of(&columns(s), c.position)))
}

/// The clips of a slot, in time order.
fn slot_clips(s: &State, cols: &[u32], track: u16, col: usize) -> Vec<Clip> {
    let (a, b) = (cols.get(col).copied().unwrap_or(u32::MAX), cols.get(col + 1).copied().or(zone(s)).unwrap_or(u32::MAX));
    let mut v: Vec<Clip> = clips(&s.session).iter().filter(|c| c.track == track && c.position >= a && c.position < b).copied().collect();
    v.sort_by_key(|c| c.position);
    v
}

fn settings(s: &State, track: u16) -> PerfSettings {
    track_info(&s.session, track).map(|t| t.perf).unwrap_or_default()
}

/// Where in a clip of `len` ticks starting at `at` it begins playing, by Position sync (§4), on the song's grid from the
/// Start marker.
fn position_offset(sync: u8, at: u32, z: u32, len: u32, ppq: u32) -> u32 {
    let Some(unit) = PerfSettings::sync_ticks(sync, ppq, len, false) else { return 0 };
    let rel = i64::from(at) - i64::from(z);
    (rel.rem_euclid(i64::from(unit.max(1))) as u32) % len.max(1)
}

/// The slot's next clip by round robin (§2), and the turn moved on. A MIDI note's velocity (`Perform::vel`, with the
/// ▸ menu's Velocity picks sub-clips on) picks it instead: the velocity range split evenly over the slot's clips
/// (§3a), and the turn goes on from there.
fn next_in_slot(s: &mut State, cols: &[u32], track: u16, col: usize) -> Option<Clip> {
    let list = slot_clips(s, cols, track, col);
    if list.is_empty() {
        return None;
    }
    let n = list.len();
    let by_vel = s.session.perform.vel.filter(|_| s.playlist.perf_velocity_subclips).map(|v| (usize::from(v.clamp(1, 127)) - 1) * n / 127);
    let turn = s.session.perform.turn.entry((track, col)).or_insert(0);
    let i = by_vel.unwrap_or(*turn % n);
    *turn = (i + 1) % n;
    Some(list[i])
}

/// Left click on zone clip `i` (§3): its slot plays on its track, from the next Trigger sync point after `now` (the
/// song position while playing; `None` while stopped, when it starts with playback), at once with `instant` (Alt).
/// `queue` (Shift) waits for the playing clip to end its pass. Returns the hint, `None` when `i` is not in the zone.
pub fn trigger(s: &mut State, i: usize, now: Option<u32>, instant: bool, queue: bool) -> Option<String> {
    let (track, col) = slot_of(s, i)?;
    trigger_slot(s, track, col, now, instant, queue, Launch::Mouse)
}

#[derive(Clone, Copy)]
enum Launch {
    Mouse,
    Key(u8),
    Scene,
}

/// `trigger` for slot (`track`, `col`); `None` when the slot has no clips.
fn trigger_slot(s: &mut State, track: u16, col: usize, now: Option<u32>, instant: bool, queue: bool, launch: Launch) -> Option<String> {
    let z = zone(s)?;
    let set = settings(s, track);
    let cols = columns(s);
    // Latch: the playing slot's press stops it.
    if set.press == 3 && s.session.perform.live.get(&track).is_some_and(|l| l.column == col && now.is_none_or(|t| t < l.until())) {
        stop(s, track, now, instant);
        return Some(format!("{}: stopped", crate::playlist::track_name(&s.session, track)));
    }
    let first = next_in_slot(s, &cols, track, col)?;
    if let Some(now) = now {
        observe(&mut s.session, now, true);
    }
    if let Launch::Key(key) = launch
        && let Some(former) = s.session.perform.keys.remove(&key).filter(|&former| former != track)
    {
        release_track(s, former, now);
    }
    s.session.perform.clear_hold(track);
    let p = ppq(s);
    let unit = sync_unit(s, set.trigger_sync, first.length);
    let at = match now {
        None => s.session.song_pos.max(z),
        Some(t) if instant => t,
        Some(t) => {
            let playing = s.session.perform.live.get(&track).and_then(|l| l.pass_at(t)).map(Clip::end);
            match playing.filter(|_| queue || set.queue) {
                Some(end) => end,
                None => match unit {
                    Some(unit) => sync_point(t, z, unit, set.tolerant),
                    None => t,
                },
            }
        }
    };
    let skip = position_offset(set.position_sync, at, z, first.length, p);
    // Hold & motion stays on the slot while held, then moves on (`release`).
    let motion = if set.press == 2 { 0 } else { set.motion };
    // A queued or synced start keeps what plays until then.
    let kept = s.session.perform.live.get(&track).filter(|_| now.is_some()).map_or_else(Vec::new, |l| cut_at(&s.session, l, at));
    let slots = if motion > 1 { first_slots(&s.session, &cols, track) } else { BTreeMap::new() };
    let live = Live::launched(&s.session, kept, col, first, at, skip, motion, now.is_none(), slots);
    s.session.perform.live.insert(track, live);
    if matches!(set.press, 1 | 2) {
        match launch {
            Launch::Mouse => s.session.perform.held = Some(track),
            Launch::Key(key) => {
                s.session.perform.keys.insert(key, track);
            }
            Launch::Scene => {}
        }
    }
    s.session.dirty = true;
    let (bar, step, _) = crate::views::toolbar::bst_ticks(f64::from(at) * 96.0 / f64::from(p));
    Some(format!("{}: {} at {bar}:{step:02}", crate::playlist::track_name(&s.session, track), PerfSettings::PRESSES[usize::from(set.press)]))
}

/// The Trigger sync unit (§3, §4): the track's `sync` setting for a clip of `len` ticks, or with note 127 held the
/// global snap (Lemon Studio's reading of the manual's "Global Snap": Line and Cell count as a beat, (none) as no sync).
fn sync_unit(s: &State, sync: u8, len: u32) -> Option<u32> {
    use crate::playlist::Snap;
    if !s.session.perform.snap {
        return PerfSettings::sync_ticks(sync, ppq(s), len, true);
    }
    match s.global_snap.now {
        Snap::None => None,
        Snap::Line | Snap::Cell => Some(ppq(s)),
        sn => Some(sn.ticks(ppq(s), 0.0)),
    }
}

/// The tracks with clips starting in column `col` that pass `keep`, sorted.
fn column_tracks(s: &State, col: usize, keep: impl Fn(u16) -> bool) -> Vec<u16> {
    let Some(z) = zone(s) else { return Vec::new() };
    let cols = columns(s);
    let mut tracks: Vec<u16> = clips(&s.session).iter().filter(|c| c.position < z && column_of(&cols, c.position) == col).map(|c| c.track).filter(|&t| keep(t)).collect();
    tracks.sort_unstable();
    tracks.dedup();
    tracks
}

/// A column scene (§3a): the clips that start in column `col` on every track that has some there. `None` when the
/// column has no clips.
pub fn trigger_scene(s: &mut State, col: usize, now: Option<u32>, instant: bool, plus: bool) -> Option<String> {
    let slots = column_tracks(s, col, |_| true).into_iter().map(|t| (t, col)).collect();
    play_scene(s, slots, &(col + 1).to_string(), now, instant, plus)
}

/// The slots a Ctrl+click on zone clip `i` triggers (§3a), and the scene's name for the hint: the clip's clip group
/// (each grouped clip's slot, the earliest on a track), else its column on its track group's tracks (the group track
/// and those grouped under it), else its column on every track.
pub fn scene_of(s: &State, i: usize) -> Option<(Vec<(u16, usize)>, String)> {
    let z = zone(s)?;
    let (track, col) = slot_of(s, i)?;
    let all = clips(&s.session);
    let g = all.get(i)?.group();
    if g != 0 {
        let cols = columns(s);
        let mut v: Vec<&Clip> = all.iter().filter(|c| c.group() == g && c.position < z).collect();
        v.sort_by_key(|c| (c.track, c.position));
        v.dedup_by_key(|c| c.track);
        return Some((v.iter().map(|c| (c.track, column_of(&cols, c.position))).collect(), format!("(clip group {g})")));
    }
    let lead = crate::playlist::group_track(&s.session, track).or(crate::playlist::is_group_track(&s.session, track).then_some(track));
    let Some(l) = lead else {
        return Some((column_tracks(s, col, |_| true).into_iter().map(|t| (t, col)).collect(), (col + 1).to_string()));
    };
    let tracks = column_tracks(s, col, |t| t == l || crate::playlist::group_track(&s.session, t) == Some(l));
    Some((tracks.into_iter().map(|t| (t, col)).collect(), format!("{} ({})", col + 1, crate::playlist::track_name(&s.session, l))))
}

/// Ctrl+click on zone clip `i` (§3a): the scene `scene_of` names.
pub fn trigger_clip_scene(s: &mut State, i: usize, now: Option<u32>, instant: bool, plus: bool) -> Option<String> {
    let (slots, name) = scene_of(s, i)?;
    play_scene(s, slots, &name, now, instant, plus)
}

/// A scene (§3a): `slots` triggered together, each track by its own settings. A Scene stops the tracks not in it; a
/// +Scene (`plus`) leaves them playing. `None` when there are none.
fn play_scene(s: &mut State, slots: Vec<(u16, usize)>, name: &str, now: Option<u32>, instant: bool, plus: bool) -> Option<String> {
    if slots.is_empty() {
        return None;
    }
    if !plus {
        let others: Vec<u16> = s.session.perform.live.keys().copied().filter(|t| !slots.iter().any(|x| x.0 == *t)).collect();
        for t in others {
            stop(s, t, now, instant);
        }
    }
    for &(t, col) in &slots {
        trigger_slot(s, t, col, now, instant, false, Launch::Scene);
    }
    let n = slots.len();
    Some(format!("{} {name}: {n} track{}", if plus { "+Scene" } else { "Scene" }, if n == 1 { "" } else { "s" }))
}

/// The track progress display (§3): each launched track's progress through its pass at `tick`, 0 to 1.
pub fn track_progress(s: &State, tick: u32) -> Vec<(u16, f32)> {
    let all = clips(&s.session);
    progress(s, tick).into_iter().filter_map(|(i, k)| all.get(i).map(|c| (c.track, k))).collect()
}

/// The progress display (§3): each launched track's zone clip sounding at `tick` (the clip index) and how far into it
/// the pass playing is, 0 to 1.
pub fn progress(s: &State, tick: u32) -> Vec<(usize, f32)> {
    let Some(z) = zone(s) else { return Vec::new() };
    let (all, cols) = (clips(&s.session), columns(s));
    let mut out = Vec::new();
    for (&track, l) in &s.session.perform.live {
        let Some(p) = l.pass_at(tick) else { continue };
        // The zone clip the pass is a copy of: same track and source, the launched column's first.
        let found = all.iter().enumerate().filter(|(_, c)| c.track == track && c.position < z && c.source == p.source);
        let Some((i, c)) = found.min_by_key(|(_, c)| (column_of(&cols, c.position) != l.column, c.position)) else { continue };
        let len = c.length.max(1);
        let done = len.saturating_sub(p.end() - tick);
        out.push((i, done as f32 / len as f32));
    }
    out
}

/// Stop `track`'s clip (§3): at the next Trigger sync point after `now`, or at once with `instant` (or while stopped).
pub fn stop(s: &mut State, track: u16, now: Option<u32>, instant: bool) -> bool {
    s.session.perform.clear_hold(track);
    if let Some(now) = now {
        observe(&mut s.session, now, true);
    }
    let Some(l) = s.session.perform.live.get(&track) else { return false };
    let Some(t) = now else {
        s.session.perform.live.remove(&track);
        s.session.dirty = true;
        return true;
    };
    let set = settings(s, track);
    let z = zone(s).unwrap_or(0);
    let len = l.pass_at(t).map_or(4 * ppq(s), |c| c.length);
    let at = match sync_unit(s, set.trigger_sync, len).filter(|_| !instant) {
        Some(unit) => sync_point(t, z, unit, false),
        None => t,
    };
    let passes = cut_at(&s.session, l, at);
    if passes.is_empty() || at <= t {
        s.session.perform.live.remove(&track);
    } else if let Some(l) = s.session.perform.live.get_mut(&track) {
        l.stop_at(at, passes);
    }
    s.session.dirty = true;
    true
}

/// The mouse button is up after a press on a slot (§4 Press): Hold & stop stops at once, Hold & motion moves on as
/// Motion says when the pass playing ends.
pub fn release(s: &mut State, now: Option<u32>) {
    if let Some(track) = s.session.perform.held.take() {
        release_track(s, track, now);
    }
}

/// A note on the Performance mode MIDI channel (§3): notes 0–119 are 10 tracks of 12 slots, the note / 12 the track
/// and the note % 12 the column. A key's release ends Press Hold & stop and Hold & motion as the mouse button's does.
pub fn midi_note(s: &mut State, key: u8, vel: u8, down: bool, now: Option<u32>) -> Option<String> {
    zone(s)?;
    if key >= 120 {
        return match key {
            125 | 126 => {
                s.session.perform.scene = if down { Some(key == 126) } else { None };
                None
            }
            127 => {
                s.session.perform.snap = down;
                None
            }
            _ if down => scroll(s, key),
            _ => None,
        };
    }
    if !down {
        if let Some(track) = s.session.perform.keys.remove(&key) {
            release_track(s, track, now);
        }
        return None;
    }
    let o = s.session.perform.origin;
    let (track, col) = (o.0 + u16::from(key / 12), o.1 + usize::from(key % 12));
    if let Some(plus) = s.session.perform.scene {
        s.session.perform.vel = Some(vel);
        let hint = trigger_scene(s, col, now, false, plus);
        s.session.perform.vel = None;
        return hint;
    }
    s.session.perform.vel = Some(vel);
    let hint = trigger_slot(s, track, col, now, false, false, Launch::Key(key));
    s.session.perform.vel = None;
    hint
}

/// The typing keyboard's Performance mode layout (§3, the original's as measured): the note a physical key plays, by
/// the MIDI rule above. The left hand's rows 1–5, Q–T, A–G and Z–B are tracks 1–4, the right hand's 6–0, Y–P, H–; and
/// N–/ tracks 5–8, a row's five keys columns 1–5.
pub fn typing_note(code: crate::keys::KeyCode) -> Option<u8> {
    use crate::keys::KeyCode::*;
    const ROWS: [[crate::keys::KeyCode; 5]; 8] = [
        [Digit1, Digit2, Digit3, Digit4, Digit5],
        [KeyQ, KeyW, KeyE, KeyR, KeyT],
        [KeyA, KeyS, KeyD, KeyF, KeyG],
        [KeyZ, KeyX, KeyC, KeyV, KeyB],
        [Digit6, Digit7, Digit8, Digit9, Digit0],
        [KeyY, KeyU, KeyI, KeyO, KeyP],
        [KeyH, KeyJ, KeyK, KeyL, Semicolon],
        [KeyN, KeyM, Comma, Period, Slash],
    ];
    ROWS.iter().enumerate().find_map(|(t, row)| row.iter().position(|&k| k == code).map(|c| (t * 12 + c) as u8))
}

/// Notes 120–124 (§3): scroll the MIDI grid up, down, left or right, a track or column at a time or a page with paging
/// on, which 124 toggles.
fn scroll(s: &mut State, key: u8) -> Option<String> {
    let cols = columns(s).len();
    let p = &mut s.session.perform;
    let (dt, dc) = if p.paging { GRID } else { (1, 1) };
    match key {
        120 => p.origin.0 = p.origin.0.saturating_sub(dt),
        121 => p.origin.0 = (p.origin.0 + dt).min(crate::playlist::TRACKS - GRID.0),
        122 => p.origin.1 = p.origin.1.saturating_sub(dc),
        123 => p.origin.1 = (p.origin.1 + dc).min(cols.saturating_sub(1)),
        124 => p.paging = !p.paging,
        _ => return None,
    }
    let (t, c) = (p.origin.0 + 1, p.origin.1 + 1);
    let paging = if p.paging { ", paging" } else { "" };
    s.session.dirty = true;
    Some(format!("Performance MIDI grid: tracks {t}–{}, columns {c}–{}{paging}", t + GRID.0 - 1, c + GRID.1 - 1))
}

/// The part of the zone the MIDI grid reaches, as (first track, track count, from tick, to tick), while the Performance
/// mode MIDI channel is set (the playlist outlines it).
pub fn grid_area(s: &State) -> Option<(u16, u16, u32, u32)> {
    let z = zone(s)?;
    (crate::prefs::number(&crate::prefs::PERFORMANCE_CHANNEL) != 0).then_some(())?;
    let (cols, o) = (columns(s), s.session.perform.origin);
    let from = *cols.get(o.1)?;
    let to = cols.get(o.1 + GRID.1).copied().unwrap_or(z);
    Some((o.0, GRID.0, from, to))
}

fn release_track(s: &mut State, track: u16, now: Option<u32>) {
    let set = settings(s, track);
    match set.press {
        1 => {
            stop(s, track, now, true);
        }
        2 => {
            if let Some(now) = now {
                observe(&mut s.session, now, true);
            }
            let (Some(l), Some(t)) = (s.session.perform.live.get(&track).cloned(), now) else { return };
            let Some(cur) = l.pass_at(t).copied() else { return };
            // The pass playing finishes; Motion picks what follows it.
            let cols = columns(s);
            let kept = cut_at(&s.session, &l, cur.end());
            let slots = first_slots(&s.session, &cols, track);
            let occupied = slots.keys().copied().collect::<Vec<_>>();
            let next = step(set.motion, l.column, &occupied, &mut rng(t, track));
            let live = if let Some((col, first)) = next.and_then(|col| slots.get(&col).map(|&clip| (col, clip))) {
                Live::launched(&s.session, kept, col, first, cur.end(), 0, set.motion, false, slots)
            } else {
                let mut live = l;
                live.stop_at(cur.end(), kept);
                live
            };
            s.session.perform.live.insert(track, live);
            s.session.dirty = true;
        }
        _ => {}
    }
}

/// Performance mode on or off, a change of the project with no undo step of its own.
fn set_performance(s: &mut State, on: bool) {
    let mut c = crate::control::command::Command::set_project();
    if let crate::control::command::Command::SetProject { performance, .. } = &mut c {
        *performance = Some(on);
    }
    if let Err(e) = crate::control_ui::run(s, vec![c]) {
        s.message = Some(e);
    }
}

/// Ctrl+P and the Arranger ▸ menu's Performance mode (§1): switching it on switches to SONG. Off, nothing is launched.
pub fn toggle(s: &mut State) -> String {
    let on = !on(s);
    set_performance(s, on);
    if on {
        s.set_song_mode(true);
    } else {
        s.session.perform = Perform::default();
    }
    s.session.dirty = true;
    format!("Performance mode: {}", if on { "on" } else { "off" })
}

/// Prepare for performance mode (§1) with the Marker settings `f`, one undo step: `f.count` unnamed markers
/// `f.spacing` bars apart from bar 1, then a bar of space after the last column and the Start marker.
pub fn prepare_with(s: &mut State, f: MarkerForm) -> String {
    let (count, spacing) = (usize::from(f.count.max(1)), usize::from(f.spacing.max(1)));
    let start_bar = count * spacing + 1;
    let bars = Bars::new(&s.session);
    let lines: Vec<u32> = std::iter::successors(Some(0), |&tick| bars.next_grid(tick, None)).take(start_bar + 1).collect();
    let Some(&start) = lines.get(start_bar) else { return "Performance markers exceed the timeline".into() };
    crate::control_ui::settle_ids(s);
    let held = s.session.project.arrangement().map(|a| a.markers.clone()).unwrap_or_default();
    let kept = held.iter().filter(|m| !(m.kind == TimeMarker::START || (m.kind == TimeMarker::PLAIN && m.position < start))).cloned();
    let made = (0..count).map(|k| TimeMarker::new(lines[k * spacing], "")).chain([TimeMarker { kind: TimeMarker::START, ..TimeMarker::new(start, "Start") }]);
    let markers = kept.chain(made).map(|m| crate::control::command::MarkerIn::of(&m)).collect();
    let mut on = crate::control::command::Command::set_project();
    if let crate::control::command::Command::SetProject { performance, .. } = &mut on {
        *performance = Some(true);
    }
    let cmds = vec![crate::control::command::Command::SetMarkers { markers }, on];
    if let Err(e) = crate::control_ui::command(s, "Prepare for performance mode", None, cmds) {
        return e;
    }
    s.set_song_mode(true);
    s.session.song_pos = start;
    s.session.dirty = true;
    format!("Prepared for performance mode: {count} columns, Start marker at bar {}", start_bar + 1)
}

impl App {
    /// Prepare for performance mode (§1): the question first, then Marker settings, then the markers.
    pub fn ask_prepare(&mut self) {
        use crate::dialog::{spans, Answer, Kind, Msg, Then};
        self.show_msg(Msg::new(Kind::Question, "Confirm", spans(&[CONFIRM]), &[Answer::Ok, Answer::Cancel], Then::PerfConfirm));
    }

    /// Ok to the question: the Marker settings dialog at its defaults.
    pub fn open_marker_settings(&mut self) {
        self.state.playlist.popup = None;
        self.show_form(crate::dialog::Body::Markers(MarkerForm::default()));
    }

    fn marker_form(&mut self) -> Option<&mut MarkerForm> {
        match &mut self.state.dialogs.last_mut()?.body {
            crate::dialog::Body::Markers(f) => Some(f),
            _ => None,
        }
    }

    /// A click on a Marker settings box: its list under it, the current value marked.
    pub fn marker_list(&mut self, spacing: bool) {
        use crate::playlist::{Cmd, Mark, PItem, Popup};
        let Some(f) = self.marker_form().copied() else { return };
        let act = crate::app::Action::Dlg(crate::dialog::DHit::MarkerValue(spacing));
        let Some(r) = self.hits.iter().rev().find(|h| h.action == act).map(|h| h.rect) else { return };
        let (cur, values) = if spacing { (f.spacing, MarkerForm::SPACINGS) } else { (f.count, MarkerForm::COUNTS) };
        let items = values.map(|v| PItem::new(v.to_string(), Cmd::PerfMarkerPick(spacing, v)).mark(Mark::Radio(v == cur))).collect();
        self.state.playlist.popup = Some(Popup { x: r.x, y: r.bottom() + 1.0, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    /// A pick in a Marker settings list sets its box.
    pub fn marker_pick(&mut self, spacing: bool, v: u8) {
        if let Some(f) = self.marker_form() {
            if spacing {
                f.spacing = v;
            } else {
                f.count = v;
            }
        }
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::midi_in::Msg;
    use crate::prefs;
    use os_model::ClipSource;

    #[test]
    fn sync_points() {
        // 4 beats at PPQ 96 from a Start marker at bar 65.
        let z = 64 * 384;
        assert_eq!(sync_point(z + 10, z, 384, false), z + 384);
        assert_eq!(sync_point(z + 10, z, 384, true), z, "within a 16th: at once");
        assert_eq!(sync_point(z + 30, z, 384, true), z + 384);
        assert_eq!(sync_point(z + 384, z, 384, false), z + 384);
        assert_eq!(position_offset(3, z + 96 * 2 + 48, z, 96, 96), 48, "1 beat: half-way into a 1-beat clip");
        assert_eq!(position_offset(6, z + 384 + 100, z, 384, 96), 100, "Auto: modulo the clip's length");
        assert_eq!(position_offset(0, z + 100, z, 384, 96), 0);
    }

    fn app() -> App {
        let mut app = App::new(None);
        let s = &mut app.state;
        s.session.project.get_mut().ppq = 96;
        let a = arr_mut(&mut s.session);
        // Two columns of 4 bars on track 0: pattern 1 (1 bar) in column 0, pattern 2 (2 bars) in column 1. After the
        // Start marker at bar 9, pattern 3 on track 0 and 1.
        a.clips = vec![
            Clip::new(0, 384, 0, ClipSource::Pattern(1)),
            Clip::new(1536, 768, 0, ClipSource::Pattern(2)),
            Clip::new(3072, 1536, 0, ClipSource::Pattern(3)),
            Clip::new(3072, 1536, 1, ClipSource::Pattern(3)),
        ];
        a.markers = vec![TimeMarker::new(0, ""), TimeMarker::new(1536, ""), TimeMarker { kind: TimeMarker::START, ..TimeMarker::new(3072, "Start") }];
        s.session.project.get_mut().performance = Some(true);
        app
    }

    #[test]
    fn dense_scene_refills_without_an_audio_gap_and_records_as_one_edit() {
        const RATE: u32 = 48_000;
        const START: u32 = 3072;
        const LEAD: u32 = AHEAD_BEATS * 96;
        let dir = std::env::temp_dir().join(format!("lemon-performance-window-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        let s = &mut app.state;
        s.set_song_mode(true);
        s.set_tempo(120.0);
        arr_mut(&mut s.session).clips.clear();
        for track in 0..8 {
            let path = dir.join(format!("Pad {track}.wav"));
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            os_engine::wav::write_f32_stereo(&mut file, RATE, &vec![0.04; RATE as usize * 2]).unwrap();
            std::io::Write::flush(&mut file).unwrap();
            let index = crate::playlist::add_audio_clip(s, &path.to_string_lossy(), track, 0).unwrap();
            let pad = &mut arr_mut(&mut s.session).clips[index];
            pad.window = Some((0.0, 62.5));
            pad.length = 12;
        }
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session).to_vec();
        let before_steps = app.state.session.history.done();
        app.state.session.rec.armed = true;
        app.state.session.transport.pretend_at(f64::from(START), true);
        app.record_tick();
        let begin = std::time::Instant::now();
        trigger_scene(&mut app.state, 0, Some(START), true, false).unwrap();
        let launch = begin.elapsed();
        let planned: usize = app.state.session.perform.live.values().map(|l| l.passes.len()).sum();
        assert_eq!(planned, (8 * LEAD / 12) as usize);
        let begin = std::time::Instant::now();
        let played = crate::rack::play_project(&app.state);
        let project = begin.elapsed();
        assert_eq!(played.arrangement().unwrap().clips.len(), planned + before.len());
        let begin = std::time::Instant::now();
        let mut library = os_engine::SampleLibrary::default();
        let mut engine = os_engine::Engine::new(&played, &mut library, RATE, os_engine::PlayMode::Song);
        engine.set_span(u64::from(START), u64::from(START + LEAD));
        let prepare = begin.elapsed();
        eprintln!("{planned} clips in {launch:?}, playback project {project:?}, engine {prepare:?}");
        for _ in 0..LEAD / 2 {
            assert!((engine.next_tick().unwrap().0[0] - 0.32).abs() < 0.001);
        }
        let refill_at = START + LEAD / 2;
        app.state.session.transport.pretend_at(f64::from(refill_at), true);
        app.record_tick();
        let live = &app.state.session.perform.live;
        let bounds = live.values().map(|l| (l.start(), l.until())).collect::<Vec<_>>();
        assert_eq!(bounds, vec![(refill_at - LEAD / 4, refill_at + LEAD); 8]);
        assert!(crate::rack::sync_playback(&mut app.state.session));
        let payload = app.state.session.transport.sent_for_tests().unwrap();
        let mut continued = os_engine::Engine::new(&payload, &mut library, RATE, os_engine::PlayMode::Song);
        continued.continue_from(&mut engine);
        let stop_at = START + LEAD + 24;
        for _ in refill_at..stop_at {
            assert!((continued.next_tick().unwrap().0[0] - 0.32).abs() < 0.001);
        }
        app.state.session.transport.pretend_at(f64::from(stop_at), true);
        app.act(crate::app::Action::Stop);
        app.record_tick();
        let after = clips(&app.state.session).to_vec();
        assert_eq!(app.state.session.history.done(), before_steps + 1);
        for track in 0..8 {
            let actual = after.iter().filter(|c| c.track == track && c.position >= START)
                .map(|c| (c.position, c.length, c.source)).collect::<Vec<_>>();
            let expected = (START..stop_at).step_by(12)
                .map(|tick| (tick, 12, before[usize::from(track)].source)).collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), before);
        assert!(clips(&app.state.session).iter().zip(&before).all(|(a, b)| a.id.0 == b.id.0));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), after);
        assert!(clips(&app.state.session).iter().zip(&after).all(|(a, b)| a.id.0 == b.id.0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn motion_refill_keeps_its_sequence_and_the_selected_loop() {
        const START: u32 = 3072;
        let mut app = app();
        let s = &mut app.state;
        s.set_song_mode(true);
        s.playlist.range = Some((START + 96, START + 2500));
        arr_mut(&mut s.session).tracks[0].perf = PerfSettings { motion: 5, trigger_sync: 3, tolerant: false, ..PerfSettings::default() };
        trigger(s, 0, Some(START), true, false).unwrap();
        for offset in [96, 768, 1536, 2304, 110] {
            app.state.session.transport.pretend_at(f64::from(START + offset), true);
            app.record_tick();
        }
        let live = &app.state.session.perform.live[&0];
        assert!(live.until() > START + AHEAD_BEATS * 96);
        let mut random = rng(START, 0);
        let (mut tick, mut col) = (START, 0);
        for pass in &live.passes {
            assert_eq!((pass.position, pass.source), (tick, ClipSource::Pattern(col as u16 + 1)));
            tick += [384, 768][col];
            col = step(5, col, &[0, 1], &mut random).unwrap();
        }
        assert_eq!(live.pass_at(START + 110).unwrap().source, ClipSource::Pattern(1));
        stop(&mut app.state, 0, Some(START + 110), false);
        assert_eq!(app.state.session.perform.live[&0].until(), START + 192);
        app.state.session.transport.pretend_at(f64::from(START + 2048), true);
        app.record_tick();
        assert_eq!(app.state.session.perform.live[&0].until(), START + 192);
    }

    #[test]
    fn manual_song_seek_replays_an_evicted_random_pad_without_rewriting_the_take() {
        const START: u32 = 3072;
        const PPQ: u32 = 96;
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-performance-seek-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        let target = START + 68 * PPQ + 11;
        let before_seek = START + 80 * PPQ + 10;
        let s = &mut app.state;
        s.set_song_mode(true);
        s.set_tempo(120.0);
        s.session.project.get_mut().auto_crossfades = Some(false);
        arr_mut(&mut s.session).clips.clear();
        for (index, (track, at, length, level)) in [(0, 0, 96, 0.1f32), (0, 1536, 192, 0.3),
            (1, target - 24, 96, 0.04), (0, before_seek + 12, 96, 0.05)].into_iter().enumerate()
        {
            let path = dir.join(format!("Clip {index}.wav"));
            let audio: Vec<_> = (0..RATE).flat_map(|i| [level + i as f32 / 1_000_000.0; 2]).collect();
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            os_engine::wav::write_f32_stereo(&mut file, RATE, &audio).unwrap();
            std::io::Write::flush(&mut file).unwrap();
            let i = crate::playlist::add_audio_clip(s, &path.to_string_lossy(), track, at).unwrap();
            let clip = &mut arr_mut(&mut s.session).clips[i];
            clip.length = length;
            clip.window = Some((0.0, f64::from(length) * 500.0 / f64::from(PPQ)));
        }
        arr_mut(&mut s.session).tracks[0].perf.motion = 5;
        crate::control_ui::settle_ids(s);
        let before = clips(&s.session).to_vec();
        let history = s.session.history.done();
        let position = |app: &mut App, at| {
            app.state.session.transport.pretend_at(f64::from(at), true);
            app.record_tick();
        };
        app.state.session.rec.armed = true;
        position(&mut app, START);
        trigger(&mut app.state, 0, Some(START), true, false).unwrap();
        for at in (START + 8 * PPQ..before_seek).step_by(8 * PPQ as usize) {
            position(&mut app, at);
        }
        position(&mut app, before_seek);
        assert!(app.state.session.perform.live[&0].start() > target, "the target was evicted");
        let generation = app.state.session.transport.generation_for_tests();
        app.set_song_pos(target, true);
        assert!(app.state.session.transport.generation_for_tests() > generation);

        let planned = &app.state.session.perform.live[&0];
        assert!(planned.passes.len() <= AHEAD_BEATS as usize + 1);
        let mut random = rng(START, 0);
        let (mut tick, mut col) = (START, 0);
        let mut seen = 0;
        for pass in &planned.passes {
            while tick + [96, 192][col] <= pass.position {
                tick += [96, 192][col];
                col = step(5, col, &[0, 1], &mut random).unwrap();
            }
            assert_eq!((pass.position, pass.source), (tick, before[col].source));
            seen += 1;
        }
        assert!(seen > 5);
        let first = planned.pass_at(target).unwrap();
        let level = if first.source == before[0].source { 0.1 } else { 0.3 };
        let expected = level + ((target + 1 - first.position) * 250) as f32 / 1_000_000.0;
        let expected = expected + 0.04 + 25.0 * 250.0 / 1_000_000.0;
        let project = crate::rack::play_project(&app.state);
        let mut engine = os_engine::Engine::new(&project, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
        engine.set_span(u64::from(target), u64::from(target + 16));
        // The first tick contains the engine's 5 ms fade-in when starting inside a clip.
        assert_eq!(engine.next_tick().unwrap().1, f64::from(target));
        let (audio, tick, _, _, _) = engine.next_tick().unwrap();
        assert_eq!(tick, f64::from(target + 1));
        assert!((audio[0] - expected).abs() < 0.0001, "sample {} at tick {tick}, expected {expected}", audio[0]);

        position(&mut app, target + 16);
        app.act(crate::app::Action::Stop);
        app.record_tick();
        let after = clips(&app.state.session).to_vec();
        assert_eq!(app.state.session.history.done(), history + 1);
        assert!(after.iter().any(|c| c.track == 0 && c.end() == before_seek));
        assert!(after.iter().filter(|c| c.track == 0 && c.position >= START && c.position < before_seek).all(|c| c.end() <= before_seek));
        assert!(before[2..].iter().all(|clip| after.iter().any(|audible| audible.id.0 == clip.id.0 && audible == clip)));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), after);
        assert!(clips(&app.state.session).iter().zip(&after).all(|(a, b)| a.id.0 == b.id.0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn quantized_back_jump_to_an_evicted_performance_pad() {
        use crate::device::sim;
        use std::time::{Duration, Instant};
        struct Restore(Option<sim::Config>);
        impl Drop for Restore {
            fn drop(&mut self) {
                sim::set(self.0);
            }
        }
        let _restore = Restore(sim::config());
        const RATE: u32 = 48_000;
        const START: u32 = 3072;
        const TARGET: u32 = START + 144;
        sim::set(Some(sim::Config { rate: RATE, block: 128 }));
        let dir = std::env::temp_dir().join(format!("lemon-performance-quantized-repro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        let s = &mut app.state;
        s.set_song_mode(true);
        s.set_tempo(480.0);
        s.session.project.get_mut().auto_crossfades = Some(false);
        arr_mut(&mut s.session).clips.clear();
        let clips_to_add = [
            (0, 0, 0.34f32), (0, TARGET - 24, 0.04), (1, START + 11 * 96, 0.06), (0, START + 10 * 96 + 12, 0.05),
        ];
        for (i, (track, at, level)) in clips_to_add.into_iter().enumerate() {
            let path = dir.join(format!("Clip {i}.wav"));
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            os_engine::wav::write_f32_stereo(&mut file, RATE, &vec![level; RATE as usize * 2]).unwrap();
            std::io::Write::flush(&mut file).unwrap();
            let i = crate::playlist::add_audio_clip(s, &path.to_string_lossy(), track, at).unwrap();
            let clip = &mut arr_mut(&mut s.session).clips[i];
            clip.length = 96;
            clip.window = Some((0.0, 125.0));
        }
        crate::control_ui::settle_ids(s);
        let before = clips(&s.session).to_vec();
        s.session.song_pos = START;
        s.session.rec.armed = true;
        trigger(s, 0, None, true, false).unwrap();
        app.start_playback();

        let step = |app: &mut App| {
            app.record_tick();
            crate::rack::sync_playback(&mut app.state.session);
            std::thread::sleep(Duration::from_millis(2));
            app.state.session.transport.tick()
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut now = 0.0;
        while now < f64::from(START + 9 * 96 + 10) && Instant::now() < deadline {
            now = step(&mut app);
        }
        assert!(app.state.session.perform.live[&0].start() > TARGET, "the target was evicted by the live Performance timer");
        app.record_tick();
        let generation = app.state.session.transport.generation_for_tests();
        let history = app.state.session.history.done();
        crate::playlist::run(&mut app, crate::playlist::Cmd::JumpQuantize(1));
        app.set_song_pos(TARGET, true);
        assert_eq!(app.state.session.transport.generation_for_tests(), generation);
        let mut landed = None;
        while Instant::now() < deadline {
            // The renderer runs on its own while the App has not observed the intervening audio.
            std::thread::sleep(Duration::from_millis(2));
            let observation = app.state.session.transport.tick();
            if observation < now && landed.is_none() {
                assert!((f64::from(TARGET)..f64::from(TARGET + 12)).contains(&observation), "destination cursor {observation}");
                landed = Some(observation);
            }
            if landed.is_some() && observation >= f64::from(TARGET + 40) {
                break;
            }
            now = observation;
        }
        assert!(landed.is_some(), "quantized jump must reach the destination");
        let mut audio = [0.0; 128];
        assert!(app.state.session.transport.tap(&mut audio) >= audio.len() as u64);
        let last = audio.iter().copied().sum::<f32>() / audio.len() as f32;
        app.record_tick();
        app.act(crate::app::Action::Stop);
        app.record_tick();
        assert_eq!(app.state.session.history.done(), history + 1);
        let after = clips(&app.state.session).to_vec();
        let recorded_end = after.iter().filter(|c| c.track == 0 && c.position >= START && c.source == before[0].source)
            .map(Clip::end).max();
        let expected_end = START + 10 * 96;
        println!("audible landing {landed:?}, destination sample mean {last:.6}, capture ended at {recorded_end:?}, expected transition tick {expected_end}");
        assert!((last - 0.34).abs() < 0.002, "the restored Performance pad should be audible");
        assert_eq!(recorded_end, Some(expected_end));
        let origin_span = START + 8 * 96;
        let recorded_origin_ticks: u32 = after.iter().filter(|c| c.track == 0 && c.source == before[0].source)
            .map(|c| c.end().min(expected_end).saturating_sub(c.position.max(origin_span))).sum();
        assert_eq!(recorded_origin_ticks, expected_end - origin_span);
        for clip in &before[2..] {
            assert!(after.iter().any(|c| c.id.0 == clip.id.0 && c == clip), "ordinary clips outside the performed span stay in place");
        }
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), before);
        assert!(clips(&app.state.session).iter().zip(&before).all(|(a, b)| a.id.0 == b.id.0));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), after);
        assert!(clips(&app.state.session).iter().zip(&after).all(|(a, b)| a.id.0 == b.id.0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// §3: the Performance mode MIDI channel's notes trigger slots; their release ends Hold & stop.
    #[test]
    fn midi_notes_trigger_slots() {
        let mut app = app();
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 6);
        let note = |key, down| if down { Msg::On { ch: 5, key, vel: 100 } } else { Msg::Off { ch: 5, key, vel: 64 } };
        app.midi_notes(vec![note(1, true), note(1, false)]);
        let l = &app.state.session.perform.live[&0];
        assert_eq!((l.column, l.armed), (1, true), "note 1: track 1, column 2, armed while stopped");
        app.midi_notes(vec![note(12, true), note(120, true)]);
        assert!(!app.state.session.perform.live.contains_key(&1), "track 2 has no clips in the zone");
        arr_mut(&mut app.state.session).tracks[0].perf.press = 1;
        app.midi_notes(vec![note(0, true)]);
        assert_eq!(app.state.session.perform.live[&0].column, 0);
        app.midi_notes(vec![note(1, false)]);
        assert!(app.state.session.perform.live.contains_key(&0), "another key's release");
        app.midi_notes(vec![note(0, false)]);
        assert!(!app.state.session.perform.live.contains_key(&0), "Hold & stop: the release stops it");

        // Scrolling: one column right, then note 0 is column 2.
        assert_eq!(grid_area(&app.state), Some((0, 10, 0, 3072)));
        app.midi_notes(vec![note(123, true), note(123, false)]);
        assert_eq!(app.state.message.as_deref(), Some("Performance MIDI grid: tracks 1–10, columns 2–13"));
        assert_eq!(grid_area(&app.state), Some((0, 10, 1536, 3072)));
        app.midi_notes(vec![note(123, true), note(0, true)]);
        assert_eq!(app.state.session.perform.origin, (0, 1), "the last column is the furthest");
        assert_eq!(app.state.session.perform.live[&0].column, 1);
        app.midi_notes(vec![note(124, true), note(121, true), note(120, true), note(120, true), note(122, true)]);
        assert_eq!((app.state.session.perform.origin, app.state.session.perform.paging), ((0, 0), true));
        app.midi_notes(vec![note(121, true)]);
        assert_eq!(app.state.session.perform.origin, (10, 0), "a page down");
        app.state.session.perform = Perform::default();

        // Notes 125 / 126 held: a note triggers its column's scene.
        arr_mut(&mut app.state.session).tracks[0].perf.press = 0;
        arr_mut(&mut app.state.session).clips.push(Clip::new(0, 384, 2, ClipSource::Pattern(1)));
        app.midi_notes(vec![note(125, true), note(12, true)]);
        assert_eq!(app.state.message.as_deref(), Some("Scene 1: 2 tracks"));
        assert!(app.state.session.perform.live.contains_key(&2));
        app.midi_notes(vec![note(125, false), note(1, true)]);
        assert_eq!(app.state.session.perform.live[&0].column, 1, "released: a note is its slot again");
        assert!(app.state.session.perform.live.contains_key(&2));
        app.midi_notes(vec![note(126, true), note(1, true), note(126, false)]);
        assert!(app.state.session.perform.live.contains_key(&2), "+Scene keeps the other tracks");
        assert_eq!(app.state.session.perform.scene, None);
        app.state.session.perform = Perform::default();
        app.state.session.project.get_mut().performance = Some(false);
        app.midi_notes(vec![note(0, true)]);
        assert!(app.state.session.perform.live.is_empty(), "off: nothing is triggered");
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 0);
    }

    #[test]
    fn performance_midi_releases_the_tracks_it_launched_after_scroll_and_scene() {
        const RATE: u32 = 48_000;
        const START: u32 = 3072;
        let dir = std::env::temp_dir().join(format!("lemon-performing-midi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 6);
        let note = |key, down| if down { Msg::On { ch: 5, key, vel: 100 } } else { Msg::Off { ch: 5, key, vel: 64 } };
        let s = &mut app.state;
        s.set_song_mode(true);
        s.set_tempo(120.0);
        arr_mut(&mut s.session).clips.clear();
        for (row, value) in [(0, 0.2), (1, 0.4)] {
            let path = dir.join(format!("Pad {row}.wav"));
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            os_engine::wav::write_f32_stereo(&mut file, RATE, &vec![value; RATE as usize * 2]).unwrap();
            std::io::Write::flush(&mut file).unwrap();
            crate::playlist::add_audio_clip(s, &path.to_string_lossy(), row, 0).unwrap();
            arr_mut(&mut s.session).tracks[usize::from(row)].perf = PerfSettings {
                press: 1, motion: PerfSettings::ONE_SHOT, trigger_sync: 3, tolerant: false, ..PerfSettings::default()
            };
        }
        s.playlist.sel = vec![0, 1];
        let before = clips(&s.session).to_vec();
        let history = s.session.history.newest_done().map(str::to_owned);
        let render = |app: &App, tick: u32| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state), &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(u64::from(START), u64::from(tick + 1));
            for _ in START..tick {
                engine.next_tick().unwrap();
            }
            let (audio, rendered, ..) = engine.next_tick().unwrap();
            assert_eq!(rendered, f64::from(tick));
            audio[0]
        };

        app.state.session.transport.pretend_at(f64::from(START + 24), true);
        app.midi_notes(vec![note(0, true), note(12, true)]);
        let launch = START + 96;
        assert_eq!(app.state.session.perform.live.len(), 2);
        assert!(app.state.session.perform.live.values().all(|l| l.start() == launch));
        let both = render(&app, launch + 16);
        assert!((both - 0.6).abs() < 0.002, "both pads sound after their beat sync: {both}");
        let release = launch + 32;
        app.state.session.transport.pretend_at(f64::from(release), true);
        app.midi_notes(vec![note(121, true), note(0, false)]);
        assert_eq!(app.state.session.perform.origin, (1, 0));
        assert!(!app.state.session.perform.live.contains_key(&0), "releasing key 0 stops the track it launched before scrolling");
        assert!((render(&app, release + 8) - 0.4).abs() < 0.002, "the other held key keeps playing");
        app.midi_notes(vec![note(125, true), note(12, false)]);
        assert_eq!(app.state.session.perform.scene, Some(false));
        assert!(app.state.session.perform.live.is_empty(), "a scene modifier doesn't swallow a held slot's release");
        assert_eq!(render(&app, release + 8), 0.0);
        // A scene on the same tracks replaces the old launches on their own sync points.
        app.midi_notes(vec![note(125, false), note(120, true), note(0, true), note(126, true), note(24, true), note(126, false)]);
        app.midi_notes(vec![note(0, false)]);
        assert!((render(&app, launch + 96 + 16) - 0.6).abs() < 0.002, "the prior key's release leaves the newer scene intact");
        assert_eq!(app.state.playlist.sel, [0, 1]);
        assert_eq!(app.state.session.history.newest_done(), history.as_deref());
        assert_eq!(clips(&app.state.session), before);
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn progress_follows_the_pass() {
        let mut app = app();
        let s = &mut app.state;
        trigger(s, 0, Some(3102), false, false);
        assert_eq!(progress(s, 3200), vec![], "not started yet");
        assert_eq!(progress(s, 3456 + 96), vec![(0, 0.25)]);
        assert_eq!(progress(s, 3840 + 288), vec![(0, 0.75)], "the second pass");
        // Position sync 1 beat: the first pass starts 10 ticks into the clip.
        arr_mut(&mut s.session).tracks[0].perf.position_sync = 3;
        trigger(s, 1, Some(3082), true, false);
        assert_eq!(progress(s, 3082), vec![(1, 10.0 / 768.0)]);
    }

    /// §3a: a Scene triggers its column on every track with clips there and stops the rest; a +Scene keeps them.
    #[test]
    fn scenes_trigger_columns() {
        let mut app = app();
        let s = &mut app.state;
        arr_mut(&mut s.session).clips.push(Clip::new(0, 384, 2, ClipSource::Pattern(1)));
        trigger(s, 1, None, false, false);
        assert_eq!(trigger_scene(s, 0, None, false, false).as_deref(), Some("Scene 1: 2 tracks"));
        let cols = |s: &State| s.session.perform.live.iter().map(|(&t, l)| (t, l.column)).collect::<Vec<_>>();
        assert_eq!(cols(s), vec![(0, 0), (2, 0)]);
        assert_eq!(trigger_scene(s, 1, None, false, true).as_deref(), Some("+Scene 2: 1 track"));
        assert_eq!(cols(s), vec![(0, 1), (2, 0)], "+Scene: track 3 plays on");
        trigger_scene(s, 0, None, false, false);
        trigger_scene(s, 1, None, false, false);
        assert_eq!(cols(s), vec![(0, 1)], "Scene: track 3 stops");
        assert_eq!(trigger_scene(s, 5, None, false, false), None, "no clips there");
        // Playing, the tracks left out stop at their sync point.
        trigger_scene(s, 0, Some(3100), true, false);
        assert_eq!(track_progress(s, 3100 + 96), vec![(0, 0.25), (2, 0.25)]);
    }

    /// §3a: Ctrl+click makes a clip group's clips a scene, else a track group's column, else the whole column.
    #[test]
    fn group_scenes() {
        let mut app = app();
        let s = &mut app.state;
        let a = arr_mut(&mut s.session);
        a.clips.push(Clip::new(0, 384, 2, ClipSource::Pattern(1)));
        a.clips.push(Clip::new(0, 384, 3, ClipSource::Pattern(1)));
        a.tracks[3].grouped = true;
        assert_eq!(scene_of(s, 0).map(|x| x.0), Some(vec![(0, 0), (2, 0), (3, 0)]), "track 1 is in no group");
        assert_eq!(scene_of(s, 5).map(|x| x.0), Some(vec![(2, 0), (3, 0)]), "track 4 is grouped under track 3");
        assert_eq!(scene_of(s, 4).map(|x| x.0), Some(vec![(2, 0), (3, 0)]), "track 3 leads the group");
        assert_eq!(trigger_clip_scene(s, 4, None, false, false).as_deref(), Some("Scene 1 (Track 3): 2 tracks"));
        let cols = |s: &State| s.session.perform.live.iter().map(|(&t, l)| (t, l.column)).collect::<Vec<_>>();
        assert_eq!(cols(s), vec![(2, 0), (3, 0)]);
        // A clip group: each grouped clip's slot.
        arr_mut(&mut s.session).clips[1].set_group(5);
        arr_mut(&mut s.session).clips[4].set_group(5);
        assert_eq!(trigger_clip_scene(s, 1, None, false, false).as_deref(), Some("Scene (clip group 5): 2 tracks"));
        assert_eq!(cols(s), vec![(0, 1), (2, 0)], "track 4 is not in it and stops");
        assert_eq!(trigger_clip_scene(s, 4, None, false, true).as_deref(), Some("+Scene (clip group 5): 2 tracks"));
        assert_eq!(scene_of(s, 2), None, "not in the zone");
    }

    /// §3: note 127 held: triggers sync to the global snap in place of the track's Trigger sync.
    #[test]
    fn global_snap_note() {
        let mut app = app();
        let s = &mut app.state;
        let z = 3072;
        s.global_snap.now = crate::playlist::Snap::Beat;
        midi_note(s, 0, 100, true, Some(z + 30));
        assert_eq!(s.session.perform.live[&0].passes.iter().find(|c| c.position > z + 30).map(|c| c.position), Some(z + 384), "the track's 4 beats");
        midi_note(s, 127, 100, true, None);
        assert!(s.session.perform.snap);
        midi_note(s, 1, 100, true, Some(z + 30));
        let l = &s.session.perform.live[&0];
        assert_eq!((l.column, l.passes.iter().find(|c| c.position > z + 30).map(|c| c.position)), (1, Some(z + 96)), "a beat");
        s.global_snap.now = crate::playlist::Snap::None;
        midi_note(s, 0, 100, true, Some(z + 30));
        assert_eq!(s.session.perform.live[&0].passes.iter().find(|c| c.position >= z + 30).map(|c| c.position), Some(z + 30), "(none): at once");
        midi_note(s, 127, 100, false, None);
        assert!(!s.session.perform.snap);
    }

    /// §3b: with Record armed, a stop writes what the launched tracks played as clips after the Start marker.
    #[test]
    fn recording_a_performance() {
        let mut app = app();
        let s = &mut app.state;
        let z = 3072;
        trigger(s, 0, Some(z + 128), true, false);
        assert_eq!(record(&mut s.session, z + 128 + 900), 3);
        let mut on0: Vec<(u32, u32)> = clips(&s.session).iter().filter(|c| c.track == 0 && c.position >= z).map(|c| (c.position, c.length)).collect();
        on0.sort_unstable();
        assert_eq!(on0, [(z, 128), (z + 128, 384), (z + 512, 384), (z + 896, 132), (z + 1028, 508)], "the original clip survives on both sides");
        assert_eq!(clips(&s.session).iter().filter(|c| c.track == 1).count(), 1, "track 2 is left alone");
        assert!(s.session.perform.live.is_empty());
        assert_eq!(s.session.history.newest_done(), Some(crate::record::RECORDED));
        assert_eq!(record(&mut s.session, z + 2000), 0, "nothing launched");
        // A stretch over a clip that starts in it: the clip goes.
        trigger(s, 0, Some(z), true, false);
        assert_eq!(record(&mut s.session, z + 384), 1);
        let mut on0: Vec<(u32, u32)> = clips(&s.session).iter().filter(|c| c.track == 0 && c.position >= z).map(|c| (c.position, c.length)).collect();
        on0.sort_unstable();
        assert_eq!(on0, [(z, 384), (z + 384, 128), (z + 512, 384), (z + 896, 132), (z + 1028, 508)]);
    }

    #[test]
    fn performance_recording_keeps_released_pads_through_quantized_stop() {
        const START: u32 = 3072;
        let mut app = app();
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 6);
        let note = |key, down| if down { Msg::On { ch: 5, key, vel: 100 } } else { Msg::Off { ch: 5, key, vel: 64 } };
        app.state.set_song_mode(true);
        arr_mut(&mut app.state.session).tracks[0].perf = PerfSettings { press: 1, trigger_sync: 3, tolerant: false, ..PerfSettings::default() };
        crate::control_ui::settle_ids(&mut app.state);
        app.state.playlist.sel = vec![0, 2];
        let before = clips(&app.state.session).to_vec();
        let before_steps = app.state.session.history.done();
        let position = |app: &mut App, at| {
            app.state.session.transport.pretend_at(f64::from(START + at), true);
            app.record_tick();
        };
        app.state.session.rec.armed = true;
        position(&mut app, 32);
        app.midi_notes(vec![note(0, true)]);
        position(&mut app, 120);
        app.midi_notes(vec![note(0, false)]);
        position(&mut app, 147);
        app.midi_notes(vec![note(0, true)]);
        position(&mut app, 232);
        app.midi_notes(vec![note(0, false)]);
        position(&mut app, 250);
        app.midi_notes(vec![note(1, true)]);
        position(&mut app, 317);
        crate::playlist::press_header(&mut app, 0, false, (0.0, 0.0));
        assert_eq!(app.state.session.perform.live[&0].until(), START + 384);
        app.state.session.transport.pretend_at(f64::from(START + 408), true);
        app.act(crate::app::Action::Stop);
        app.record_tick();
        let after = clips(&app.state.session).to_vec();
        let mut played: Vec<_> = after.iter().filter(|c| c.track == 0 && c.position >= START)
            .map(|c| (c.position - START, c.length, c.source, c.window)).collect();
        played.sort_by_key(|c| c.0);
        assert_eq!(played.iter().map(|&(at, len, src, _)| (at, len, src)).collect::<Vec<_>>(), [
            (0, 96, ClipSource::Pattern(3)), (96, 24, ClipSource::Pattern(1)),
            (120, 72, ClipSource::Pattern(3)), (192, 40, ClipSource::Pattern(1)),
            (232, 56, ClipSource::Pattern(3)), (288, 96, ClipSource::Pattern(2)),
            (384, 1152, ClipSource::Pattern(3)),
        ]);
        assert_eq!(played[2].3, Some((120.0, 192.0)));
        assert_eq!(played[6].3, Some((384.0, 1536.0)));
        assert_eq!(app.state.session.history.done(), before_steps + 1);
        assert_eq!(app.state.playlist.sel.iter().map(|&i| after[i].id.0).collect::<Vec<_>>(), [before[0].id.0, before[2].id.0]);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), after);
        assert!(clips(&app.state.session).iter().zip(&after).all(|(a, b)| a.id.0 == b.id.0));
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 0);
    }

    #[test]
    fn performance_recording_wrap_keeps_audio_offsets_and_protected_takes() {
        const RATE: u32 = 48_000;
        const START: u32 = 3072;
        let dir = std::env::temp_dir().join(format!("lemon-performing-recording-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Recorded")).unwrap();
        let mut app = app();
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 6);
        let note = |key, down| if down { Msg::On { ch: 5, key, vel: 100 } } else { Msg::Off { ch: 5, key, vel: 64 } };
        let s = &mut app.state;
        s.set_song_mode(true);
        s.set_tempo(120.0);
        s.session.project.get_mut().auto_crossfades = Some(false);
        arr_mut(&mut s.session).clips.clear();
        let feeds = [("Pad A.wav", 0.10, 0, 0), ("Pad B.wav", 0.40, 0, 1536),
            ("Recorded/Previous.wav", 0.05, 0, START + 112), ("Ordinary.wav", 0.03, 1, START + 220)];
        for (file, base, row, at) in feeds {
            let path = dir.join(file);
            let frames: Vec<_> = (0..RATE).flat_map(|i| [base + i as f32 / 240_000.0; 2]).collect();
            let mut writer = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            os_engine::wav::write_f32_stereo(&mut writer, RATE, &frames).unwrap();
            std::io::Write::flush(&mut writer).unwrap();
            crate::playlist::add_audio_clip(s, &path.to_string_lossy(), row, at).unwrap();
        }
        arr_mut(&mut s.session).tracks[0].perf = PerfSettings { press: 1, trigger_sync: 0, ..PerfSettings::default() };
        if !crate::record::Opt::Loop.on(&s.session.settings) {
            crate::record::Opt::Loop.toggle(&s.session.settings);
        }
        s.playlist.range = Some((START + 100, START + 300));
        s.session.rec.armed = true;
        let before = clips(&s.session).to_vec();
        let position = |app: &mut App, at| {
            app.state.session.transport.pretend_at(f64::from(START + at), true);
            app.record_tick();
        };
        position(&mut app, 60);
        app.midi_notes(vec![note(0, true)]);
        position(&mut app, 110);
        app.state.session.transport.pretend_loop_wraps(1);
        position(&mut app, 115);
        position(&mut app, 120);
        app.midi_notes(vec![note(0, false)]);
        position(&mut app, 140);
        app.midi_notes(vec![note(1, true)]);
        position(&mut app, 170);
        app.midi_notes(vec![note(1, false)]);
        app.act(crate::app::Action::Stop);
        app.record_tick();

        let after = clips(&app.state.session);
        assert_eq!(&after[..before.len()], &before);
        assert!(after.iter().zip(&before).all(|(a, b)| a.id.0 == b.id.0));
        let made = &after[before.len()..];
        assert_eq!(made.iter().map(|c| (c.position - START, c.length, c.track, c.source)).collect::<Vec<_>>(),
            [(60, 80, 2, before[0].source), (140, 30, 2, before[1].source), (170, 82, 2, before[0].source), (252, 48, 2, before[0].source)]);
        let mut project = crate::rack::play_project(&app.state);
        for clip in &mut project.arrangement_mut().unwrap().clips {
            if clip.track != 2 {
                clip.muted = true;
            }
        }
        let mut engine = os_engine::Engine::new(&project, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
        engine.set_span(u64::from(START), u64::from(START + 310));
        let audio = engine.render_all(256);
        for (at, offset, base) in [(110, 50, 0.10), (151, 11, 0.40), (180, 120, 0.10), (290, 38, 0.10)] {
            let expected = base + (offset * 250) as f32 / 240_000.0;
            assert!((audio[at * 500] - expected).abs() < 0.0001, "sample offset at tick {at}");
        }
        assert_eq!(audio[303 * 500], 0.0);
        let after = after.to_vec();
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&app.state.session), after);
        prefs::set_number(&prefs::PERFORMANCE_CHANNEL, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// §3a: a MIDI note's velocity picks the slot's sub-clip; the mouse goes round robin; Motion plays no sub-clips.
    #[test]
    fn sub_clips() {
        let mut app = app();
        let s = &mut app.state;
        let z = 3072;
        // Column 0 of track 1 holds three clips: patterns 1, 4 and 5.
        arr_mut(&mut s.session).clips.push(Clip::new(384, 384, 0, ClipSource::Pattern(4)));
        arr_mut(&mut s.session).clips.push(Clip::new(768, 384, 0, ClipSource::Pattern(5)));
        let src = |s: &State| s.session.perform.live[&0].passes[0].source;
        for (vel, pat) in [(1, 1), (43, 1), (44, 4), (85, 4), (86, 5), (127, 5)] {
            midi_note(s, 0, vel, true, Some(z));
            assert_eq!(src(s), ClipSource::Pattern(pat), "velocity {vel}");
        }
        trigger(s, 0, Some(z), true, false);
        assert_eq!(src(s), ClipSource::Pattern(1), "the mouse goes on from the last one picked");
        trigger(s, 0, Some(z), true, false);
        assert_eq!(src(s), ClipSource::Pattern(4));
        s.playlist.perf_velocity_subclips = false;
        midi_note(s, 0, 127, true, Some(z));
        assert_eq!(src(s), ClipSource::Pattern(5), "off: round robin");
        // March & wrap: each column's first clip, never a sub-clip.
        arr_mut(&mut s.session).tracks[0].perf.motion = 2;
        midi_note(s, 0, 127, true, Some(z));
        let pats: Vec<ClipSource> = s.session.perform.live[&0].passes.iter().take(3).map(|c| c.source).collect();
        assert_eq!(pats, vec![ClipSource::Pattern(1), ClipSource::Pattern(2), ClipSource::Pattern(1)]);
    }

    /// §3: the typing keyboard's Performance mode layout, key by key.
    #[test]
    fn typing_layout() {
        use crate::keys::KeyCode::*;
        let rows = [
            ([Digit1, Digit2, Digit3, Digit4, Digit5], 0),
            ([KeyQ, KeyW, KeyE, KeyR, KeyT], 12),
            ([KeyA, KeyS, KeyD, KeyF, KeyG], 24),
            ([KeyZ, KeyX, KeyC, KeyV, KeyB], 36),
            ([Digit6, Digit7, Digit8, Digit9, Digit0], 48),
            ([KeyY, KeyU, KeyI, KeyO, KeyP], 60),
            ([KeyH, KeyJ, KeyK, KeyL, Semicolon], 72),
            ([KeyN, KeyM, Comma, Period, Slash], 84),
        ];
        for (keys, first) in rows {
            for (c, k) in keys.into_iter().enumerate() {
                assert_eq!(typing_note(k), Some(first + c as u8), "{k:?}");
            }
        }
        for k in [Minus, Equal, BracketLeft, BracketRight, Quote, Backslash, Space, Tab] {
            assert_eq!(typing_note(k), None, "{k:?}");
        }
    }

    /// §3: in Performance mode the typing keyboard's keys launch slots through the MIDI notes' path, following the
    /// grid's scroll, and play no note.
    #[test]
    fn typing_keys_launch_slots() {
        use crate::keys::KeyCode::*;
        let mut app = app();
        assert!(app.typing_on());
        assert!(app.typing_key(Digit2, true, false, false));
        let l = &app.state.session.perform.live[&0];
        assert_eq!((l.column, l.armed), (1, true), "2: track 1, column 2, armed while stopped");
        assert!(app.typing_held.is_empty(), "no note played");
        assert!(app.typing_key(Digit2, true, false, false), "auto-repeat");
        assert!(app.typing_key(Digit2, false, false, false));
        assert!(app.typing_key(KeyQ, true, false, false) && app.typing_key(KeyQ, false, false, false));
        assert!(!app.state.session.perform.live.contains_key(&1), "Q: track 2, which has no clips in the zone");
        assert!(app.typing_key(BracketLeft, true, false, false), "a note key outside the layout does nothing");
        assert!(app.typing_held.is_empty());
        // Hold & stop: the key's release stops it; the grid scrolled one column right, 1 is column 2.
        arr_mut(&mut app.state.session).tracks[0].perf.press = 1;
        app.state.session.perform = Perform::default();
        app.state.session.perform.origin = (0, 1);
        assert!(app.typing_key(Digit1, true, false, false));
        assert_eq!(app.state.session.perform.live[&0].column, 1);
        app.typing_release_all();
        assert!(!app.state.session.perform.live.contains_key(&0), "focus lost: the key is released");
        // Out of Performance mode the keys are the piano layout's again.
        app.state.session.project.get_mut().performance = Some(false);
        assert!(!app.typing_key(Digit1, true, false, false), "1 is no note key there");
        assert!(app.typing_key(KeyQ, true, false, false));
        assert_eq!(app.typing_held.len(), usize::from(!app.state.session.project.channels.is_empty()));
        app.typing_release_all();
    }

    #[test]
    fn zone_and_columns() {
        let mut app = app();
        let s = &mut app.state;
        assert_eq!((zone(s), columns(s)), (Some(3072), vec![0, 1536]));
        assert_eq!((slot_of(&s, 0), slot_of(&s, 1), slot_of(&s, 2)), (Some((0, 0)), Some((0, 1)), None));
        // Without markers, every bar is a column.
        arr_mut(&mut s.session).markers.retain(|m| m.kind == TimeMarker::START);
        assert_eq!(columns(s).len(), 8);
        s.session.project.get_mut().performance = Some(false);
        assert_eq!((zone(s), slot_of(&s, 0)), (None, None));
    }

    #[test]
    fn a_trigger_loops_the_clip_on_its_track() {
        let mut app = app();
        let s = &mut app.state;
        // Trigger sync 4 beats: a click at 3072 + 30 starts at the next bar (past Tolerant's 24 ticks).
        let hint = trigger(s, 0, Some(3102), false, false).unwrap();
        assert!(hint.contains("Retrigger"), "{hint}");
        let l = &s.session.perform.live[&0];
        assert_eq!((l.start(), l.passes[1].position, l.passes.len() as u32), (3456, 3840, AHEAD_BEATS / 4));
        let mut p = s.session.project.clone();
        apply(&s.session, &mut p);
        let a = p.arrangement().unwrap();
        assert!(a.clips.iter().filter(|c| c.position < 3072).all(|c| c.muted), "the zone is silent");
        // Track 0's own clip plays until the launched one starts; track 1's is untouched.
        let own = a.clips.iter().find(|c| c.track == 0 && c.position == 3072).unwrap();
        assert_eq!((own.length, own.muted, own.window), (384, false, Some((0.0, 384.0))));
        assert!(a.clips.iter().any(|c| c.track == 1 && c.position == 3072 && c.length == 1536 && !c.muted));
        assert!(a.clips.iter().any(|c| c.track == 0 && c.position == 3456 && c.source == ClipSource::Pattern(1) && !c.muted));

        // Alt: at once; Position sync 1 beat starts 10 ticks in.
        arr_mut(&mut s.session).tracks[0].perf.position_sync = 3;
        trigger(s, 1, Some(3082), true, false);
        let l = &s.session.perform.live[&0];
        assert_eq!((l.passes[0].position, l.passes[0].length, l.passes[0].window), (3082, 758, Some((10.0, 768.0))));
        assert_eq!((l.passes[1].position, l.passes[1].length), (3840, 768));

        // A right click stops it at the next sync point (4 beats); Alt at once.
        assert!(stop(s, 0, Some(3100), false));
        assert_eq!(s.session.perform.live[&0].until(), 3456);
        assert!(stop(s, 0, Some(3100), true));
        assert!(!s.session.perform.live.contains_key(&0));
    }

    #[test]
    fn motion_and_press() {
        let mut app = app();
        let s = &mut app.state;
        // March & wrap: column 0, column 1, column 0, ...
        arr_mut(&mut s.session).tracks[0].perf = PerfSettings { motion: 2, trigger_sync: 0, ..PerfSettings::default() };
        trigger(s, 0, Some(3072), false, false);
        let l = &s.session.perform.live[&0];
        let srcs: Vec<ClipSource> = l.passes.iter().take(3).map(|c| c.source).collect();
        assert_eq!(srcs, [1, 2, 1].map(ClipSource::Pattern));
        assert_eq!(l.passes[1].position, 3072 + 384);
        // One shot: one pass.
        arr_mut(&mut s.session).tracks[0].perf.motion = 1;
        trigger(s, 1, Some(3072), false, false);
        assert_eq!(s.session.perform.live[&0].passes.len(), 1);
        // March & stop from the last column: one pass.
        arr_mut(&mut s.session).tracks[0].perf.motion = 4;
        trigger(s, 1, Some(3072), false, false);
        assert_eq!(s.session.perform.live[&0].passes.len(), 1);
        // Latch: pressing the playing slot again stops it.
        arr_mut(&mut s.session).tracks[0].perf = PerfSettings { press: 3, trigger_sync: 0, ..PerfSettings::default() };
        trigger(s, 0, Some(3072), false, false);
        trigger(s, 0, Some(3100), false, false);
        assert!(!s.session.perform.live.contains_key(&0));
        // Hold & stop: the release stops it.
        arr_mut(&mut s.session).tracks[0].perf.press = 1;
        trigger(s, 0, Some(3072), false, false);
        assert_eq!(s.session.perform.held, Some(0));
        release(s, Some(3200));
        assert!(!s.session.perform.live.contains_key(&0));
        // Queue: waits for the pass playing to end.
        arr_mut(&mut s.session).tracks[0].perf = PerfSettings { trigger_sync: 0, ..PerfSettings::default() };
        trigger(s, 0, Some(3072), false, false);
        trigger(s, 1, Some(3100), false, true);
        let l = &s.session.perform.live[&0];
        assert_eq!((l.passes[0].source, l.passes[0].length, l.passes[1].source, l.passes[1].position), (ClipSource::Pattern(1), 384, ClipSource::Pattern(2), 3456));
    }

    /// The ▸ menu's entries and a track's Performance settings ▸ (§1, §4); what plays goes through `play_project`.
    #[test]
    fn menus_and_settings() {
        use crate::playlist::{run, Cmd, Mark};
        let mut app = app();
        let pop = crate::playlist::options_menu(&app.state, 0.0, 0.0);
        let item = pop.items.iter().find(|i| i.label == "Performance mode").unwrap();
        assert!(item.key == "Ctrl+P" && matches!(item.mark, Mark::Check(true)));
        assert!(pop.items.iter().any(|i| i.label == "Prepare for performance mode"));
        let menu = crate::playlist::track_menu(&app.state, 2, 0.0, 0.0);
        let sub = &menu.items.iter().find(|i| i.label == "Performance settings").unwrap().children;
        let heads: Vec<&str> = sub.iter().filter(|i| i.head).map(|i| i.label.as_ref()).collect();
        assert_eq!(heads, ["Press", "Motion", "Trigger sync", "Position sync"]);
        assert_eq!(sub.iter().filter(|i| i.col).count(), 3, "four columns");
        assert!(sub.iter().any(|i| i.label == "4 beats" && matches!(i.mark, Mark::Radio(true))));
        assert!(sub.iter().any(|i| i.label == "Tolerant" && matches!(i.mark, Mark::Check(true))));
        run(&mut app, Cmd::PerfSet(2, 1, 5));
        run(&mut app, Cmd::PerfSet(2, 5, 0));
        let p = track_info(&app.state.session, 2).unwrap().perf;
        assert_eq!((p.motion, p.tolerant), (5, false));

        // play_project: the zone is silent; a launched clip plays.
        trigger(&mut app.state, 0, Some(3072), true, false);
        let played = crate::rack::play_project(&app.state);
        let a = played.arrangement().unwrap();
        assert!(a.clips.iter().filter(|c| c.position < 3072).all(|c| c.muted));
        assert!(a.clips.iter().any(|c| c.position == 3072 && c.track == 0 && c.source == ClipSource::Pattern(1) && !c.muted));
        assert!(a.clips.windows(2).all(|w| w[0].position <= w[1].position), "kept in position order");
    }

    #[test]
    fn stopped_triggers_start_with_playback() {
        let mut app = app();
        let s = &mut app.state;
        s.session.song_pos = 3072;
        trigger(s, 0, None, false, false);
        assert!(s.session.perform.live[&0].armed);
        starting(&mut s.session);
        assert_eq!(s.session.perform.live[&0].start(), 3072);
        starting(&mut s.session);
        assert!(s.session.perform.live.is_empty(), "a second start: what played is over");
    }

    #[test]
    fn prepare_and_toggle() {
        let mut app = App::new(None);
        let s = &mut app.state;
        s.session.project.get_mut().ppq = 96;
        let msg = prepare_with(s, MarkerForm::default());
        assert!(msg.contains("bar 66"), "{msg}");
        let m = markers(&s.session);
        assert_eq!(m.len(), 17);
        assert_eq!((m[1].position, m[15].position, m[16].kind, m[16].position), (1536, 23040, TimeMarker::START, 24960));
        assert_eq!((s.session.project.performance, s.song_mode(), s.session.song_pos), (Some(true), true, 24960));
        assert_eq!(columns(s).len(), 16);
        assert_eq!(toggle(s), "Performance mode: off");
        assert_eq!(zone(s), None);
        s.set_song_mode(false);
        assert_eq!(toggle(s), "Performance mode: on");
        assert!(s.song_mode());
    }

    #[test]
    fn mixed_meter_performance_uses_bar_columns_to_launch_and_record() {
        let mut app = app();
        let s = &mut app.state;
        s.session.project.get_mut().bar = Some((7, 2));
        let change = TimeMarker { kind: TimeMarker::SIGNATURE, numerator: 5, denominator: 8, ..TimeMarker::new(760, "5/8") };
        let start = TimeMarker { kind: TimeMarker::START, ..TimeMarker::new(1720, "Start") };
        let a = arr_mut(&mut s.session);
        a.markers = vec![change.clone(), start];
        a.clips = vec![Clip::new(1000, 96, 0, ClipSource::Pattern(1))];
        a.tracks[0].perf.motion = PerfSettings::ONE_SHOT;

        assert_eq!(columns(s), [0, 336, 672, 760, 1000, 1240, 1480]);
        assert_eq!(prepare_with(s, MarkerForm { count: 3, spacing: 2 }), "Prepared for performance mode: 3 columns, Start marker at bar 8");
        assert_eq!(zone(s), Some(1720));
        assert_eq!(columns(s), [0, 672, 1000]);
        assert!(markers(&s.session).iter().any(|m| m == &change));

        assert!(midi_note(s, 2, 100, true, Some(1720)).is_some());
        let pass = s.session.perform.live[&0].passes[0];
        assert_eq!((pass.position, pass.length, pass.source), (1720, 96, ClipSource::Pattern(1)));
        let project = crate::rack::play_project(s);
        let audible = project.arrangement().unwrap().clips.iter().filter(|c| !c.muted).collect::<Vec<_>>();
        assert_eq!(audible, [&pass]);
        assert_eq!(record(&mut s.session, 1816), 1);
        assert_eq!((clips(&s.session)[1].position, clips(&s.session)[1].length), (1720, 96));
        assert_eq!(crate::history_ui::undo(s).as_deref(), Some(crate::record::RECORDED));
        assert_eq!(clips(&s.session).len(), 1);
    }

    /// §1: Prepare asks first, then Marker settings sets the count and spacing; Cancel leaves the project alone.
    #[test]
    fn prepare_asks_and_takes_marker_settings() {
        use crate::dialog::{Body, DHit};
        let mut app = App::new(None);
        app.state.session.project.get_mut().ppq = 96;
        crate::playlist::run(&mut app, crate::playlist::Cmd::PerfPrepare);
        assert_eq!(app.top_message().map(|m| m.1), Some(CONFIRM.to_string()));
        app.act(crate::app::Action::Dlg(DHit::Button(1)));
        assert!(app.state.dialogs.is_empty() && markers(&app.state.session).is_empty(), "Cancel");
        crate::playlist::run(&mut app, crate::playlist::Cmd::PerfPrepare);
        app.act(crate::app::Action::Dlg(DHit::Button(0)));
        assert!(matches!(app.state.dialogs.last().map(|m| &m.body), Some(Body::Markers(f)) if *f == MarkerForm::default()));
        // The count's box opens its list (where a canvas can be made).
        if let Ok(mut c) = os_ui::Canvas::new(1280, 800, 1.0) {
            app.paint(&mut c, None);
            app.act(crate::app::Action::Dlg(DHit::MarkerValue(false)));
            let pop = app.state.playlist.popup.take().expect("the count's list");
            assert_eq!(pop.items.len(), 64);
        }
        crate::playlist::run(&mut app, crate::playlist::Cmd::PerfMarkerPick(false, 8));
        crate::playlist::run(&mut app, crate::playlist::Cmd::PerfMarkerPick(true, 2));
        app.act(crate::app::Action::Dlg(DHit::Accept));
        assert!(app.state.dialogs.is_empty());
        let s = &app.state;
        assert_eq!(markers(&s.session).len(), 9);
        assert_eq!((markers(&s.session)[1].position, markers(&s.session)[8].position), (768, 8 * 768 + 384), "2 bars apart, Start a bar after");
        assert_eq!(s.message.as_deref(), Some("Prepared for performance mode: 8 columns, Start marker at bar 18"));
    }
}
