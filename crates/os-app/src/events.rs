// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The event editor (Edit automation on a control's right-click menu): the current pattern's control points of one
//! control, drawn as its level over time, edited with the mouse, and turned into an automation clip. The editing is
//! here, free of any window; the window is `views/events.rs`.
// spec: ui/event-editor.md

use os_model::{AutoMode, AutoPoint};
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::app::{Action, App, State, Win};
use crate::piano;
use crate::playlist::{Cmd, Mark, PItem, Popup, Snap};
use crate::snap::EditorSnap;

/// The editing tools of the toolbar (§3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tool {
    /// Left drag draws the level freehand on the snap; right drag draws a straight line.
    #[default]
    Draw,
    /// Draw, ignoring the snap: an event on every tick.
    Paint,
    /// Left drag deletes the events it passes over, at project-tick resolution.
    Erase,
    /// A drag gives the events under it the levels of a straight line (right drag: a smooth one).
    Interpolate,
    /// Left drag selects a stretch of time.
    Select,
    /// A click zooms in about it, a drag zooms on the stretch dragged over, a right click zooms out.
    Zoom,
}

impl Tool {
    /// These tools edit the ticks under the pointer, regardless of the pencil's grid.
    fn bypasses_snap(self) -> bool {
        matches!(self, Self::Paint | Self::Erase | Self::Interpolate)
    }
}

/// The window's buttons and areas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvAct {
    /// The menu button: Edit's entries (§4).
    Menu,
    Tool(Tool),
    /// The ruler: a drag selects a stretch of time.
    Ruler,
    /// The level graph.
    Graph,
    /// The editor behind the one in front (Edit automation in a window): a click brings it in front.
    Front,
}

/// An entry of the editor's menu (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvCmd {
    /// Move the events in a selected time range to the clipboard.
    Cut,
    Copy,
    /// The clipboard's events at the selection's start (or the pattern's), in place of those they cover.
    Paste,
    SelectAll,
    /// The selection's events, or every event of the control without one.
    Delete,
    /// An event with the control's current value, at the selection's start (or the pattern's).
    InsertValue,
    /// The selection's events copied right after it.
    Duplicate,
    /// Moves the events from the selection's start on later by its length, or pulls those after it back over it.
    InsertSpace,
    DeleteSpace,
    /// The selection moved back or on by its own length.
    SelectPrev,
    SelectNext,
    /// The Relocate events check: Paste inserts, and Cut and Delete close the gap.
    Relocate,
    /// Zoom in or out about the graph's middle, or to the selection.
    ZoomIn,
    ZoomOut,
    ZoomSelection,
    /// Tools ▸ Scale levels and LFO: the piano roll's dialogs on the control's events.
    ScaleLevels,
    Lfo,
    ImportEvents,
    ExportEvents,
    /// Center the current pattern's playhead in the editor.
    Center,
    /// Move the selected levels around the center of the value range.
    CenterLevels,
    /// Remove this target's events outside the selected time range.
    TrimSelection,
    ToggleSmoothing,
    ToggleNoteStarts,
    ToggleGrid,
    FitPattern,
    OtherEditor,
    Snap(EditorSnap),
    Target(u32),
    GotoMarker(u32),
    AddMarker(u32),
    ConversionSensitivity(u8),
    TurnIntoClip,
}

/// The editor's state: which control, the view, the tool and the selection.
#[derive(Debug, Clone, PartialEq)]
pub struct EventsUi {
    /// Changes whenever the editor is opened on a control, even at the same target.
    revision: u64,
    pub pos: (f32, f32),
    pub placed: bool,
    /// The control's target word (as automation links and control points name it), its name, and its value
    /// (0..1) when the editor opened.
    pub target: u32,
    pub name: String,
    pub value: f64,
    /// The stored values of levels 0 and 1 (`os_model::target::point_range`, or the plugin parameter's).
    pub range: (f64, f64),
    pub tool: Tool,
    /// The tick at the graph's left edge; pixels per beat.
    pub scroll: f64,
    pub px_per_beat: f32,
    /// A stretch of time, start and end ticks.
    pub sel: Option<(u32, u32)>,
    /// A right-button line being drawn: its start and its end (tick, level).
    pub line: Option<((u32, f64), (u32, f64))>,
    /// Selection data from Copy or Cut, shared by the editors.
    pub clipboard: Option<EventFile>,
    /// Relocate events (§4): Paste makes room for what it pastes, Cut and Delete pull the later events back.
    pub relocate: bool,
    /// The editor's snap can follow the main setting or use its own grid.
    pub snap: EditorSnap,
    pub auto_smooth: bool,
    pub note_starts: bool,
    pub grid: bool,
    /// Maximum deviation (in percent of the level range) when converting to a clip.
    pub conversion_sensitivity: u8,
}

impl Default for EventsUi {
    fn default() -> Self {
        EventsUi {
            revision: 0,
            pos: (0.0, 0.0),
            placed: false,
            target: 0,
            name: String::new(),
            value: 0.0,
            range: (0.0, 1.0),
            tool: Tool::Draw,
            scroll: 0.0,
            px_per_beat: 48.0,
            sel: None,
            line: None,
            clipboard: None,
            relocate: false,
            snap: EditorSnap::Main,
            auto_smooth: false,
            note_starts: false,
            grid: true,
            conversion_sensitivity: (CLIP_TOLERANCE * 100.0) as u8,
        }
    }
}

/// The editor shows the control `target` named `name` at `value` (0..1); `range`: a plugin parameter's own (min,
/// max), else the target's (`None` when the control takes no control points: the editor does not open).
pub fn open(s: &mut State, target: u32, name: &str, value: f64, range: Option<(f64, f64)>) -> bool {
    open_in(&mut s.events, target, name, value, range)
}

/// [`open`] on editor `e`.
fn open_in(e: &mut EventsUi, target: u32, name: &str, value: f64, range: Option<(f64, f64)>) -> bool {
    use os_model::target;
    let range = match range {
        Some((min, max)) => (f64::from(target::plugin_point_value(min, max, 0.0)), f64::from(target::plugin_point_value(min, max, 1.0))),
        None => match target::point_range(target::decode(target)) {
            Some(r) => r,
            None => return false,
        },
    };
    if e.target != target {
        e.scroll = 0.0;
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
    e.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    e.target = target;
    e.name = name.to_string();
    e.value = value.clamp(0.0, 1.0);
    e.range = range;
    e.sel = None;
    e.line = None;
    true
}

/// Edit automation on a control's menu (`auto`: its target, name and value 0..1; `range`: a plugin parameter's own):
/// it opens the editor on the controls whose events the editor can show, those the engine plays (§1).
pub fn menu_item(auto: Option<&(u32, String, f64)>, range: Option<(f64, f64)>) -> PItem {
    use os_model::target;
    match auto {
        Some((t, name, v)) if range.is_some() || target::point_range(target::decode(*t)).is_some() => {
            PItem::new("Edit automation", Cmd::EditEvents(*t, name.clone(), *v, range))
        }
        _ => PItem::not_yet("Edit automation"),
    }
}

/// Edit automation in a window (§3a), on the menus that have Edit automation: enabled where Edit automation is.
pub fn window_item(auto: Option<&(u32, String, f64)>, range: Option<(f64, f64)>) -> PItem {
    let mut item = menu_item(auto, range);
    item.label = "Edit automation in a window".into();
    if let Cmd::EditEvents(t, name, v, range) = item.cmd {
        item.cmd = Cmd::EditEventsWindow(t, name, v, range);
    }
    item
}

/// Closes the editor in front (§3a): the one behind it, if any, comes in front and keeps the clipboard; else the
/// window closes.
pub fn close(s: &mut State) {
    match s.events_back.take() {
        Some(mut back) => {
            back.clipboard = s.events.clipboard.take();
            s.events = back;
        }
        None => s.hide(Win::Events),
    }
}

/// Both editors follow the controls they display. A missing control closes only its own editor.
pub fn follow_targets(s: &mut State, target: impl Fn(u32) -> Option<u32>) {
    if let Some(data) = &mut s.events.clipboard {
        data.raw = data.raw.take().and_then(|mut raw| {
            raw.target = target(raw.target)?;
            Some(raw)
        });
    }
    s.events_back = s.events_back.take().and_then(|mut editor| {
        editor.target = target(editor.target)?;
        Some(editor)
    });
    if let Some(target) = target(s.events.target) {
        s.events.target = target;
    } else {
        close(s);
    }
}

fn rescale_selection(selection: Option<(u32, u32)>, from: u16, to: u16) -> Option<(u32, u32)> {
    use os_model::rescale_tick;
    selection.map(|(start, end)| (rescale_tick(start, from, to), rescale_tick(end, from, to)))
}

/// Both event views keep their musical positions. The shared clipboard lives with the front editor.
pub fn rescale(s: &mut State, from: u16, to: u16) {
    use os_model::{rescale_length, rescale_tick};

    let scale = f64::from(to.max(1)) / f64::from(from.max(1));
    for editor in std::iter::once(&mut s.events).chain(s.events_back.iter_mut()) {
        editor.scroll *= scale;
        editor.sel = rescale_selection(editor.sel, from, to);
        if let Some((start, end)) = &mut editor.line {
            start.0 = rescale_tick(start.0, from, to);
            end.0 = rescale_tick(end.0, from, to);
        }
    }
    if let Some(data) = &mut s.events.clipboard {
        data.ppq = to;
        data.length = rescale_length(data.length, from, to).max(1);
        for (offset, _) in &mut data.points {
            *offset = rescale_tick(*offset, from, to).min(data.length - 1);
        }
    }
}

/// The level (0..1) of stored `value` in `range`.
pub fn level(range: (f64, f64), value: i32) -> f64 {
    let (lo, hi) = range;
    if hi == lo { 0.0 } else { ((f64::from(value) - lo) / (hi - lo)).clamp(0.0, 1.0) }
}

/// The stored value of `level` in `range`.
pub fn value(range: (f64, f64), level: f64) -> i32 {
    let (lo, hi) = range;
    (lo + level.clamp(0.0, 1.0) * (hi - lo)).round() as i32
}

/// The control's events in the current pattern: (tick, stored value), in time order.
pub fn points(s: &State) -> Vec<(u32, i32)> {
    points_of(s, s.events.target)
}

/// Control `target`'s events in the current pattern.
pub fn points_of(s: &State, target: u32) -> Vec<(u32, i32)> {
    piano::controls(&s.session).iter().filter(|c| os_model::target::same(c.kind, target)).map(|c| (c.position, c.value)).collect()
}

fn set(s: &mut State, tick: u32, level: f64) {
    let v = value(s.events.range, level);
    set_value(s, tick, v);
}

fn set_value(s: &mut State, tick: u32, v: i32) {
    let kind = s.events.target;
    piano::set_control(&mut s.session, (kind >> 16) as u16, kind as u16, tick, v);
}

/// What Copy and Duplicate take without a selection: the pattern's length, or to the last event when that lies later.
fn whole(s: &State) -> (u32, u32) {
    (0, s.session.project.pattern_length(s.pattern()).max(points(s).last().map_or(0, |p| p.0 + 1)).max(1))
}

/// Deletes the control's events from `from` to `to` (both included); returns how many went.
pub fn erase(s: &mut State, from: u32, to: u32) -> usize {
    let kind = s.events.target;
    piano::erase_controls(&mut s.session, (kind >> 16) as u16, kind as u16, from.min(to), from.max(to))
}

/// Draws from `a` to `b` (tick, level): an event on every multiple of `unit` between them (both ends included) at
/// the level of the straight line through them, the control's other events between them gone. A freehand stroke
/// is a run of these from one mouse position to the next.
pub fn draw(s: &mut State, a: (u32, f64), b: (u32, f64), unit: u32) {
    let ((t0, l0), (t1, l1)) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    let unit = unit.max(1);
    let (first, last) = (t0 / unit * unit, t1 / unit * unit);
    let kind = s.events.target;
    let p = piano::pattern_mut(&mut s.session);
    p.controls.retain(|c| !((first..=last).contains(&c.position) && os_model::target::same(c.kind, kind)));
    let mut t = first;
    while t <= last {
        let level = if t1 == t0 { l1 } else { l0 + (l1 - l0) * (f64::from(t.clamp(t0, t1) - t0) / f64::from(t1 - t0)) };
        set(s, t, level);
        t += unit;
    }
    s.session.dirty = true;
}

/// The Interpolate tool (spec §1): the control's events from `a` to `b` (tick, level) keep their times and take the
/// levels of the straight line between them, or with `smooth` of a half cosine from one to the other. Returns how many
/// there were.
pub fn interpolate(s: &mut State, a: (u32, f64), b: (u32, f64), smooth: bool) -> usize {
    let ((t0, l0), (t1, l1)) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    let under: Vec<u32> = points(s).into_iter().map(|p| p.0).filter(|t| (t0..=t1).contains(t)).collect();
    for &t in &under {
        let k = if t1 == t0 { 1.0 } else { f64::from(t - t0) / f64::from(t1 - t0) };
        let k = if smooth { (1.0 - (k * std::f64::consts::PI).cos()) / 2.0 } else { k };
        set(s, t, l0 + (l1 - l0) * k);
    }
    s.session.dirty = true;
    under.len()
}

/// Edit ▸ Duplicate (Ctrl+B): the selection's events (all of them without one) copied right after it, in place of the
/// control's events there; the copy becomes the selection.
pub fn duplicate(s: &mut State) -> bool {
    let (a, b) = s.events.sel.unwrap_or_else(|| whole(s));
    let len = (b - a).max(1);
    let events: Vec<(u32, i32)> = points(s).into_iter().filter(|p| (a..b).contains(&p.0)).collect();
    if events.is_empty() {
        return false;
    }
    erase(s, a + len, a + 2 * len - 1);
    for (t, v) in events {
        set_value(s, t + len, v);
    }
    s.events.sel = Some((a + len, a + 2 * len));
    true
}

/// Edit ▸ Insert space (Ctrl+Ins): the events from the selection's start on move later by its length. Delete space
/// (Ctrl+Del): the selection's events go and the later ones move back by its length. Both need a selection.
pub fn space(s: &mut State, insert: bool) -> bool {
    let Some((a, b)) = s.events.sel.filter(|(a, b)| b > a) else { return false };
    let len = b - a;
    let from = if insert { a } else { b };
    let moved: Vec<(u32, i32)> = points(s).into_iter().filter(|p| p.0 >= from).collect();
    erase(s, a, u32::MAX);
    for (t, v) in moved {
        set_value(s, if insert { t + len } else { t - len }, v);
    }
    true
}

/// The control's events from `from` up to `to` give way to `points` (tick, stored value).
pub fn replace(s: &mut State, from: u32, to: u32, points: &[(u32, i32)]) {
    erase(s, from, to.saturating_sub(1).max(from));
    for &(t, v) in points {
        set_value(s, t, v);
    }
    s.session.dirty = true;
}

/// Edit ▸ Select previous (Ctrl+Left) / Select next (Ctrl+Right): the selection moves back or on by its length (the
/// original's manual); back stops at the pattern's start. Returns whether it moved.
pub fn select_step(s: &mut State, next: bool) -> bool {
    let Some((a, b)) = s.events.sel.filter(|(a, b)| b > a) else { return false };
    let len = b - a;
    let at = if next { b } else { a.saturating_sub(len) };
    if at == a {
        return false;
    }
    s.events.sel = Some((at, at + len));
    true
}

/// Zoom in or out (`factor` times the pixels a beat) about the graph's middle.
pub fn zoom(s: &mut State, factor: f32) {
    let g = crate::views::events::graph(s);
    zoom_about(s, factor, g.x + g.w / 2.0);
}

/// Zoom in or out about `x`: the tick there stays there.
pub fn zoom_about(s: &mut State, factor: f32, x: f32) {
    let at = crate::views::events::tick_at(s, x);
    s.events.px_per_beat = (s.events.px_per_beat * factor).clamp(ZOOM.0, ZOOM.1);
    let back = crate::views::events::tick_at(s, x) - s.events.scroll;
    s.events.scroll = (at - back).max(0.0);
}

/// The Zoom tool's and the menu's zoom step.
pub const ZOOM_STEP: f32 = 1.5;

/// Zoom ▸ on selection: the selection fills the graph's width.
pub fn zoom_selection(s: &mut State) -> bool {
    let Some((a, b)) = s.events.sel.filter(|(a, b)| b > a) else { return false };
    zoom_range(s, (a, b));
    true
}

fn zoom_range(s: &mut State, (a, b): (u32, u32)) {
    let w = crate::views::events::graph(s).w;
    let ppq = f32::from(s.session.project.ppq.max(4));
    s.events.px_per_beat = (w * ppq / (b - a) as f32).clamp(ZOOM.0, ZOOM.1);
    s.events.scroll = f64::from(a);
}

/// The zoom's limits, pixels a beat.
pub const ZOOM: (f32, f32) = (4.0, 600.0);

/// Edit ▸ Delete: the selection's events, or all of them. With Relocate events on, the later events move back over a
/// selection's place.
pub fn delete(s: &mut State) -> usize {
    if s.events.relocate && s.events.sel.is_some_and(|(a, b)| b > a) {
        let n = points(s).iter().filter(|p| s.events.sel.is_some_and(|(a, b)| (a..b).contains(&p.0))).count();
        space(s, false);
        return n;
    }
    match s.events.sel {
        Some((a, b)) => erase(s, a, b.saturating_sub(1).max(a)),
        None => erase(s, 0, u32::MAX),
    }
}

/// Edit ▸ Select all: the pattern's whole length, or to the last event when that lies later.
pub fn select_all(s: &mut State) {
    let end = s.session.project.pattern_length(s.pattern()).max(points(s).last().map_or(0, |p| p.0 + 1));
    s.events.sel = Some((0, end.max(1)));
}

/// Edit ▸ Copy: the selection's events (all of them without one), relative to the selection's start.
pub fn copy(s: &mut State) -> bool {
    let Some(data) = EventFile::from_selection(s) else { return false };
    s.events.clipboard = Some(data);
    true
}

fn selected_points(s: &State) -> Option<(Vec<(u32, i32)>, u32)> {
    let (a, b) = s.events.sel.unwrap_or_else(|| whole(s));
    let events: Vec<_> = points(s).into_iter().filter(|p| (a..b).contains(&p.0)).map(|(t, v)| (t - a, v)).collect();
    (!events.is_empty()).then_some((events, b - a))
}

/// Edit ▸ Paste: the clipboard at the selection's start (the pattern's without one), the control's events in the
/// stretch it covers replaced; the stretch becomes the selection. With Relocate events on, the events from there on
/// move later by its length first, so none is replaced.
pub fn paste(s: &mut State) -> bool {
    let Some(data) = s.events.clipboard.as_ref() else { return false };
    let length = data.length;
    let events: Vec<_> = data.for_target(s.events.target, s.events.range).collect();
    paste_events(s, events, length);
    true
}

fn paste_events(s: &mut State, events: impl IntoIterator<Item = (u32, i32)>, len: u32) {
    let at = s.events.sel.map_or(0, |(a, _)| a);
    if s.events.relocate {
        s.events.sel = Some((at, at + len.max(1)));
        space(s, true);
    }
    erase(s, at, at + len.max(1) - 1);
    for (t, v) in events {
        set_value(s, at + t, v);
    }
    s.events.sel = Some((at, at + len.max(1)));
}

/// Exact stored values for a known built-in control. The normalized points still let the file transfer to other controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct RawEvents {
    target: u32,
    range: (f64, f64),
    values: Vec<i32>,
}

/// Selection data for the clipboard and Lemon event files. The optional raw array preserves native values when
/// pasted back into the source control, including imported values beyond the editor's display range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventFile {
    version: u8,
    ppq: u16,
    length: u32,
    points: Vec<(u32, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw: Option<RawEvents>,
}

impl EventFile {
    fn from_selection(s: &State) -> Option<Self> {
        use os_model::target;
        let (events, length) = selected_points(s)?;
        let (word, range) = (s.events.target, s.events.range);
        let raw = (target::point_range(target::decode(word)) == Some(range)).then(|| RawEvents {
            target: word, range, values: events.iter().map(|&(_, value)| value).collect(),
        });
        let points = events.into_iter().map(|(tick, value)| (tick, level(range, value))).collect();
        Some(Self { version: 1, ppq: s.session.project.ppq.max(4), length, points, raw })
    }

    fn scaled(mut self, ppq: u16, at: u32) -> Result<Self, String> {
        let invalid = self.version != 1 || self.ppq == 0 || self.length == 0 || self.points.is_empty()
            || self.points.iter().any(|&(tick, v)| tick >= self.length || !(0.0..=1.0).contains(&v))
            || self.raw.as_ref().is_some_and(|raw| raw.values.len() != self.points.len());
        if invalid {
            return Err("Invalid Lemon event data".into());
        }
        let from = u64::from(self.ppq);
        let to = u64::from(ppq.max(4));
        let tick = |t: u32| (u64::from(t) * to + from / 2) / from;
        let length = tick(self.length).max(1);
        if u64::from(at) + length > 1 << 30 {
            return Err("The event data extends past the last project tick".into());
        }
        self.length = length as u32;
        for (t, _) in &mut self.points {
            *t = tick(*t).min(length - 1) as u32;
        }
        Ok(self)
    }

    fn for_target(&self, word: u32, range: (f64, f64)) -> impl Iterator<Item = (u32, i32)> + '_ {
        use os_model::target;
        let raw = self.raw.as_ref().filter(|raw| raw.range == range && target::same(raw.target, word)
            && target::point_range(target::decode(word)) == Some(range));
        self.points.iter().enumerate().map(move |(i, &(tick, level))| {
            (tick, raw.map_or_else(|| value(range, level), |r| r.values[i]))
        })
    }
}

/// The level of the editor's target, independent of which control was last tweaked.
fn current_level(s: &State, target: os_model::target::Target) -> Option<f64> {
    use crate::knobs::KnobId;
    use os_model::target::{Target, mixer_track_level};

    let session = &s.session;
    let channel = |id| session.project.channel(id);
    if let Some((m, k, id, wet)) = crate::edit::container::level_of(session, target) {
        return Some(f64::from(s.knob(KnobId::Member(m, k, id, wet))));
    }
    if let Some((m, k, id)) = crate::container::target_place(session, target)
        && let Ok(id) = u8::try_from(id)
        && let Some((_, _, level)) = crate::container_ui::macro_automation(s, m, k, id)
    {
        return Some(level);
    }
    let knob = match target {
        Target::ChannelVolume(ch) => return Some(channel(ch)?.volume),
        Target::ChannelPan(ch) => return Some(0.5 + channel(ch)?.pan / 2.0),
        Target::ChannelOn(ch) => return Some(f64::from(u8::from(channel(ch)?.enabled))),
        Target::ChannelMixerTrack(ch) => return Some(mixer_track_level(channel(ch)?.mixer_track)),
        Target::MixerVolume(m) => return crate::typein_ui::get(s, crate::typein::Target::Fader(m)),
        Target::SlotOn(m, k) => {
            let on = crate::mixer::track(session, m)?.slot_on.get(usize::from(k))?;
            return Some(f64::from(u8::from(*on)));
        }
        Target::MixerPan(m) => KnobId::MixPan(m),
        Target::MixerSeparation(m) => KnobId::MixSep(m),
        Target::MixerEq(m, b, f) => KnobId::Eq(m, b, f),
        Target::MixerSend(m, dest) => KnobId::Send(m, dest),
        Target::SlotMix(m, k) => KnobId::SlotMix(m, k),
        Target::MainVolume => KnobId::MasterVol,
        Target::MainPitch => KnobId::MasterPitch,
        Target::MainSwing => KnobId::Swing,
        _ => {
            let (key, index) = crate::params::key_of(session, target)?;
            return crate::params_ui::param_value(s, key, index);
        }
    };
    session.knob(knob).map(f64::from)
}

/// Edit ▸ Insert current controller value.
pub fn insert_value(s: &mut State) {
    use os_model::target::{Target, decode};

    let at = s.events.sel.map_or(0, |(a, _)| a);
    let target = decode(s.events.target);
    // Tempo and pitch are already in the control point's unit, including values beyond the graph's range.
    let raw = match target {
        Target::Tempo => Some((s.session.transport.tempo().unwrap_or_else(|| s.tempo()) * 1000.0).round() as i32),
        Target::ChannelPitch(ch) => s.session.project.channel(ch).map(|c| c.pitch_cents),
        _ => None,
    };
    let v = raw.unwrap_or_else(|| value(s.events.range, current_level(s, target).unwrap_or(s.events.value)));
    set_value(s, at, v);
}

/// How far (in level) a clip made of the events may stray from them: Turn into automation clip keeps the fewest
/// points that stay this close (a Lemon Studio choice; spec §5).
pub const CLIP_TOLERANCE: f64 = 0.01;

/// The automation clip points that follow `points` (tick, value) in `range`, `ppq` ticks a beat: each event's level
/// holds until the next one, as the pattern plays it; the steps a ramp of events makes become straight lines, and
/// points the line through their neighbours already passes within `tol` of are left out. Before the first event the
/// clip holds `start` (the control's level), stepping to the event over its last tick; it ends on the last event,
/// as the original's does (spec §6).
pub fn clip_points(points: &[(u32, i32)], range: (f64, f64), ppq: u32, start: f64, tol: f64) -> Vec<AutoPoint> {
    let Some(first) = points.first() else { return Vec::new() };
    let beat = |t: u32| f64::from(t) / f64::from(ppq.max(1));
    // The held levels as a line: a vertex where each event takes over.
    let mut line: Vec<(f64, f64)> = Vec::new();
    if first.0 > 0 {
        line.push((0.0, start));
        line.push((beat(first.0 - 1), start));
    }
    for &(t, v) in points {
        line.push((beat(t), level(range, v)));
    }
    line.dedup_by(|b, a| a.0 == b.0 && { a.1 = b.1; true });
    let keep = simplify(&line, tol);
    let mut out: Vec<AutoPoint> = keep.iter().map(|&i| AutoPoint::new(line[i].0, line[i].1)).collect();
    if let Some(p) = out.first_mut() {
        p.flag = 0;
        p.mode = AutoMode::Single;
    }
    out
}

/// Indices of the vertices of `line` to keep so that the rest lie within `tol` of the segments between them
/// (Ramer–Douglas–Peucker), the ends always kept.
fn simplify(line: &[(f64, f64)], tol: f64) -> Vec<usize> {
    let n = line.len();
    if n <= 2 {
        return (0..n).collect();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0, n - 1)];
    while let Some((a, b)) = stack.pop() {
        let ((x0, y0), (x1, y1)) = (line[a], line[b]);
        let mut far = (0.0, 0);
        for (i, &(x, y)) in line.iter().enumerate().take(b).skip(a + 1) {
            let on = if x1 > x0 { y0 + (y1 - y0) * (x - x0) / (x1 - x0) } else { y0 };
            let d = (y - on).abs();
            if d > far.0 {
                far = (d, i);
            }
        }
        if far.0 > tol {
            keep[far.1] = true;
            stack.push((a, far.1));
            stack.push((far.1, b));
        }
    }
    (0..n).filter(|&i| keep[i]).collect()
}

/// Center the minimum and maximum of the selected events without changing their distances.
fn center_levels(s: &mut State) {
    let (start, end) = s.events.sel.unwrap_or_else(|| whole(s));
    let points: Vec<_> = points(s).into_iter().filter(|p| (start..end).contains(&p.0)).collect();
    let Some(min) = points.iter().map(|p| p.1).min() else { return };
    let max = points.iter().map(|p| p.1).max().unwrap_or(min);
    let range = s.events.range;
    let offset = 0.5 - (level(range, min) + level(range, max)) * 0.5;
    piano::snapshot_as(&mut s.session, EDIT);
    for (at, v) in points {
        set(s, at, level(range, v) + offset);
    }
}

/// Smooth the interior of a stroke. Keep the endpoints and move each interior point halfway
/// toward the line through its neighbors. Read the untouched stroke before writing any values.
fn smooth_stroke(s: &mut State, span: (u32, u32)) {
    let line: Vec<_> = points(s).into_iter().filter(|p| (span.0..=span.1).contains(&p.0)).collect();
    for w in line.windows(3) {
        let (a, lo) = w[0];
        let (b, mid) = w[1];
        let (c, hi) = w[2];
        if c > a {
            let k = f64::from(b - a) / f64::from(c - a);
            let straight = f64::from(lo) * (1.0 - k) + f64::from(hi) * k;
            set_value(s, b, ((f64::from(mid) + straight) * 0.5).round() as i32);
        }
    }
}

/// What a press on the graph or the ruler started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stroke {
    /// Drawing freehand; the previous mouse position (tick, level).
    Draw { last: (u32, f64), span: (u32, u32) },
    /// Erasing; the previous mouse tick.
    Erase(u32),
    /// Selecting time from the anchor tick.
    Select(u32),
    /// A straight line from where the right button went down (`EventsUi::line`).
    Line,
    /// The Interpolate tool's line (`EventsUi::line`), smooth with the right button: made on release.
    Interpolate(bool),
    /// The Zoom tool's drag from the anchor tick; the selection it hides while the stretch shows.
    Zoom(u32, Option<(u32, u32)>),
}

/// The snap's unit in ticks at the editor's zoom: the global snap (none with Alt held).
pub fn unit(s: &State, alt: bool) -> u32 {
    if alt {
        return 1;
    }
    let ppq = u32::from(s.session.project.ppq.max(4));
    crate::piano_snap::unit_of(s.events.snap, s.global_snap.now, ppq, s.events.px_per_beat).unwrap_or(1).max(1)
}

/// `tick` on the snap.
fn snapped(s: &State, tick: f64, alt: bool) -> u32 {
    let u = f64::from(unit(s, alt));
    ((tick.max(0.0) / u).floor() * u) as u32
}

/// The editor's menu (§4).
pub fn menu(s: &State, x: f32, y: f32) -> Popup {
    let points = points(s);
    let any = !points.is_empty();
    let can_save = s.events.sel.map_or(any, |(a, b)| points.iter().any(|p| (a..b).contains(&p.0)));
    let turn = PItem::new("Turn into automation clip", Cmd::Events(EvCmd::TurnIntoClip));
    let on_sel = |p: PItem| if s.events.sel.is_some_and(|(a, b)| b > a) { p } else { p.off() };
    let check = |label, cmd, on| PItem::new(label, Cmd::Events(cmd)).mark(Mark::Check(on));
    let detached = s.is_detached(Win::Events);
    let mut view = vec![
        PItem::new("Fit pattern", Cmd::Events(EvCmd::FitPattern)),
        check("Show grid", EvCmd::ToggleGrid, s.events.grid),
        PItem::new("Detached", Cmd::Detach(Win::Events, !detached)).mark(Mark::Check(detached)),
    ];
    if s.events_back.is_some() {
        view.push(PItem::new("Show other event editor", Cmd::Events(EvCmd::OtherEditor)));
    }
    let items = vec![
        PItem::sub("File", vec![
            PItem::new("Open event data...", Cmd::Events(EvCmd::ImportEvents)),
            {
                let item = PItem::new("Save event data as...", Cmd::Events(EvCmd::ExportEvents));
                if can_save { item } else { item.off() }
            },
        ]),
        PItem::sub("View", view),
        PItem::sub("Helpers", vec![check("Show note starts", EvCmd::ToggleNoteStarts, s.events.note_starts)]),
        PItem::sub("Snap", snap_items(s.events.snap)),
        PItem::sub("Target", target_items(s)),
        PItem::sub("Time markers", marker_items(s)),
        PItem::head("Edit"),
        on_sel(PItem::new("Cut", Cmd::Events(EvCmd::Cut)).key("Ctrl+X")),
        PItem::new("Copy", Cmd::Events(EvCmd::Copy)).key("Ctrl+C"),
        {
            let p = PItem::new("Paste", Cmd::Events(EvCmd::Paste)).key("Ctrl+V");
            if s.events.clipboard.is_some() { p } else { p.off() }
        },
        PItem::new("Select all", Cmd::Events(EvCmd::SelectAll)).key("Ctrl+A"),
        on_sel(PItem::new("Select previous", Cmd::Events(EvCmd::SelectPrev)).key("Ctrl+Left")),
        on_sel(PItem::new("Select next", Cmd::Events(EvCmd::SelectNext)).key("Ctrl+Right")),
        PItem::new("Delete", Cmd::Events(EvCmd::Delete)).key("Del"),
        PItem::new("Duplicate", Cmd::Events(EvCmd::Duplicate)).key("Ctrl+B"),
        PItem::sep(),
        on_sel(PItem::new("Insert space", Cmd::Events(EvCmd::InsertSpace)).key("Ctrl+Ins")),
        on_sel(PItem::new("Delete space", Cmd::Events(EvCmd::DeleteSpace)).key("Ctrl+Del")),
        on_sel(PItem::new("Trim selection", Cmd::Events(EvCmd::TrimSelection))),
        PItem::sep(),
        PItem::new("Insert current controller value", Cmd::Events(EvCmd::InsertValue)).key("Ctrl+I"),
        PItem::sep(),
        if any { turn } else { turn.off() },
        PItem::sub("Conversion sensitivity", [0, 1, 2, 5, 10].map(|n| {
            let label = if n == 0 { "Exact".into() } else { format!("{n}% maximum deviation") };
            PItem::new(label, Cmd::Events(EvCmd::ConversionSensitivity(n))).mark(Mark::Radio(s.events.conversion_sensitivity == n))
        }).into()),
        PItem::head("Tools"),
        check("Auto smoothing", EvCmd::ToggleSmoothing, s.events.auto_smooth),
        PItem::new("Center", Cmd::Events(EvCmd::Center)).key("0"),
        {
            let item = PItem::new("Center levels", Cmd::Events(EvCmd::CenterLevels));
            if any { item } else { item.off() }
        },
        {
            let p = PItem::new("Scale levels...", Cmd::Events(EvCmd::ScaleLevels));
            if any { p } else { p.off() }
        },
        PItem::new("LFO...", Cmd::Events(EvCmd::Lfo)).key("Ctrl+L"),
        PItem::head("Zoom"),
        PItem::new("Zoom in", Cmd::Events(EvCmd::ZoomIn)).key("PgUp"),
        PItem::new("Zoom out", Cmd::Events(EvCmd::ZoomOut)).key("PgDn"),
        on_sel(PItem::new("Zoom on selection", Cmd::Events(EvCmd::ZoomSelection)).key("Shift+5")),
        PItem::sep(),
        PItem::new("Relocate events", Cmd::Events(EvCmd::Relocate)).mark(crate::playlist::Mark::Check(s.events.relocate)),
    ];
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

fn snap_items(now: EditorSnap) -> Vec<PItem> {
    std::iter::once(EditorSnap::Main).chain(Snap::MENU.map(EditorSnap::Grid)).map(|snap| {
        PItem::new(snap.label(), Cmd::Events(EvCmd::Snap(snap))).mark(Mark::Radio(now == snap))
    }).collect()
}

fn target_items(s: &State) -> Vec<PItem> {
    use os_model::target::{self, Target};
    let current = s.events.target;
    let mut targets = vec![current];
    // Recorded or imported lanes in this pattern can be opened without leaving the event editor.
    for c in piano::controls(&s.session) {
        let t = target::decode(c.kind);
        let supported = target::point_range(t).is_some()
            || matches!(t, Target::SlotParam(..) | Target::ChannelParam(..))
                && crate::params::key_of(&s.session, t).is_some_and(|(key, index)| {
                    crate::params_ui::param_name(s, key, index).is_some()
                });
        if supported && !targets.iter().any(|&id| target::same(id, c.kind)) {
            targets.push(c.kind);
        }
    }
    let mut items: Vec<_> = targets.into_iter().map(|t| {
        PItem::new(crate::init_ui::name(s, t), Cmd::Events(EvCmd::Target(t))).mark(Mark::Radio(t == current))
    }).collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items
}

fn change_target(s: &mut State, id: u32) -> Option<String> {
    use os_model::target;
    if target::same(s.events.target, id) {
        return None;
    }
    let t = target::decode(id);
    let name = crate::init_ui::name(s, id);
    let (v, range) = if let Some(range) = target::point_range(t) {
        let start = crate::init::entry(&s.session, id).and_then(|c| c.unit());
        let first = points_of(s, id).first().map(|&(_, v)| level(range, v));
        (start.or(first).unwrap_or(0.5), None)
    } else {
        let (key, index) = crate::params::key_of(&s.session, t)?;
        let range = crate::params_ui::surface_point_range(s, key, index)
            .or_else(|| s.session.params.plugin(key).and_then(|p| p.try_lock().ok()?.param_info(index)).map(|p| (p.min, p.max)));
        let value = crate::params_ui::param_value(s, key, index).unwrap_or(0.5);
        (value, range)
    };
    open(s, id, &name, v, range).then(|| format!("Editing events for {name}"))
}

fn marker_items(s: &State) -> Vec<PItem> {
    let mut items = vec![PItem::new("Pattern start", Cmd::Events(EvCmd::GotoMarker(0)))];
    let position = s.events.sel.map_or(s.events.scroll as u32, |(a, _)| a);
    if let Some(pattern) = s.session.project.pattern(s.pattern()) {
        items.push(PItem::new("Add marker at selection", Cmd::Events(EvCmd::AddMarker(position))));
        items.extend(pattern.markers.iter().map(|m| PItem::new(format!("{} · tick {}", m.name, m.position), Cmd::Events(EvCmd::GotoMarker(m.position)))));
    }
    items
}

fn add_marker(s: &mut State, position: u32) -> Option<String> {
    use crate::control::command::{Command, MarkerIn};
    crate::control_ui::settle_ids(s);
    let pattern = s.session.project.pattern(s.pattern())?;
    let mut markers: Vec<_> = pattern.markers.iter().map(MarkerIn::of).collect();
    let name = (1..).map(|n| format!("Marker {n}")).find(|name| pattern.markers.iter().all(|m| m.name != *name))?;
    markers.push(MarkerIn::of(&os_model::TimeMarker::new(position, &name)));
    let cmd = Command::SetPatternMarkers { pattern: pattern.id.0, markers };
    Some(crate::control_ui::command(s, cmd.name(), None, vec![cmd]).map_or_else(|err| err, |_| format!("Added {name}")))
}

/// The editor and insertion point captured before choosing the file to import.
#[derive(Debug, Clone, PartialEq)]
pub struct EventImport {
    revision: u64,
    pattern: u16,
    pattern_id: Option<u32>,
    target: u32,
    selection: Option<(u32, u32)>,
    ppq: u16,
    relocate: bool,
}

impl EventImport {
    fn for_editor(s: &State) -> Self {
        let pattern = s.pattern();
        Self {
            revision: s.events.revision,
            pattern,
            pattern_id: s.session.project.pattern(pattern).map(|p| p.id.0),
            target: s.events.target,
            selection: s.events.sel,
            ppq: s.session.project.ppq,
            relocate: s.events.relocate,
        }
    }

    fn at_ppq(mut self, ppq: u16) -> Self {
        self.selection = rescale_selection(self.selection, self.ppq, ppq);
        self.ppq = ppq;
        self
    }
}

impl App {
    fn events_file_dialog(&mut self, saving: bool) {
        use crate::{dialog::Then, filedlg::{FileDlg, Mode}};
        if !saving {
            crate::control_ui::settle_ids(&mut self.state);
        }
        let s = &self.state;
        let start = s.session.path.as_deref().and_then(Path::parent);
        let dlg = if saving {
            let Some(data) = EventFile::from_selection(s) else { return };
            let name = s.events.name.replace(['/', '\\', '\n', '\r'], "_");
            FileDlg::new(Mode::Save, "Save event data", "event data", Then::SaveEventData(data)).name(&name)
        } else {
            FileDlg::new(Mode::Open, "Open event data", "event data", Then::OpenEventData(EventImport::for_editor(s)))
        };
        self.file_dialog(dlg.start(start).filter("Lemon event data", &["lemonevents"]));
    }

    pub fn save_event_data(&mut self, path: &Path, data: EventFile) {
        let result = serde_json::to_vec_pretty(&data).map_err(|e| e.to_string())
            .and_then(|bytes| std::fs::write(path, bytes).map_err(|e| e.to_string()));
        self.say(result.map_or_else(|e| format!("Could not save event data: {e}"), |_| format!("Saved event data to {}", path.display())));
    }

    pub fn open_event_data(&mut self, path: &Path, request: EventImport) {
        let s = &mut self.state;
        let current = EventImport::for_editor(s);
        if !s.shown(Win::Events) || current != request.at_ppq(current.ppq) {
            return self.say("The event editor or its insertion point changed".into());
        }
        let at = s.events.sel.map_or(0, |(a, _)| a);
        let result = std::fs::read(path).map_err(|e| e.to_string())
            .and_then(|bytes| serde_json::from_slice::<EventFile>(&bytes).map_err(|e| e.to_string()))
            .and_then(|data| data.scaled(s.session.project.ppq, at));
        match result {
            Ok(data) => {
                // In Relocate mode, existing events after the selection move as if they were pasted.
                let len = data.length;
                if s.events.relocate && points(s).last().is_some_and(|p| u64::from(p.0) + u64::from(len) > 1 << 30) {
                    return self.say("Relocating the event data would exceed the last project tick".into());
                }
                let imported = data.for_target(s.events.target, s.events.range);
                piano::snapshot_as(&mut s.session, EDIT);
                paste_events(s, imported, len);
                self.say(format!("Opened event data from {}", path.display()));
            }
            Err(e) => self.say(format!("Could not open event data: {e}")),
        }
        self.invalidate();
    }

    /// Edit automation on a control's menu: the editor shows that control's events in the current pattern, centred over
    /// the main window the first time (then where it was left), in front (§1).
    pub fn edit_events(&mut self, target: u32, name: &str, value: f64, range: Option<(f64, f64)>) -> Option<String> {
        let s = &mut self.state;
        if !open(s, target, name, value, range) {
            return None;
        }
        // A second window left from before the editor closed is not brought back.
        if !s.shown(Win::Events) {
            s.events_back = None;
        }
        if !s.events.placed {
            let (w, h) = crate::views::events::SIZE;
            s.events.pos = (((s.screen.0 - w) / 2.0).max(0.0).round(), ((s.screen.1 - h) / 2.0).max(crate::views::work_y(s)).round());
            s.events.placed = true;
        }
        s.raise(Win::Events);
        self.invalidate();
        None
    }

    /// Edit automation in a window (§3a; Lemon Studio's design after the original's "Edit events in new window"): a
    /// second editor window on the control, in front, 30 px right of and below the editor showing, which keeps its
    /// control and goes behind. With no editor showing, this is Edit automation. A second window already open gives
    /// way: there are two at most.
    pub fn edit_events_window(&mut self, target: u32, name: &str, value: f64, range: Option<(f64, f64)>) -> Option<String> {
        if !self.state.shown(Win::Events) {
            return self.edit_events(target, name, value, range);
        }
        let s = &mut self.state;
        let first = &s.events;
        let mut e = EventsUi { pos: (first.pos.0 + 30.0, first.pos.1 + 30.0), placed: true, scroll: 0.0, clipboard: None, ..first.clone() };
        if !open_in(&mut e, target, name, value, range) {
            return None;
        }
        e.clipboard = s.events.clipboard.take();
        s.events_back = Some(std::mem::replace(&mut s.events, e));
        s.raise(Win::Events);
        self.invalidate();
        None
    }

    /// A click on the editor behind (§3a): the two editors change places, the clipboard staying with the one in front.
    fn events_front(&mut self) {
        let s = &mut self.state;
        let Some(back) = s.events_back.as_mut() else { return };
        std::mem::swap(&mut s.events, back);
        std::mem::swap(&mut s.events.clipboard, &mut back.clipboard);
        s.raise(Win::Events);
        self.damage_win(Win::Events);
    }

    /// A control of the window, pressed.
    pub fn events_act(&mut self, a: EvAct) {
        match a {
            EvAct::Menu => {
                let r = crate::views::events::rect(&self.state);
                self.state.playlist.popup = Some(menu(&self.state, r.x + 8.0, r.y + 58.0));
                return self.invalidate();
            }
            EvAct::Tool(t) => self.state.events.tool = t,
            EvAct::Ruler => self.events_press(false, true),
            EvAct::Graph => self.events_press(false, false),
            EvAct::Front => return self.events_front(),
        }
        self.damage_win(Win::Events);
    }

    /// A press on the graph (`right`: the right button) or the ruler (`ruler`): a stroke starts (§3).
    pub fn events_press(&mut self, right: bool, ruler: bool) {
        let (x, y) = self.mouse;
        let ctrl = self.ctrl;
        let s = &mut self.state;
        let free = self.alt || s.events.tool.bypasses_snap();
        let tick = snapped(s, crate::views::events::tick_at(s, x), free);
        let level = crate::views::events::level_at(s, y);
        let stroke = if ruler || ctrl || (!right && s.events.tool == Tool::Select) {
            s.events.sel = None;
            Stroke::Select(tick)
        } else if s.events.tool == Tool::Zoom {
            if right {
                zoom_about(s, 1.0 / ZOOM_STEP, x);
                self.damage_win(Win::Events);
                return;
            }
            let anchor = crate::views::events::tick_at(s, x).max(0.0) as u32;
            Stroke::Zoom(anchor, s.events.sel.take())
        } else if s.events.tool == Tool::Interpolate {
            s.events.line = Some(((tick, level), (tick, level)));
            Stroke::Interpolate(right)
        } else if right {
            s.events.line = Some(((tick, level), (tick, level)));
            Stroke::Line
        } else if s.events.tool == Tool::Erase {
            piano::snapshot_as(&mut s.session, EDIT);
            let u = unit(s, free);
            erase(s, tick, tick + u - 1);
            Stroke::Erase(tick)
        } else {
            piano::snapshot_as(&mut s.session, EDIT);
            let u = unit(s, free);
            draw(s, (tick, level), (tick, level), u);
            Stroke::Draw { last: (tick, level), span: (tick, tick) }
        };
        self.drag = Some(crate::app::Drag::Events(stroke));
        self.damage_win(Win::Events);
    }

    /// The mouse moved during a stroke.
    pub fn events_drag(&mut self, stroke: Stroke, x: f32, y: f32) {
        let s = &mut self.state;
        let free = self.alt || s.events.tool.bypasses_snap();
        let tick = snapped(s, crate::views::events::tick_at(s, x), free);
        let level = crate::views::events::level_at(s, y);
        let u = unit(s, free);
        let next = match stroke {
            Stroke::Draw { last, span } => {
                draw(s, last, (tick, level), u);
                Stroke::Draw { last: (tick, level), span: (span.0.min(tick), span.1.max(tick)) }
            }
            Stroke::Erase(last) => {
                erase(s, last.min(tick), last.max(tick) + u - 1);
                Stroke::Erase(tick)
            }
            Stroke::Select(anchor) => {
                s.events.sel = Some((anchor.min(tick), anchor.max(tick) + u));
                stroke
            }
            // The stretch shows as the selection until the button goes up.
            Stroke::Zoom(anchor, _) => {
                let t = crate::views::events::tick_at(s, x).max(0.0) as u32;
                s.events.sel = Some((anchor.min(t), anchor.max(t)));
                stroke
            }
            Stroke::Line | Stroke::Interpolate(_) => {
                if let Some(l) = &mut s.events.line {
                    l.1 = (tick, level);
                }
                stroke
            }
        };
        self.drag = Some(crate::app::Drag::Events(next));
        self.damage_win(Win::Events);
    }

    /// The button went up: a line is drawn, or the events under it interpolated (one undo step).
    pub fn events_release(&mut self, stroke: Stroke) {
        let s = &mut self.state;
        let free = self.alt || s.events.tool.bypasses_snap();
        // Zoom: a drag of 4 px or more zooms on its stretch, a click zooms in about it; the selection comes back.
        if let Stroke::Zoom(anchor, kept) = stroke {
            let dragged = s.events.sel.take().filter(|(a, b)| {
                let px = f64::from(s.events.px_per_beat) / f64::from(s.session.project.ppq.max(4));
                f64::from(b - a) * px >= 4.0
            });
            match dragged {
                Some(r) => {
                    s.events.sel = Some(r);
                    zoom_selection(s);
                }
                None => {
                    let x = crate::views::events::x_of(s, f64::from(anchor));
                    zoom_about(s, ZOOM_STEP, x);
                }
            }
            s.events.sel = kept;
            self.damage_win(Win::Events);
            return;
        }
        let line = match stroke {
            Stroke::Line | Stroke::Interpolate(_) => s.events.line.take(),
            Stroke::Draw { span, .. } if s.events.auto_smooth => {
                smooth_stroke(s, span);
                self.damage_win(Win::Events);
                return;
            }
            _ => return,
        };
        if let Some((a, b)) = line {
            piano::snapshot_as(&mut s.session, EDIT);
            match stroke {
                Stroke::Interpolate(smooth) => {
                    interpolate(s, a, b, smooth);
                }
                _ => {
                    let u = unit(s, free);
                    draw(s, a, b, u);
                }
            }
        }
        self.damage_win(Win::Events);
    }

    /// The menu's entries (§4).
    pub fn events_cmd(&mut self, c: EvCmd) -> Option<String> {
        let s = &mut self.state;
        let m = match c {
            EvCmd::Copy => {
                copy(s);
                None
            }
            EvCmd::Cut => {
                if s.events.sel.is_some() && copy(s) {
                    piano::snapshot_as(&mut s.session, EDIT);
                    delete(s);
                }
                None
            }
            EvCmd::Paste => {
                if s.events.clipboard.is_some() {
                    piano::snapshot_as(&mut s.session, EDIT);
                    paste(s);
                }
                None
            }
            EvCmd::SelectAll => {
                select_all(s);
                None
            }
            EvCmd::Delete => {
                piano::snapshot_as(&mut s.session, EDIT);
                delete(s);
                None
            }
            EvCmd::InsertValue => {
                piano::snapshot_as(&mut s.session, EDIT);
                insert_value(s);
                None
            }
            EvCmd::Duplicate => {
                piano::snapshot_as(&mut s.session, EDIT);
                duplicate(s);
                None
            }
            EvCmd::InsertSpace | EvCmd::DeleteSpace => {
                if s.events.sel.is_some() {
                    piano::snapshot_as(&mut s.session, EDIT);
                    space(s, c == EvCmd::InsertSpace);
                }
                None
            }
            EvCmd::SelectPrev | EvCmd::SelectNext => {
                select_step(s, c == EvCmd::SelectNext);
                None
            }
            EvCmd::Relocate => {
                s.events.relocate = !s.events.relocate;
                Some(format!("Relocate events {}", if s.events.relocate { "on" } else { "off" }))
            }
            EvCmd::ZoomIn | EvCmd::ZoomOut => {
                zoom(s, if c == EvCmd::ZoomIn { ZOOM_STEP } else { 1.0 / ZOOM_STEP });
                None
            }
            EvCmd::ZoomSelection => {
                zoom_selection(s);
                None
            }
            EvCmd::ScaleLevels | EvCmd::Lfo => {
                let tool = if c == EvCmd::Lfo { crate::piano_dlg::Tool::Lfo } else { crate::piano_dlg::Tool::Levels };
                self.open_events_tool(tool);
                None
            }
            EvCmd::ImportEvents | EvCmd::ExportEvents => {
                self.events_file_dialog(c == EvCmd::ExportEvents);
                None
            }
            EvCmd::Center => {
                if let Some(tick) = self.event_playhead() {
                    let s = &mut self.state;
                    let middle = crate::views::events::graph(s).cx();
                    s.events.scroll = (tick - (crate::views::events::tick_at(s, middle) - s.events.scroll)).max(0.0);
                }
                None
            }
            EvCmd::CenterLevels => {
                center_levels(s);
                None
            }
            EvCmd::TrimSelection => {
                if let Some((a, b)) = s.events.sel.filter(|(a, b)| b > a) {
                    piano::snapshot_as(&mut s.session, EDIT);
                    if a > 0 {
                        erase(s, 0, a - 1);
                    }
                    erase(s, b, u32::MAX);
                }
                None
            }
            EvCmd::ToggleSmoothing => {
                s.events.auto_smooth = !s.events.auto_smooth;
                None
            }
            EvCmd::ToggleNoteStarts => {
                s.events.note_starts = !s.events.note_starts;
                None
            }
            EvCmd::ToggleGrid => {
                s.events.grid = !s.events.grid;
                None
            }
            EvCmd::FitPattern => {
                let range = whole(s);
                zoom_range(s, range);
                None
            }
            EvCmd::OtherEditor => {
                self.events_front();
                None
            }
            EvCmd::Snap(snap) => {
                s.events.snap = snap;
                None
            }
            EvCmd::Target(t) => change_target(s, t),
            EvCmd::GotoMarker(t) => {
                s.events.scroll = f64::from(t);
                None
            }
            EvCmd::AddMarker(t) => add_marker(s, t),
            EvCmd::ConversionSensitivity(n) => {
                s.events.conversion_sensitivity = n;
                None
            }
            EvCmd::TurnIntoClip => turn_into_clip(s),
        };
        self.invalidate();
        m
    }

    /// Tools ▸ Scale levels / LFO: the piano roll's dialog, where it was last left (centred the first time), on the
    /// control's events (§4).
    fn open_events_tool(&mut self, tool: crate::piano_dlg::Tool) {
        let s = &mut self.state;
        let i = tool.index();
        if !s.piano_dlg.placed[i] {
            let (w, h) = crate::views::piano_dlg::size(&s.piano_dlg, tool);
            s.piano_dlg.pos[i] = (((s.screen.0 - w) / 2.0).max(0.0).round(), ((s.screen.1 - h) / 2.0).max(crate::views::work_y(s)).round());
            s.piano_dlg.placed[i] = true;
        }
        crate::piano_dlg::open_events(s, tool);
        s.raise(Win::PianoDlg);
    }

    /// The editor's keys while it is in front (§4): Del, Ctrl+X / C / V, Ctrl+A, Ctrl+I, Ctrl+B, Ctrl+Ins / Del,
    /// Ctrl+Left / Right, PgUp / PgDn, Shift+5, and 0.
    pub fn events_key(&mut self, key: &crate::keys::Key, ctrl: bool, alt: bool) -> bool {
        use crate::keys::{Key, NamedKey};
        let shift = self.shift;
        let c = match key {
            Key::Named(NamedKey::ArrowLeft) if ctrl && !alt => EvCmd::SelectPrev,
            Key::Named(NamedKey::ArrowRight) if ctrl && !alt => EvCmd::SelectNext,
            Key::Named(key @ (NamedKey::PageUp | NamedKey::PageDown)) if !ctrl && !alt => {
                let factor = if matches!(key, NamedKey::PageUp) { ZOOM_STEP } else { 1.0 / ZOOM_STEP };
                let (x, y) = self.mouse;
                if self.top_hit(x, y).is_some_and(|hit| matches!(hit.action, Action::Events(EvAct::Graph | EvAct::Ruler))) {
                    zoom_about(&mut self.state, factor, x);
                } else {
                    zoom(&mut self.state, factor);
                }
                self.damage_win(Win::Events);
                return true;
            }
            _ if shift && !ctrl && !alt && self.shift_digit(key, 5) => EvCmd::ZoomSelection,
            Key::Named(NamedKey::Delete) if !ctrl && !alt => EvCmd::Delete,
            Key::Named(NamedKey::Delete) if ctrl && !alt => EvCmd::DeleteSpace,
            Key::Named(NamedKey::Insert) if ctrl && !alt => EvCmd::InsertSpace,
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("b") => EvCmd::Duplicate,
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("x") => EvCmd::Cut,
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("c") => EvCmd::Copy,
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("v") => EvCmd::Paste,
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("a") => EvCmd::SelectAll,
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("i") => EvCmd::InsertValue,
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("l") => EvCmd::Lfo,
            Key::Character(c) if !ctrl && !alt && !shift && c == "0" => EvCmd::Center,
            // Z: the Zoom tool (the original's key).
            Key::Character(c) if !ctrl && !alt && !shift && c.eq_ignore_ascii_case("z") => {
                self.state.events.tool = Tool::Zoom;
                return true;
            }
            _ => return false,
        };
        if let Some(m) = self.events_cmd(c) {
            self.say(m);
        }
        true
    }

    /// The wheel over the graph or the ruler: it scrolls time, a beat a notch; with Ctrl it zooms about the mouse.
    pub fn events_wheel(&mut self, d: f32, ctrl: bool) {
        let x = self.mouse.0;
        let s = &mut self.state;
        let ppq = f64::from(s.session.project.ppq.max(4));
        if ctrl {
            let at = crate::views::events::tick_at(s, x);
            s.events.px_per_beat = (s.events.px_per_beat * 1.25f32.powf(d)).clamp(ZOOM.0, ZOOM.1);
            let back = crate::views::events::tick_at(s, x) - s.events.scroll;
            s.events.scroll = (at - back).max(0.0);
        } else {
            s.events.scroll = (s.events.scroll - f64::from(d) * ppq).max(0.0);
        }
        self.damage_win(Win::Events);
    }
}

/// The undo steps of an edit in the editor and of Turn into automation clip (as the browser's History lists them).
pub const EDIT: &str = "Event editor edit";
pub const TURN_INTO_CLIP: &str = "Turn into automation clip";

/// Edit ▸ Turn into automation clip (§5): an automation clip channel named after the control, linked to it, whose
/// points follow the events (`clip_points`); the events leave the pattern, the clip now drives the control, and the
/// editor closes, as in the original (§6).
pub fn turn_into_clip(s: &mut State) -> Option<String> {
    use os_model::target::Target;

    let points = points(s);
    if points.is_empty() {
        return None;
    }
    let target = s.events.target;
    let decoded = os_model::target::decode(target);
    let range = os_model::target::point_range(decoded).unwrap_or(s.events.range);
    let (min, max) = range;
    let ppq = u32::from(s.session.project.ppq.max(4));
    let tolerance = f64::from(s.events.conversion_sensitivity) / 100.0;
    let outside = points.iter().find(|point| !(min..=max).contains(&f64::from(point.1)));
    if let Some(&(tick, value)) = outside
        && decoded != Target::Tempo
    {
        return Some(format!("Event at tick {tick} has value {value}. Automation clips for this control support {min}–{max}."));
    }
    let exact = tolerance == 0.0;
    let exact_tempo = decoded == Target::Tempo && (exact || outside.is_some());
    // These controls hold event values directly, and their clip decoders produce the same raw units.
    let held_start = match (exact, decoded) {
        (true, Target::MainVolume) =>
            Some(i32::from(s.session.project.main_volume.unwrap_or(os_model::Project::MAIN_VOLUME_DEFAULT))),
        (true, Target::ChannelPitch(channel)) =>
            s.session.project.channel(channel).map(|channel| channel.pitch_cents),
        _ => None,
    };
    let (clip, tempo_range) = if exact_tempo {
        let start = (s.session.tempo() * 1000.0).round() as i32;
        match held_tempo_clip(&points, ppq, start) {
            Ok(converted) => converted,
            Err(message) => return Some(message),
        }
    } else if let Some(start) = held_start {
        let baseline = if points[0].0 > 0 {
            if !(min..=max).contains(&f64::from(start)) {
                return Some(format!("The starting value for {} ({start}) is outside the automation clip range {min}–{max}.", s.events.name));
            }
            Some((0, level(range, start)))
        } else {
            None
        };
        let levels = points.iter().map(|&(tick, value)| (tick, level(range, value)));
        (held_curve(baseline.into_iter().chain(levels), ppq), os_model::TempoRange::LEGACY)
    } else {
        (clip_points(&points, range, ppq, s.events.value, tolerance), os_model::TempoRange::LEGACY)
    };
    let name = s.events.name.clone();
    let row = match crate::playlist::converted_automation_channel(s, target, &name, clip, tempo_range) {
        Ok(row) => row,
        Err(message) => return Some(message),
    };
    close(s);
    let name = s.session.project.channels.get(row).and_then(|c| c.name.clone()).unwrap_or(name);
    Some(format!("Created automation clip \"{name}\""))
}

/// Convert Tempo events to held levels, widening the range when their values require it.
fn held_tempo_clip(
    points: &[(u32, i32)], ppq: u32, start: i32,
) -> Result<(Vec<AutoPoint>, os_model::TempoRange), String> {
    use os_model::TempoRange;

    let mut min = TempoRange::LEGACY.bounds().0;
    let mut max = TempoRange::LEGACY.bounds().1;
    let baseline = (points[0].0 > 0).then_some((0, start));
    let values = || baseline.into_iter().chain(points.iter().copied());
    let unrepresentable = |tick, value| format!(
        "Tempo event at tick {tick} is {:.3} BPM. The clip cannot preserve this value.", f64::from(value) / 1000.0,
    );
    for (tick, value) in values() {
        if value <= 0 {
            return Err(unrepresentable(tick, value));
        }
        min = min.min(value);
        max = max.max(value);
    }
    let range = TempoRange::new(min, max).unwrap();
    let level_of = |value| range.level_of(f64::from(value));
    for (tick, value) in values() {
        let handed = os_model::clip_lfo::handed_on(level_of(value) as f32);
        if range.value_at(handed as f64 / 1_073_741_824.0) != value {
            return Err(unrepresentable(tick, value));
        }
    }
    let levels = values().map(|(tick, value)| (tick, level_of(value)));
    Ok((held_curve(levels, ppq), range))
}

/// The curve walk reads one tick ahead. Each onset sits between the last old sample and the first new one.
fn held_curve(levels: impl Iterator<Item = (u32, f64)>, ppq: u32) -> Vec<AutoPoint> {
    let mut clip = Vec::new();
    let mut last_tick = 0;
    let ppq = f64::from(ppq);
    for (tick, level) in levels {
        let beat = if tick == 0 { 0.0 } else { (f64::from(tick) + 0.5) / ppq };
        clip.push(AutoPoint { mode: AutoMode::Hold, ..AutoPoint::new(beat, level) });
        last_tick = tick;
    }
    // Both callers supply a nonempty event lane. Its final tick must still be inside the placement.
    clip[0].flag = 0;
    let final_level = clip.last().unwrap().value;
    clip.push(AutoPoint::new((f64::from(last_tick) + 1.0) / ppq, final_level));
    clip
}

/// A control point of the control at `tick`, for tests.
#[cfg(test)]
pub fn point(s: &State, tick: u32) -> Option<i32> {
    points(s).into_iter().find(|p| p.0 == tick).map(|p| p.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{test_project, Action};
    use crate::knobs::KnobId;
    use os_ui::{Canvas, Rect};

    fn hit_rect(app: &App, a: &Action) -> Rect {
        app.hits.iter().rev().find(|h| &h.action == a).map(|h| h.rect).unwrap_or_else(|| panic!("no hit for {a:?}"))
    }

    fn choose(app: &mut App, parent: Option<&str>, label: &str) {
        app.act(Action::Events(EvAct::Menu));
        let items = &app.state.playlist.popup.as_ref().unwrap().items;
        if let Some(parent) = parent {
            let i = items.iter().position(|it| it.label == parent).unwrap();
            let j = items[i].children.iter().position(|it| it.label == label).unwrap_or_else(|| panic!("{parent} / {label}"));
            assert!(items[i].children[j].enabled, "{label}");
            app.act(Action::PlPopup(i));
            app.act(Action::PlPopupSub(j));
        } else {
            let i = items.iter().position(|it| it.label == label).unwrap_or_else(|| panic!("{label}"));
            assert!(items[i].enabled, "{label}");
            app.act(Action::PlPopup(i));
        }
    }

    #[test]
    fn center_event_editor_follows_the_pattern_playhead_without_editing_values() {
        use crate::app::Shown;
        use crate::keys::Key;
        use crate::views::events::{graph, x_of};
        use os_model::target::TEMPO;

        let mut app = App::new(None);
        let mut project = test_project();
        project.patterns[0].length = Some(768);
        app.state.session.project = crate::locked::Locked::new(project);
        app.edit_events(TEMPO, "Tempo", 0.5, None);
        let original = [(0, 130_000), (288, 600_000), (672, 160_000)];
        for (tick, value) in original {
            set_value(&mut app.state, tick, value);
        }
        app.state.events.sel = Some((0, 400));
        app.state.events.px_per_beat = 120.0;
        let history = app.state.session.history.at();
        let clock = |project: &os_model::Project| {
            let mut engine = os_engine::Engine::new(project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Pattern(1));
            (0..700).map(|_| {
                let (_, _, frame, _, length) = engine.next_tick().unwrap();
                (frame, length, engine.tempo())
            }).collect::<Vec<_>>()
        };
        let before = clock(&app.state.session.project);
        assert_eq!((before[288].2, before[289].1), (600.0, 50));
        let mut canvas = Canvas::new(1920, 1080, 1.0).unwrap();
        app.show_playback(Shown { playing: true, tick: 620.0, ..Shown::default() });
        app.paint(&mut canvas, None);
        choose(&mut app, None, "Center");
        let after = clock(&app.state.session.project);
        assert_eq!((after[288].2, after[289].1), (600.0, 50));
        assert_eq!(after, before);
        assert!((x_of(&app.state, 620.0) - graph(&app.state).cx()).abs() < 0.01);
        assert_eq!(app.state.events.sel, Some((0, 400)));
        assert_eq!(app.state.session.history.at(), history);

        choose(&mut app, None, "Center levels");
        let transformed = clock(&app.state.session.project);
        assert_eq!(transformed[288].2, 462.0);
        assert!((64..=65).contains(&transformed[289].1));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(clock(&app.state.session.project), before);

        let mut clip = os_model::Clip::new(1200, 384, 0, os_model::ClipSource::Pattern(1));
        clip.window = Some((384.0, 768.0));
        crate::playlist::arr_mut(&mut app.state.session).clips.push(clip);
        app.set_detached(Win::Events, true);
        let mut surface = Canvas::new(820, 360, 1.0).unwrap();
        app.show_playback(Shown { playing: true, tick: 1480.0, song: true, ..Shown::default() });
        app.paint_detached(Win::Events, &mut surface);
        app.key_on(Some(Win::Events), &Key::Character("0".into()), false, false);
        let (x, y) = app.on_surface(Win::Events, |app| {
            let viewport = graph(&app.state);
            assert!((x_of(&app.state, 664.0) - viewport.cx()).abs() < 0.01);
            (viewport.cx() as usize, viewport.y as usize + 8)
        });
        app.paint_detached(Win::Events, &mut surface);
        let centered = surface.pixmap.pixels()[y * 820 + x];
        app.show_playback(Shown { playing: true, tick: 1484.0, song: true, ..Shown::default() });
        app.paint_detached(Win::Events, &mut surface);
        assert_ne!(surface.pixmap.pixels()[y * 820 + x], centered, "the marker moves with the current pattern position");
        assert_eq!(app.state.session.history.at(), history);
        assert_eq!(points(&app.state), original);
    }

    #[test]
    fn event_keyboard_zoom_keeps_the_tick_at_the_cursor() {
        use crate::keys::{Key, NamedKey};
        use crate::views::events::{graph, tick_at};
        use os_model::target::{MAIN_VOLUME, TEMPO};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(MAIN_VOLUME, "Main volume", 0.8, None);
        set_value(&mut app.state, 80, 10000);
        app.state.events.scroll = 25.0;
        app.edit_events_window(TEMPO, "Tempo", 0.5, None);
        set_value(&mut app.state, 236, 600_000);
        app.state.events.scroll = 140.0;
        app.state.events.px_per_beat = 96.0;
        app.state.events.sel = Some((214, 240));
        app.set_detached(Win::Events, true);
        let mut canvas = Canvas::new(820, 360, 1.0).unwrap();
        app.paint_detached(Win::Events, &mut canvas);
        let (x, y) = app.on_surface(Win::Events, |app| {
            let g = graph(&app.state);
            (g.x + 96.0, g.cy())
        });
        app.on_surface(Win::Events, |app| app.mouse_move(x, y));
        let read_tick = |app: &mut App| app.on_surface(Win::Events, |app| tick_at(&app.state, x));
        assert_eq!(read_tick(&mut app), 236.0);
        let history = app.state.session.history.at();
        let up = Key::Named(NamedKey::PageUp);
        let down = Key::Named(NamedKey::PageDown);

        app.key_on(Some(Win::Events), &up, false, false);
        assert_eq!(app.state.events.px_per_beat, 144.0);
        assert!((read_tick(&mut app) - 236.0).abs() < 1e-6, "the event stays under the cursor");
        assert_eq!(app.state.events.scroll, 172.0);
        app.on_surface(Win::Events, |app| app.mouse_move(x, graph(&app.state).y - 8.0));
        app.key_on(Some(Win::Events), &down, false, false);
        assert_eq!((app.state.events.px_per_beat, app.state.events.scroll), (96.0, 140.0));
        for _ in 0..10 {
            app.key_on(Some(Win::Events), &up, false, false);
        }
        assert_eq!(app.state.events.px_per_beat, ZOOM.1);
        assert!((read_tick(&mut app) - 236.0).abs() < 1e-6);
        for _ in 0..20 {
            app.key_on(Some(Win::Events), &down, false, false);
        }
        assert_eq!((app.state.events.px_per_beat, app.state.events.scroll), (ZOOM.0, 0.0));
        assert_eq!(app.state.events_back.as_ref().unwrap().scroll, 25.0);
        assert_eq!(app.state.events.sel, Some((214, 240)));
        assert_eq!(app.state.session.history.at(), history);
        assert_eq!(points(&app.state), [(236, 600_000)]);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(80, 10000)]);

        let mut engine = os_engine::Engine::new(&app.state.session.project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Pattern(1));
        for _ in 0..236 {
            engine.next_tick().unwrap();
        }
        assert_eq!(engine.tempo(), 130.0);
        assert_eq!(engine.next_tick().unwrap().1, 236.0);
        assert_eq!(engine.tempo(), 600.0);
        assert_eq!(engine.next_tick().unwrap().4, 50);
    }

    #[test]
    fn event_editor_tools_and_detached_view() {
        use os_model::target;
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(target::MAIN_VOLUME, "Main volume", 0.8, None);
        choose(&mut app, Some("Snap"), "1/4 beat");
        choose(&mut app, None, "Auto smoothing");
        let mut c = Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut c, None);
        let g = hit_rect(&app, &Action::Events(EvAct::Graph));
        let at = |app: &mut App, tick: f64, level| {
            app.mouse_move(crate::views::events::x_of(&app.state, tick) + 0.01, g.bottom() - level * g.h);
        };
        at(&mut app, 0.0, 0.25);
        app.mouse_down();
        at(&mut app, 24.0, 0.75);
        at(&mut app, 48.0, 0.25);
        app.mouse_up();
        assert_eq!(points(&app.state), [(0, 4000), (24, 8000), (48, 4000)]);
        app.state.events.sel = Some((0, 25));
        choose(&mut app, None, "Trim selection");
        assert_eq!(points(&app.state), [(0, 4000), (24, 8000)]);
        choose(&mut app, None, "Center levels");
        assert_eq!(points(&app.state), [(0, 6000), (24, 10000)]);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(points(&app.state), [(0, 4000), (24, 8000), (48, 4000)]);
        app.state.events.sel = Some((24, 48));
        choose(&mut app, Some("Time markers"), "Add marker at selection");
        choose(&mut app, Some("Time markers"), "Marker 1 · tick 24");
        assert_eq!(app.state.events.scroll, 24.0);

        app.edit_events_window(target::MAIN_PITCH, "Main pitch", 0.5, None);
        choose(&mut app, Some("View"), "Detached");
        assert_eq!(app.detached_windows(), [Win::Events]);
        let mut surface = Canvas::new(800, 350, 1.0).unwrap();
        app.paint_detached(Win::Events, &mut surface);
        app.on_surface(Win::Events, |app| {
            let g = hit_rect(app, &Action::Events(EvAct::Graph));
            assert_eq!((g.x, g.y, g.w), (52.0, 82.0, 740.0));
            choose(app, Some("View"), "Show other event editor");
            choose(app, Some("View"), "Detached");
        });
        assert!(app.detached_windows().is_empty());
        assert_eq!(app.state.events.target, target::MAIN_VOLUME);
    }

    #[test]
    fn event_editor_keys_stay_on_the_focused_surface() {
        use crate::keys::Key;
        use os_model::target::{MAIN_PITCH, MAIN_VOLUME};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.z.clear();
        app.edit_events(MAIN_VOLUME, "Main volume", 0.8, None);
        set(&mut app.state, 0, 0.25);
        app.state.events.sel = Some((0, 48));
        let cut = Key::Character("x".into());
        let copy = Key::Character("c".into());
        let paste = Key::Character("v".into());
        app.key_on(None, &copy, true, false);
        let clipboard = app.state.events.clipboard.clone();
        assert!(clipboard.is_some());

        app.edit_events_window(MAIN_PITCH, "Main pitch", 0.5, None);
        set(&mut app.state, 24, 0.75);
        app.state.events.sel = Some((0, 48));
        app.set_detached(Win::Events, true);
        let mut surface = Canvas::new(720, 320, 1.0).unwrap();
        app.paint_detached(Win::Events, &mut surface);
        app.key_on(None, &cut, true, false);
        assert_eq!(points(&app.state), [(24, 600)]);
        assert_eq!(app.state.events.clipboard, clipboard);

        // The OS can focus the detached editor without changing the main window's floating order.
        app.state.raise(Win::Mixer);
        app.key_on(Some(Win::Events), &cut, true, false);
        assert!(points(&app.state).is_empty());
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(0, 4000)]);
        let data = app.state.events.clipboard.as_ref().unwrap();
        assert_eq!((data.points.as_slice(), data.length), (&[(24, 0.75)][..], 48));

        app.on_surface(Win::Events, |app| choose(app, Some("View"), "Show other event editor"));
        assert_eq!(app.state.events.target, MAIN_VOLUME);
        app.state.events.sel = Some((96, 144));
        app.on_surface(Win::Events, |app| choose(app, Some("View"), "Detached"));
        app.set_detached(Win::Mixer, true);
        app.key_on(Some(Win::Mixer), &cut, true, false);
        assert_eq!(points(&app.state), [(0, 4000)]);
        app.key_on(None, &paste, true, false);
        assert_eq!(points(&app.state), [(0, 4000), (120, 12000)]);
        assert!(points_of(&app.state, MAIN_PITCH).is_empty());
    }

    #[test]
    fn event_editor_file_dialogs_keep_their_editor_and_export_snapshot() {
        use crate::dialog::{self, Body, Reply};
        use os_model::target::{MAIN_PITCH, MAIN_VOLUME};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(MAIN_VOLUME, "Main volume", 0.8, None);
        set(&mut app.state, 0, 0.25);
        set(&mut app.state, 24, 0.75);
        app.state.events.sel = Some((0, 48));
        app.events_cmd(EvCmd::Copy);
        let clipboard = app.state.events.clipboard.clone();
        let path = std::env::temp_dir().join(format!("os_event_dialog_{}.lemonevents", std::process::id()));
        let begin = |app: &mut App, label: &str| {
            dialog::fake::live(true);
            choose(app, Some("File"), label);
            dialog::fake::live(false);
            let Body::File(dlg) = app.state.dialogs.pop().expect("file dialog").body else { panic!("file dialog") };
            app.modal_changed();
            dlg.then
        };
        let save = begin(&mut app, "Save event data as...");
        app.edit_events_window(MAIN_PITCH, "Main pitch", 0.5, None);
        set(&mut app.state, 0, 0.5);
        app.state.events.sel = Some((0, 48));
        app.dialog_done(save, Reply::File(Some(path.clone())));
        let data: EventFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(data.points, [(0, 0.25), (24, 0.75)]);
        assert_eq!(points(&app.state), [(0, 0)]);
        assert_eq!(app.state.events.clipboard, clipboard);

        app.set_detached(Win::Events, true);
        let open = app.on_surface(Win::Events, |app| begin(app, "Open event data..."));
        // A different editor can be opened on the exact same pattern, target and selection.
        app.edit_events_window(MAIN_PITCH, "Main pitch", 0.5, None);
        app.state.events.sel = Some((0, 48));
        app.dialog_done(open, Reply::File(Some(path.clone())));
        assert_eq!(points(&app.state), [(0, 0)]);
        assert_eq!(app.state.events.clipboard, clipboard);

        let open = app.on_surface(Win::Events, |app| begin(app, "Open event data..."));
        app.state.set_pattern(2);
        app.dialog_done(open, Reply::File(Some(path.clone())));
        assert!(points(&app.state).is_empty());
        app.state.set_pattern(1);
        assert_eq!(points(&app.state), [(0, 0)]);

        let open = app.on_surface(Win::Events, |app| begin(app, "Open event data..."));
        app.dialog_done(open, Reply::File(Some(path.clone())));
        std::fs::remove_file(path).unwrap();
        assert_eq!(points(&app.state), [(0, -600), (24, 600)]);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(0, 4000), (24, 12000)]);
        assert_eq!(app.state.events.clipboard, clipboard);
    }

    #[test]
    fn event_editor_selection_and_clipboard_follow_timebase_and_undo() {
        use os_model::target::{MAIN_PITCH, MAIN_VOLUME};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.session.project.get_mut().ppq = 96;
        crate::control_ui::settle_ids(&mut app.state);
        app.edit_events(MAIN_VOLUME, "Main volume", 0.8, None);
        set(&mut app.state, 36, 0.75);
        app.state.events.sel = Some((24, 72));
        app.state.events.scroll = 12.5;
        app.events_cmd(EvCmd::Copy);

        app.edit_events_window(MAIN_PITCH, "Main pitch", 0.5, None);
        app.set_detached(Win::Events, true);
        set(&mut app.state, 96, 0.25);
        app.state.events.sel = Some((96, 144));
        app.state.events.scroll = 34.5;
        let request = EventImport::for_editor(&app.state);

        let check = |app: &App, scale: u32| {
            let s = &app.state;
            let back = s.events_back.as_ref().unwrap();
            assert_eq!(u32::from(s.session.project.ppq), 96 * scale);
            assert_eq!((s.events.target, back.target), (MAIN_PITCH, MAIN_VOLUME));
            assert_eq!(s.events.sel, Some((96 * scale, 144 * scale)));
            assert_eq!(back.sel, Some((24 * scale, 72 * scale)));
            assert_eq!(s.events.scroll, 34.5 * f64::from(scale));
            assert_eq!(back.scroll, 12.5 * f64::from(scale));
            let data = s.events.clipboard.as_ref().unwrap();
            assert_eq!(u32::from(data.ppq), 96 * scale);
            assert_eq!((data.points.as_slice(), data.length), (&[(12 * scale, 0.75)][..], 48 * scale));
            assert_eq!(data.raw.as_ref().unwrap().values, [12000]);
            assert!(back.clipboard.is_none());
            assert_eq!(points(s), [(96 * scale, -600)]);
            assert_eq!(points_of(s, MAIN_VOLUME), [(36 * scale, 12000)]);
            assert_eq!(request.clone().at_ppq(s.session.project.ppq), EventImport::for_editor(s));
        };

        app.set_timebase(192);
        check(&app, 2);
        app.on_surface(Win::Events, |app| app.events_cmd(EvCmd::Paste));
        assert_eq!(points(&app.state), [(216, 600)]);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(72, 12000)]);

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::history::PROJECT_SETTINGS));
        check(&app, 1);
    }

    #[test]
    fn event_editors_follow_both_rack_and_mixer_targets() {
        use crate::control::Command;
        use os_model::target::{channel, mixer, CHANNEL_VOLUME, MIXER_VOLUME};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        crate::control_ui::settle_ids(&mut app.state);
        let rack_id = app.state.session.project.channels[2].id.0;
        let mixer_id = app.state.session.project.mixer[1].id.0;
        app.edit_events(channel(2, CHANNEL_VOLUME), "Channel volume", 0.8, None);
        set_value(&mut app.state, 0, 20_000);
        app.state.events.sel = Some((0, 12));
        app.events_cmd(EvCmd::Copy);
        app.edit_events_window(mixer(1, MIXER_VOLUME), "Mixer volume", 0.8, None);
        app.set_detached(Win::Events, true);
        let command = Command::MoveChannel { channel: rack_id, row: 1 };
        crate::control_ui::command(&mut app.state, command.name(), None, vec![command]).unwrap();
        assert_eq!(app.state.events_back.as_ref().map(|e| e.target), Some(channel(1, CHANNEL_VOLUME)));

        app.on_surface(Win::Events, |app| choose(app, Some("View"), "Show other event editor"));
        app.state.events.sel = Some((24, 48));
        app.on_surface(Win::Events, |app| choose(app, None, "Paste"));
        assert_eq!(points(&app.state), [(0, 20_000), (24, 20_000)]);
        crate::mixer::run(&mut app, crate::mixer::MCmd::MoveRight(1));
        assert_eq!(app.state.session.project.mixer[2].id.0, mixer_id);
        assert_eq!(app.state.events_back.as_ref().map(|e| e.target), Some(mixer(2, MIXER_VOLUME)));

        let command = Command::DeleteChannel { channel: rack_id };
        crate::control_ui::command(&mut app.state, command.name(), None, vec![command]).unwrap();
        assert!(app.state.shown(Win::Events));
        assert_eq!(app.state.events.target, mixer(2, MIXER_VOLUME));
        assert!(app.state.events_back.is_none());
    }

    #[test]
    fn insert_current_value_captures_live_midi_tempo_in_the_active_editor() {
        use crate::midi_in::{self, Ev};
        use crate::remote::{RAct, RCmd};
        use os_model::target::{MAIN_VOLUME, TEMPO};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let device = "Event editor tempo controller";
        let settings = &app.state.session.settings;
        crate::midi_cfg::set_input(settings, device, crate::midi_cfg::InCfg { enabled: true, port: Some(7) });
        crate::midi_cfg::Switch::Remote.set(settings, true);
        crate::prefs::set_check(&crate::prefs::PICKUP, false);
        let send = |app: &mut App, level| app.midi_events(vec![Ev {
            dev: std::sync::Arc::from(device),
            msg: midi_in::parse(&[0xb1, 74, level]).unwrap(),
            at: std::time::Instant::now(),
        }]);
        app.remote_cmd(RCmd::Link(crate::typein::Target::Tempo));
        send(&mut app, 20);
        if app.state.link_box.is_some() {
            app.act(Action::Remote(RAct::Accept));
        }

        let base = 130.0;
        app.state.set_tempo(base);
        app.edit_events(TEMPO, "Tempo", crate::playlist::tempo_value(base), None);
        app.state.events.sel = Some((24, 48));
        app.edit_events_window(MAIN_VOLUME, "Main volume", 0.8, None);
        set_value(&mut app.state, 12, 6400);
        send(&mut app, 127);
        assert_eq!(app.state.tempo(), 522.0);
        choose(&mut app, Some("View"), "Show other event editor");
        assert_eq!(app.state.events.target, TEMPO);
        assert_eq!(app.state.events.value, crate::playlist::tempo_value(base));
        choose(&mut app, None, "Insert current controller value");
        assert_eq!(points(&app.state), [(24, 522_000)]);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(12, 6400)]);

        // Clear the manual tempo change without adding an Undo entry, so playback must change tempo at the event.
        app.state.set_tempo(base);
        let sample_clock = |project: &os_model::Project| {
            let mut engine = os_engine::Engine::new(project, &mut os_engine::SampleLibrary::new(None), 48_000, os_engine::PlayMode::Pattern(1));
            (0..60).map(|_| {
                let (_, _, frame, _, length) = engine.next_tick().unwrap();
                (frame, length, engine.tempo())
            }).collect::<Vec<_>>()
        };
        let before = sample_clock(&app.state.session.project);
        assert_eq!(before[23].2, base);
        assert_eq!(before[24].2, 522.0);
        assert!((230..=231).contains(&before[24].1));
        assert!((57..=58).contains(&before[25].1));

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert!(points(&app.state).is_empty());
        assert!((230..=231).contains(&sample_clock(&app.state.session.project)[25].1));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(EDIT));
        let path = std::env::temp_dir().join(format!("lemon-insert-current-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(points_of(&app.state, TEMPO), [(24, 522_000)]);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(12, 6400)]);
        assert_eq!(sample_clock(&app.state.session.project), before);
    }

    #[test]
    fn cut_needs_a_nonempty_range_and_relocates_only_its_target() {
        use crate::keys::Key;
        use os_model::target::{MAIN_VOLUME, TEMPO};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(MAIN_VOLUME, "Main volume", 0.8, None);
        set_value(&mut app.state, 12, 8000);
        app.state.events.sel = Some((0, 24));
        choose(&mut app, None, "Copy");
        let clipboard = app.state.events.clipboard.clone();
        app.edit_events_window(TEMPO, "Tempo", 0.5, None);
        let initial = [(0, 130_000), (24, 600_000), (48, 240_000), (96, 180_000)];
        for (tick, value) in initial {
            set_value(&mut app.state, tick, value);
        }
        let clock = |p: &os_model::Project| {
            let mut engine = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Pattern(1));
            (0..104).map(|_| {
                let (_, _, start, _, length) = engine.next_tick().unwrap();
                (start, length, engine.tempo())
            }).collect::<Vec<_>>()
        };
        let before = clock(&app.state.session.project);
        assert_eq!((before[24].2, before[25].1), (600.0, 50));

        let step = app.state.session.history.at();
        let cut = Key::Character("x".into());
        let cut_enabled = |s: &State| menu(s, 0.0, 0.0).items.into_iter()
            .find(|item| item.label == "Cut").unwrap().enabled;
        app.key_on(None, &cut, true, false);
        let untouched = clock(&app.state.session.project);
        assert_eq!((untouched[24].2, untouched[25].1), (600.0, 50), "Ctrl+X without a range leaves the tempo lane alone");
        assert_eq!(untouched, before);
        assert!(!cut_enabled(&app.state));
        app.state.events.sel = Some((24, 24));
        app.key_on(None, &cut, true, false);
        assert!(!cut_enabled(&app.state));
        assert_eq!(app.state.session.history.at(), step);
        assert_eq!(app.state.events.clipboard, clipboard);

        choose(&mut app, None, "Relocate events");
        app.state.events.sel = Some((24, 48));
        assert!(cut_enabled(&app.state));
        app.key_on(None, &cut, true, false);
        let expected = [(0, 130_000), (24, 240_000), (72, 180_000)];
        assert_eq!(points(&app.state), expected);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(12, 8000)]);
        assert_eq!(app.state.events.clipboard.as_ref().unwrap().raw.as_ref().unwrap().values, [600_000]);
        assert_eq!(app.state.session.history.at(), step + 1);
        let changed = clock(&app.state.session.project);
        assert_eq!((changed[24].2, changed[25].1), (240.0, 125));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(clock(&app.state.session.project), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(EDIT));

        let path = std::env::temp_dir().join(format!("lemon-event-cut-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(points_of(&app.state, TEMPO), expected);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(12, 8000)]);
        assert_eq!(clock(&app.state.session.project), changed);
    }

    #[test]
    fn event_clipboard_preserves_native_tempo_and_converts_other_targets() {
        use os_model::target::{MAIN_VOLUME, TEMPO};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(TEMPO, "Tempo", 0.5, None);
        set_value(&mut app.state, 24, 600_000);
        set_value(&mut app.state, 48, 130_000);
        app.state.events.sel = Some((20, 48));
        choose(&mut app, None, "Copy");

        app.edit_events_window(MAIN_VOLUME, "Main volume", 0.8, None);
        app.state.events.sel = Some((40, 68));
        choose(&mut app, None, "Paste");
        assert_eq!(points(&app.state), [(44, 16000)]);
        choose(&mut app, Some("View"), "Show other event editor");
        assert_eq!(app.state.events.target, TEMPO);
        app.state.events.sel = Some((80, 108));
        choose(&mut app, None, "Paste");

        let clock = |project: &os_model::Project| {
            let mut engine = os_engine::Engine::new(project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Pattern(1));
            (0..110).map(|_| {
                let (_, _, frame, _, length) = engine.next_tick().unwrap();
                (frame, length, engine.tempo())
            }).collect::<Vec<_>>()
        };
        let actual = clock(&app.state.session.project);
        assert_eq!(actual[25].1, 50);
        assert_eq!(actual[83].2, 130.0);
        assert_eq!((actual[84].2, actual[85].1), (600.0, 50));
        let copied = [(24, 600_000), (48, 130_000), (84, 600_000)];
        assert_eq!(points(&app.state), copied);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(44, 16000)]);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(points(&app.state), copied[..2]);
        assert!((230..=231).contains(&clock(&app.state.session.project)[85].1));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(EDIT));

        let path = std::env::temp_dir().join(format!("lemon-event-clipboard-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(points_of(&app.state, TEMPO), copied);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(44, 16000)]);
        assert_eq!(clock(&app.state.session.project), actual);
    }

    #[test]
    fn event_file_round_trip_preserves_exact_native_tempo_and_selection() {
        use os_model::target::TEMPO;

        let dir = std::env::temp_dir().join(format!("lemon-event-raw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Tempo.lemonevents");
        let legacy = dir.join("Normalized.lemonevents");
        let project = dir.join("Restored.lemon");
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(TEMPO, "Tempo", 0.5, None);
        let original = [(8, 110_000), (24, 600_000), (49, 300_000), (98, 180_000)];
        for (tick, value) in original {
            set_value(&mut app.state, tick, value);
        }
        let sample_clock = |project: &os_model::Project| {
            let mut engine = os_engine::Engine::new(project, &mut os_engine::SampleLibrary::new(None), 48_000, os_engine::PlayMode::Pattern(1));
            (0..110).map(|_| {
                let (_, _, frame, _, length) = engine.next_tick().unwrap();
                (frame, length, engine.tempo())
            }).collect::<Vec<_>>()
        };
        let before = sample_clock(&app.state.session.project);
        assert_eq!(before[24].2, 600.0);
        assert_eq!(before[25].1, 50);

        app.state.events.sel = Some((20, 84));
        crate::dialog::fake::answer(Some(path.clone()));
        choose(&mut app, Some("File"), "Save event data as...");
        let mut old: EventFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((old.version, old.length, old.points[0]), (1, 64, (4, 1.0)));
        assert_eq!(old.points[1].0, 29);
        assert_eq!(old.raw.take().unwrap().values, [600_000, 300_000]);
        // An older transfer contains only the normalized projection of the same selection.
        std::fs::write(&legacy, serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(erase(&mut app.state, 20, 83), 2);
        let outside = [(8, 110_000), (98, 180_000)];
        let load = |app: &mut App, path: &Path| {
            crate::dialog::fake::answer(Some(path.to_path_buf()));
            choose(app, Some("File"), "Open event data...");
        };
        load(&mut app, &legacy);
        assert_eq!(point(&app.state, 24), Some(522_000));
        let clipped = sample_clock(&app.state.session.project);
        assert_eq!(clipped[24].2, 522.0);
        assert!((57..=58).contains(&clipped[25].1));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(points(&app.state), outside);

        load(&mut app, &path);
        assert_eq!(app.state.events.sel, Some((20, 84)));
        assert_eq!(points(&app.state), original);
        assert_eq!(sample_clock(&app.state.session.project), before);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(points(&app.state), outside);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(EDIT));

        assert!(app.save_to_result(project.clone()));
        app.open(project);
        assert_eq!(points_of(&app.state, TEMPO), original);
        assert_eq!(sample_clock(&app.state.session.project), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn event_editor_files_transfer_the_curve_to_another_control() {
        use os_model::target;
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(target::MAIN_VOLUME, "Main volume", 0.8, None);
        set(&mut app.state, 0, 0.25);
        set(&mut app.state, 24, 0.75);
        app.state.events.sel = Some((0, 48));
        let path = std::env::temp_dir().join(format!("os_event_transfer_{}.lemonevents", std::process::id()));
        crate::dialog::fake::answer(Some(path.clone()));
        choose(&mut app, Some("File"), "Save event data as...");
        assert!(path.is_file());

        let send = target::send(1, 0);
        app.edit_events(send, "Bus 1 - To Master", 0.8, None);
        app.state.events.sel = Some((96, 120));
        crate::dialog::fake::answer(Some(path.clone()));
        choose(&mut app, Some("File"), "Open event data...");
        let _ = std::fs::remove_file(path);
        assert_eq!(points(&app.state), [(96, 4000), (120, 12000)]);
        assert_eq!(app.state.events.sel, Some((96, 144)));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert!(points(&app.state).is_empty());
        choose(&mut app, Some("Target"), "Main volume");
        assert_eq!(points(&app.state), [(0, 4000), (24, 12000)]);
    }

    /// A stroke puts an event on every snap unit between the mouse positions, on the straight line through them, in
    /// place of the control's events there; Erase and Delete take them away (§3, §4).
    #[test]
    fn draw_erase_and_delete() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let s = &mut app.state;
        assert!(open(s, os_model::target::channel(0, 0), "Kick - Volume", 0.5, None));
        draw(s, (0, 0.0), (96, 1.0), 24);
        assert_eq!(points(s), vec![(0, 0), (24, 3200), (48, 6400), (72, 9600), (96, 12800)]);
        draw(s, (30, 0.5), (30, 0.5), 24);
        assert_eq!(point(s, 24), Some(6400), "on the snap");
        assert_eq!(erase(s, 40, 80), 2);
        s.events.sel = Some((0, 30));
        assert_eq!(delete(s), 2);
        assert_eq!(points(s), vec![(96, 12800)]);
        s.events.sel = None;
        s.session.project.get_mut().channels[0].volume = 0.625;
        insert_value(s);
        assert_eq!(point(s, 0), Some(8000), "the channel's current volume");
        // Copy and paste: the selection's events from its start, pasted over the stretch they cover.
        draw(s, (24, 0.25), (48, 0.5), 24);
        s.events.sel = Some((24, 72));
        assert!(copy(s));
        s.events.sel = Some((192, 200));
        piano::set_control(&mut s.session, 0, 0, 200, 1);
        assert!(paste(s));
        assert_eq!(points(s).iter().filter(|p| p.0 >= 192).copied().collect::<Vec<_>>(), vec![(192, 3200), (216, 6400)]);
        assert_eq!(s.events.sel, Some((192, 240)));
        s.events.sel = None;
        assert_eq!(delete(s), 6, "every event without a selection");
        // Another control's events stay.
        piano::set_control(&mut s.session, 1, 0, 0, 100);
        assert_eq!(delete(s), 0);
        assert_eq!(piano::controls(&s.session).len(), 1);
        // A mixer track's pan keeps its own unit.
        assert!(open(s, os_model::target::mixer(1, os_model::target::MIXER_PAN), "Insert 1 - Pan", 0.5, None));
        draw(s, (0, 0.0), (0, 0.0), 24);
        assert_eq!(points(s), vec![(0, -6400)]);
        assert!(open(s, os_model::target::MAIN_VOLUME, "Main volume", 0.5, None));
        draw(s, (0, 0.4), (0, 0.4), 24);
        assert_eq!(points(s), vec![(0, 6400)]);
    }

    /// Interpolate, Duplicate, Insert and Delete space (spec §1, §4).
    #[test]
    fn interpolate_duplicate_and_space() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let s = &mut app.state;
        assert!(open(s, os_model::target::channel(0, 0), "Kick - Volume", 0.5, None));
        for t in [0, 24, 48, 72, 96] {
            set(s, t, 0.25);
        }
        assert_eq!(interpolate(s, (0, 0.0), (96, 1.0), false), 5);
        assert_eq!(points(s), vec![(0, 0), (24, 3200), (48, 6400), (72, 9600), (96, 12800)]);
        assert_eq!(interpolate(s, (0, 0.0), (96, 1.0), true), 5);
        assert_eq!(point(s, 48), Some(6400), "smooth: the middle is the same");
        assert_eq!(point(s, 24), Some(1875), "smooth: a slower start");
        assert_eq!(interpolate(s, (200, 0.0), (300, 1.0), false), 0, "no events under it");

        s.events.sel = Some((0, 48));
        assert!(duplicate(s));
        assert_eq!(points(s), vec![(0, 0), (24, 1875), (48, 0), (72, 1875), (96, 12800)]);
        assert_eq!(s.events.sel, Some((48, 96)));
        assert!(space(s, true), "insert space");
        assert_eq!(points(s), vec![(0, 0), (24, 1875), (96, 0), (120, 1875), (144, 12800)]);
        s.events.sel = Some((0, 96));
        assert!(space(s, false), "delete space");
        assert_eq!(points(s), vec![(0, 0), (24, 1875), (48, 12800)]);
        s.events.sel = None;
        assert!(!space(s, true), "needs a selection");
    }

    #[test]
    fn erase_and_spline_interpolation_use_exact_tempo_event_ticks_with_beat_snap() {
        use os_model::target::{MAIN_VOLUME, TEMPO};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        assert_eq!(app.state.session.project.ppq, 96);
        app.edit_events(TEMPO, "Tempo", 0.5, None);
        choose(&mut app, Some("Snap"), "Beat");
        assert_eq!(unit(&app.state, false), 96);
        let original = [(24, 90_000), (31, 138_000), (37, 400_000), (43, 300_000), (55, 394_000), (72, 122_000)];
        for (tick, value) in original {
            set_value(&mut app.state, tick, value);
        }
        piano::set_control(&mut app.state.session, (MAIN_VOLUME >> 16) as u16, MAIN_VOLUME as u16, 37, 9600);

        let clock = |project: &os_model::Project| {
            let mut e = os_engine::Engine::new(project, &mut os_engine::SampleLibrary::new(None), 48_000, os_engine::PlayMode::Pattern(1));
            (0..80).map(|i| {
                let (_, tick, frame, _, len) = e.next_tick().unwrap();
                assert_eq!(tick, f64::from(i));
                (frame, len, e.tempo())
            }).collect::<Vec<_>>()
        };
        let before = clock(&app.state.session.project);
        assert_eq!(before[43].2, 300.0);
        assert_eq!(before[44].1, 100);
        let mut c = Canvas::new(1920, 1080, 1.0).unwrap();
        let move_to = |app: &mut App, tick: u32, level: f32| {
            let g = hit_rect(app, &Action::Events(EvAct::Graph));
            app.mouse_move(crate::views::events::x_of(&app.state, f64::from(tick) + 0.25), g.bottom() - g.h * level);
        };

        app.act(Action::Events(EvAct::Tool(Tool::Interpolate)));
        app.paint(&mut c, None);
        move_to(&mut app, 31, 0.25);
        app.mouse_down_right();
        move_to(&mut app, 55, 0.75);
        app.mouse_up();
        let spline = points(&app.state);
        assert_eq!(spline, [(24, 90_000), (31, 138_000), (37, 175_490), (43, 266_000), (55, 394_000), (72, 122_000)]);
        let interpolated = clock(&app.state.session.project);
        assert_eq!(interpolated[43].2, 266.0);
        assert!((112..=113).contains(&interpolated[44].1));
        assert_eq!(interpolated[..32], before[..32], "earlier events and timing stay exact");
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(points(&app.state), original);
        assert_eq!(clock(&app.state.session.project), before);

        app.act(Action::Events(EvAct::Tool(Tool::Erase)));
        app.paint(&mut c, None);
        move_to(&mut app, 31, 0.5);
        app.mouse_down();
        move_to(&mut app, 43, 0.5);
        app.mouse_up();
        let erased = [(24, 90_000), (55, 394_000), (72, 122_000)];
        assert_eq!(points(&app.state), erased);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(37, 9600)]);
        let after = clock(&app.state.session.project);
        assert_eq!(after[43].2, 90.0, "playback holds the preceding off-grid tempo");
        assert!((333..=334).contains(&after[44].1));
        assert_eq!(after[55].2, 394.0, "the later point in the same beat survived");
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(EDIT));
        assert_eq!(clock(&app.state.session.project), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(EDIT));

        let path = std::env::temp_dir().join(format!("lemon-event-ticks-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(points_of(&app.state, TEMPO), erased);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(37, 9600)]);
        assert_eq!(clock(&app.state.session.project), after);
    }

    /// Tools ▸ Scale levels and LFO: the piano roll's dialogs preview on the control's events, Accept is one undo step
    /// and × puts them back (§4).
    #[test]
    fn scale_levels_and_lfo() {
        use crate::piano_dlg::{self as dlg, Tool as DTool};
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let s = &mut app.state;
        assert!(open(s, os_model::target::channel(0, 0), "Kick - Volume", 0.5, None));
        for t in [0, 24, 48] {
            set(s, t, 0.5);
        }
        set(s, 400, 0.25);
        let before = points(s);
        app.events_cmd(EvCmd::ScaleLevels);
        let s = &mut app.state;
        assert!(s.shown(Win::PianoDlg) && s.piano_dlg.on_events);
        assert_eq!(s.piano_dlg.tool.events_title(), "Events - level scaling");
        assert_eq!(points(s), before, "the settings kept: nothing changes yet");
        s.piano_dlg.levels.mult = 0.5;
        dlg::preview(s);
        assert_eq!(point(s, 24), Some(3200), "half of 50 %");
        assert_eq!(point(s, 400), Some(1600));
        assert_eq!(dlg::accept(s), "Event editor: levels scaled");
        assert!(piano::undo(s));
        assert_eq!(points(s), before, "one undo step");

        // LFO over the selection; × puts the events back.
        s.events.sel = Some((0, 96));
        app.events_cmd(EvCmd::Lfo);
        let s = &mut app.state;
        assert_eq!(s.piano_dlg.tool, DTool::Lfo);
        let lfo: Vec<(u32, i32)> = points(s).into_iter().filter(|p| p.0 < 96).collect();
        assert!(lfo.len() > 10 && lfo.windows(2).all(|w| w[0].1 != w[1].1), "an event wherever the value changes");
        assert_eq!(point(s, 400), Some(3200), "outside the selection: kept");
        app.act(crate::app::Action::CloseWin(Win::PianoDlg));
        assert_eq!(points(&app.state), before);
        // Without a selection: the first bar.
        app.state.events.sel = None;
        app.events_cmd(EvCmd::Lfo);
        let s = &mut app.state;
        let bar = 4 * u32::from(s.session.project.ppq);
        assert!(points(s).iter().filter(|p| p.0 < bar).count() > 10);
        assert_eq!(point(s, 400.max(bar)), if bar > 400 { None } else { Some(3200) });
        dlg::accept(s);
        assert!(!s.piano_dlg.session_open());
    }

    /// The Zoom tool (§3): a click zooms in about it, a drag on the stretch, a right click out; Z picks it.
    #[test]
    fn zoom_tool() {
        use crate::app::Drag;
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        assert!(open(&mut app.state, os_model::target::channel(0, 0), "Kick - Volume", 0.5, None));
        app.state.z.push(Win::Events);
        assert!(app.events_key(&crate::keys::Key::Character("z".into()), false, false));
        assert_eq!(app.state.events.tool, Tool::Zoom);
        let g = crate::views::events::graph(&app.state);
        let ppq = f64::from(app.state.session.project.ppq);
        app.state.events.sel = Some((0, 10));
        // A click: in, the tick under it stays.
        app.mouse = (g.x + 200.0, g.y + 20.0);
        let (px, at) = (app.state.events.px_per_beat, crate::views::events::tick_at(&app.state, g.x + 200.0));
        app.events_press(false, false);
        let Some(Drag::Events(st)) = app.drag.take() else { panic!("a zoom stroke") };
        app.events_release(st);
        assert_eq!(app.state.events.px_per_beat, px * ZOOM_STEP);
        assert!((crate::views::events::tick_at(&app.state, g.x + 200.0) - at).abs() < 1e-6);
        assert_eq!(app.state.events.sel, Some((0, 10)), "the selection stays");
        // A drag: on its stretch.
        app.state.events.scroll = 0.0;
        app.mouse = (g.x + 10.0, g.y + 20.0);
        app.events_press(false, false);
        let Some(Drag::Events(st)) = app.drag.take() else { panic!() };
        let to = crate::views::events::x_of(&app.state, 8.0 * ppq);
        let from = crate::views::events::tick_at(&app.state, g.x + 10.0).floor();
        app.events_drag(st, to, g.y + 20.0);
        let Some(Drag::Events(st)) = app.drag.take() else { panic!() };
        app.events_release(st);
        assert!((app.state.events.scroll - from).abs() < 1.0);
        assert!((crate::views::events::x_of(&app.state, 8.0 * ppq) - (g.x + g.w)).abs() < 1.0, "the stretch fills the graph");
        assert_eq!(app.state.events.sel, Some((0, 10)));
        // A right click: out.
        let px = app.state.events.px_per_beat;
        app.events_press(true, false);
        assert!(app.drag.is_none());
        assert!((app.state.events.px_per_beat - px / ZOOM_STEP).abs() < 1e-3);
    }

    /// Select previous / next, Relocate events and the zoom (§4).
    #[test]
    fn select_step_relocate_and_zoom() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let s = &mut app.state;
        assert!(open(s, os_model::target::channel(0, 0), "Kick - Volume", 0.5, None));
        assert!(!select_step(s, true), "needs a selection");
        s.events.sel = Some((96, 144));
        assert!(select_step(s, true));
        assert_eq!(s.events.sel, Some((144, 192)));
        assert!(select_step(s, false) && select_step(s, false));
        assert_eq!(s.events.sel, Some((48, 96)));
        assert!(select_step(s, false));
        assert_eq!(s.events.sel, Some((0, 48)), "stops at the start");
        assert!(!select_step(s, false));

        for t in [0, 24, 48, 72] {
            set(s, t, 0.25);
        }
        s.events.relocate = true;
        s.events.sel = Some((0, 48));
        assert!(copy(s));
        assert_eq!(delete(s), 2);
        assert_eq!(points(s), vec![(0, 3200), (24, 3200)], "the later events move back");
        s.events.sel = Some((24, 30));
        assert!(paste(s));
        assert_eq!(points(s), vec![(0, 3200), (24, 3200), (48, 3200), (72, 3200)], "pasted in, the event at 24 moved on");
        assert_eq!(s.events.sel, Some((24, 72)));

        let px = s.events.px_per_beat;
        zoom(s, 2.0);
        assert_eq!(s.events.px_per_beat, px * 2.0);
        let end = 96 + 8 * u32::from(s.session.project.ppq);
        s.events.sel = Some((96, end));
        assert!(zoom_selection(s));
        assert_eq!(s.events.scroll, 96.0);
        let g = crate::views::events::graph(s);
        assert!((crate::views::events::x_of(s, f64::from(end)) - (g.x + g.w)).abs() < 0.01, "the selection fills the graph");

        // The keys.
        s.events.sel = Some((0, 48));
        app.state.z.push(Win::Events);
        assert!(app.events_key(&crate::keys::Key::Named(crate::keys::NamedKey::ArrowRight), true, false));
        assert_eq!(app.state.events.sel, Some((48, 96)));
        assert_eq!(app.events_cmd(EvCmd::Relocate).as_deref(), Some("Relocate events off"));
    }

    /// The clip follows the events: a ramp recorded every 4 ticks becomes one straight line ending on the last event
    /// (§5, §6).
    #[test]
    fn clip_points_follow_the_events() {
        let pts: Vec<(u32, i32)> = (0..=24).map(|k| (k * 4, k as i32 * 400)).collect();
        let c = clip_points(&pts, (0.0, 9600.0), 96, 0.5, CLIP_TOLERANCE);
        let at: Vec<(f64, f64)> = c.iter().map(|p| (p.beat, p.value)).collect();
        assert_eq!(at, vec![(0.0, 0.0), (1.0, 1.0)]);
        // A late first event: the control's level until a tick before it.
        let c = clip_points(&[(96, 0), (192, 9600)], (0.0, 9600.0), 96, 0.5, CLIP_TOLERANCE);
        let at: Vec<(f64, f64)> = c.iter().map(|p| (p.beat, p.value)).collect();
        assert_eq!(at, vec![(0.0, 0.5), (95.0 / 96.0, 0.5), (1.0, 0.0), (2.0, 1.0)]);
        assert!(clip_points(&[], (0.0, 1.0), 96, 0.5, CLIP_TOLERANCE).is_empty());
    }

    #[test]
    fn exact_tempo_conversion_preserves_in_range_events_and_pcm() {
        use crate::playlist::{self as pl, PGeom, PlTool};
        use os_model::target::TEMPO;
        use os_model::{Clip, ClipSource, TempoRange};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let dir = std::env::temp_dir().join(format!("lemon-exact-tempo-conversion-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("Constant.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 48_000, &vec![0.25; 192_000]).unwrap();
        pl::add_audio_clip(&mut app.state, wave.to_str().unwrap(), 0, 0).unwrap();
        pl::arr_mut(&mut app.state.session).clips.push(Clip::new(0, 192, 1, ClipSource::Pattern(1)));
        app.edit_events(TEMPO, "Tempo", pl::tempo_value(130.0), None);
        let original = [(12, 240_000), (24, 300_123), (36, 200_000)];
        for (tick, value) in original {
            set_value(&mut app.state, tick, value);
        }
        let render = |p: &os_model::Project| {
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            (0..52).map(|_| {
                let (audio, _, start, _, length) = e.next_tick().unwrap();
                let samples = audio.to_vec();
                (start, length, e.tempo(), samples)
            }).collect::<Vec<_>>()
        };
        let before = render(&app.state.session.project);
        assert_eq!((before[11].2, before[12].2, before[13].1), (130.0, 240.0, 125));
        assert!(before[40].3.iter().any(|&sample| sample != 0.0));

        choose(&mut app, Some("Conversion sensitivity"), "Exact");
        choose(&mut app, None, "Turn into automation clip");
        assert!(points_of(&app.state, TEMPO).is_empty());
        let auto = &app.state.session.project.automations[0];
        assert_eq!(auto.tempo_range, TempoRange::LEGACY);
        let source = ClipSource::Channel(auto.channel);
        assert_eq!(app.state.playlist.source, Some(source));

        app.state.z = vec![Win::Playlist];
        app.state.playlist_bar_w = 384.0;
        app.state.playlist.snap = crate::snap::EditorSnap::Grid(pl::Snap::Beat);
        let mut canvas = Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        app.act(Action::PlTool(PlTool::Draw));
        let g = PGeom::new(&app.state, app.pl_grid().unwrap());
        app.mouse_move(g.x_of(0.0) + 1.0, g.y_of(2) + 10.0);
        app.mouse_down();
        app.mouse_up();
        assert!(pl::clips(&app.state.session).iter().any(|clip| clip.source == source && clip.position == 0));
        let after = render(&app.state.session.project);
        assert_eq!((after[11].2, after[12].2, after[13].1), (130.0, 240.0, 125));
        assert_eq!(after, before);
        assert!(crate::history_ui::undo(&mut app.state).is_some()); // Placement.
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        assert_eq!(points_of(&app.state, TEMPO), original);
        assert_eq!(render(&app.state.session.project), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        assert!(crate::history_ui::redo(&mut app.state).is_some());

        let path = dir.join("Exact Tempo.lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path);
        assert_eq!(app.state.session.project.automations[0].tempo_range, TempoRange::LEGACY);
        assert_eq!(render(&app.state.session.project), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exact_main_volume_conversion_preserves_off_grid_placement_audio() {
        use crate::playlist::{self as pl, PGeom, PlTool};
        use os_model::target::MAIN_VOLUME;
        use os_model::{Clip, ClipSource};

        const START: u32 = 37;
        let mut app = App::new(None);
        let mut project = test_project();
        project.ppq = 100;
        app.state.session.project = crate::locked::Locked::new(project);
        let dir = std::env::temp_dir().join(format!("lemon-exact-main-volume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("Constant.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 48_000, &vec![0.25; 192_000]).unwrap();
        pl::add_audio_clip(&mut app.state, wave.to_str().unwrap(), 0, 0).unwrap();
        pl::arr_mut(&mut app.state.session).clips.push(Clip::new(START, 120, 1, ClipSource::Pattern(1)));
        let start_level = f64::from(app.state.knob(KnobId::MasterVol));
        app.edit_events(MAIN_VOLUME, "Main Volume", start_level, None);
        let original = [(11, 6_400), (23, 3_200), (49, 11_111)];
        for (tick, value) in original {
            set_value(&mut app.state, tick, value);
        }
        let render = |p: &os_model::Project| {
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            (0..104).map(|_| {
                let (audio, _, start, _, length) = e.next_tick().unwrap();
                (start, length, audio.to_vec())
            }).collect::<Vec<_>>()
        };
        let before = render(&app.state.session.project);
        assert!(before[46].2.iter().any(|&sample| sample != 0.0));
        assert_ne!(before[46].2[0], before[50].2[0], "the arranged pattern changes the heard gain");

        choose(&mut app, Some("Conversion sensitivity"), "Exact");
        choose(&mut app, None, "Turn into automation clip");
        let source = app.state.playlist.source.unwrap();
        assert!(points_of(&app.state, MAIN_VOLUME).is_empty());

        app.state.z = vec![Win::Playlist];
        app.state.playlist_bar_w = 400.0;
        app.state.playlist.snap = crate::snap::EditorSnap::Grid(pl::Snap::None);
        let mut canvas = Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        app.act(Action::PlTool(PlTool::Draw));
        let g = PGeom::new(&app.state, app.pl_grid().unwrap());
        app.mouse_move(g.x_of(START as f32) + 0.25, g.y_of(2) + 10.0);
        app.mouse_down();
        app.mouse_up();
        assert!(pl::clips(&app.state.session).iter().any(|clip| clip.source == source && clip.position == START));
        let after = render(&app.state.session.project);
        for (tick, (got, expected)) in after.iter().zip(&before).enumerate() {
            assert!(got == expected, "PCM differs at project tick {tick} (last sample {} vs {})", got.2.last().unwrap(), expected.2.last().unwrap());
        }
        assert!(crate::history_ui::undo(&mut app.state).is_some()); // Placement.
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        assert_eq!(points_of(&app.state, MAIN_VOLUME), original);
        assert_eq!(render(&app.state.session.project), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        assert!(crate::history_ui::redo(&mut app.state).is_some());

        let path = dir.join("Exact Main Volume.lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path);
        assert_eq!(render(&app.state.session.project), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exact_channel_pitch_conversion_keeps_held_notes_sample_identical() {
        use crate::playlist::{self as pl, PGeom, PlTool};
        use os_model::target::{self, CHANNEL_PITCH};
        use os_model::{Clip, ClipSource, Note};

        let mut app = App::new(None);
        let dir = std::env::temp_dir().join(format!("lemon-exact-channel-pitch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("Tone.wav");
        let tone: Vec<_> = (0..48_000).flat_map(|frame| {
            let v = 0.25 * (frame as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin();
            [v, v]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 48_000, &tone).unwrap();
        let mut project = test_project();
        let channel = &mut project.channels[0];
        channel.sample_path = Some(wave.to_str().unwrap().to_owned());
        channel.pitch_cents = 17;
        channel.misc.pitch_range = 12;
        let word = target::channel(channel.index, CHANNEL_PITCH);
        project.patterns[0].notes.push(Note { length: 140, ..Note::step(channel.index, 0) });
        app.state.session.project = crate::locked::Locked::new(project);
        pl::arr_mut(&mut app.state.session).clips.push(Clip::new(0, 144, 0, ClipSource::Pattern(1)));
        let range = target::point_range(target::decode(word)).unwrap();
        app.edit_events(word, "Pitch", level(range, 17), None);
        let original = [(12, 100), (24, -235), (36, 703)];
        for (tick, value) in original {
            set_value(&mut app.state, tick, value);
        }
        let render = |p: &os_model::Project| {
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            (0..84).map(|_| {
                let (audio, _, frame, _, length) = e.next_tick().unwrap();
                (frame, length, audio.to_vec())
            }).collect::<Vec<_>>()
        };
        let before = render(&app.state.session.project);
        assert!(before[46].2.iter().any(|&sample| sample.abs() > 0.05));

        choose(&mut app, Some("Conversion sensitivity"), "Exact");
        choose(&mut app, None, "Turn into automation clip");
        let source = app.state.playlist.source.unwrap();
        assert!(points_of(&app.state, word).is_empty());
        app.state.z = vec![Win::Playlist];
        app.state.playlist_bar_w = 384.0;
        app.state.playlist.snap = crate::snap::EditorSnap::Grid(pl::Snap::Beat);
        let mut canvas = Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        app.act(Action::PlTool(PlTool::Draw));
        let g = PGeom::new(&app.state, app.pl_grid().unwrap());
        app.mouse_move(g.x_of(0.0) + 1.0, g.y_of(1) + 10.0);
        app.mouse_down();
        app.mouse_up();
        assert!(pl::clips(&app.state.session).iter().any(|clip| clip.source == source && clip.position == 0));
        let after = render(&app.state.session.project);
        for (tick, (got, expected)) in after.iter().zip(&before).enumerate() {
            assert!(got == expected, "pitch PCM differs at tick {tick} (last sample {} vs {})", got.2.last().unwrap(), expected.2.last().unwrap());
        }
        assert!(crate::history_ui::undo(&mut app.state).is_some()); // Placement.
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        assert_eq!(points_of(&app.state, word), original);
        assert_eq!(render(&app.state.session.project), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        assert!(crate::history_ui::redo(&mut app.state).is_some());

        let path = dir.join("Exact pitch.lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path);
        let channel = &app.state.session.project.channels[0];
        assert_eq!((channel.pitch_cents, channel.misc.pitch_range), (17, 12));
        assert_eq!(render(&app.state.session.project), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn converting_tempo_above_the_legacy_range_preserves_frames_undo_and_reopen() {
        use crate::control::Command;
        use os_model::target::{MAIN_VOLUME, TEMPO};
        use os_model::{Clip, ClipSource, TempoRange};

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        crate::playlist::arr_mut(&mut app.state.session).clips.push(Clip::new(0, 96, 0, ClipSource::Pattern(1)));
        app.edit_events(TEMPO, "Tempo", 0.5, None);
        let original = [(12, 600_000), (24, 547_321), (36, 400_000)];
        for (tick, value) in original {
            set_value(&mut app.state, tick, value);
        }
        piano::set_control(&mut app.state.session, (MAIN_VOLUME >> 16) as u16, MAIN_VOLUME as u16, 12, 8000);
        let measure = |project: &os_model::Project, from| {
            let mut engine = os_engine::Engine::new(project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            engine.seek_tick(from);
            (from..48).map(|_| {
                let frames = engine.next_tick().unwrap().4;
                (engine.tempo(), frames)
            }).collect::<Vec<_>>()
        };
        let reference = measure(&app.state.session.project, 0);
        assert_eq!(reference[13], (600.0, 50));
        assert_eq!(reference[26].0, 547.321);
        assert_eq!(reference[37], (400.0, 75));

        choose(&mut app, None, "Turn into automation clip");
        assert!(!app.state.shown(Win::Events));
        assert!(points_of(&app.state, TEMPO).is_empty());
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        assert_eq!(points_of(&app.state, TEMPO), original);
        assert!(app.state.session.project.automations.is_empty());
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(TURN_INTO_CLIP));
        let source = &app.state.session.project.automations[0];
        let range = TempoRange::new(10_000, 600_000).unwrap();
        assert_eq!(source.tempo_range, range);
        assert_eq!(crate::playlist::value_text(&app.state, source.channel, 1.0), "600.000 BPM");
        let unit = crate::edit::playlist::PointUnit::Bpm(range);
        assert_eq!(crate::edit::playlist::parse_point_value(unit, "600 BPM"), Some(1.0));
        assert_eq!(crate::edit::playlist::parse_point_value(unit, "60%"), Some(0.6));
        let id = app.state.session.project.channel(source.channel).unwrap().id.0;
        let add = Command::AddClip { track: 2, position: 0, length: Some(96), pattern: None, channel: Some(id) };
        crate::control_ui::command(&mut app.state, add.name(), None, vec![add]).unwrap();
        assert_eq!(measure(&app.state.session.project, 0), reference);
        for from in [12, 21, 36] {
            assert_eq!(measure(&app.state.session.project, from), reference[from as usize..]);
        }

        crate::playlist::automation_channel(&mut app.state, TEMPO, "Legacy test", Vec::new());
        let mv = Command::MoveChannel { channel: id, row: 0 };
        crate::control_ui::command(&mut app.state, mv.name(), None, vec![mv]).unwrap();
        let source_range = |app: &App, name: &str| {
            let project = &app.state.session.project;
            let index = project.channels.iter().find(|c| c.name.as_deref() == Some(name)).unwrap().index;
            project.automation(index).unwrap().tempo_range
        };
        let converted_name = app.state.session.project.channels.iter().find(|c| c.id.0 == id).unwrap().name.clone().unwrap();
        assert_eq!(source_range(&app, &converted_name), range);
        assert_eq!(source_range(&app, "Legacy test"), TempoRange::LEGACY);

        let path = std::env::temp_dir().join(format!("lemon-tempo-conversion-range-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(source_range(&app, &converted_name), range);
        assert_eq!(source_range(&app, "Legacy test"), TempoRange::LEGACY);
        assert_eq!(points_of(&app.state, MAIN_VOLUME), [(12, 8000)]);
        assert_eq!(measure(&app.state.session.project, 0), reference);

        let flp = path.with_extension("flp");
        assert!(app.save_to_result(flp.clone()));
        assert!(app.state.message.as_deref().is_some_and(|m| m.contains("automation clip Tempo ranges")));
        app.open(flp.clone());
        std::fs::remove_file(flp).unwrap();
        assert_eq!(source_range(&app, &converted_name), TempoRange::LEGACY);
    }

    #[test]
    fn converting_an_unsupported_tempo_leaves_its_pattern_event_in_place() {
        use os_model::target::TEMPO;

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.edit_events(TEMPO, "Tempo", 0.5, None);
        set_value(&mut app.state, 0, 0);
        let steps = app.state.session.history.at();
        choose(&mut app, None, "Turn into automation clip");
        assert!(app.state.session.project.automations.is_empty());
        assert_eq!(app.state.session.history.at(), steps);
        assert!(app.state.shown(Win::Events));
        assert!(app.state.message.as_deref().is_some_and(|m| m.contains("0.000 BPM")));
        assert_eq!(points_of(&app.state, TEMPO), [(0, 0)]);
    }

    /// Edit automation on a channel knob's menu opens the editor on that control; a drag draws; Turn into automation clip
    /// makes an automation clip channel linked to the control, one undo step (§1, §3, §5).
    #[test]
    fn edit_events_draw_and_turn_into_clip() {
        let Ok(mut c) = Canvas::new(1920, 1080, 1.0) else { return };
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let knob = Action::Knob(KnobId::ChanVol(0));
        let auto = app.automation_target(&knob);
        let menu = crate::rack::knob_menu(&app.state, KnobId::ChanVol(0), auto, 0.0, 0.0);
        let item = menu.items.iter().find(|i| i.label == "Edit automation").expect("Edit automation");
        assert!(item.enabled && item.cmd != Cmd::Nothing);
        crate::playlist::run(&mut app, item.cmd.clone());
        assert!(app.state.shown(Win::Events) && app.state.in_front(Win::Events));
        assert_eq!(app.state.events.target, os_model::target::channel(0, 0));
        app.paint(&mut c, None);

        let g = hit_rect(&app, &Action::Events(EvAct::Graph));
        app.mouse_move(g.x + 2.0, g.bottom() - 2.0);
        app.mouse_down();
        app.mouse_move(g.x + 2.0 + app.state.events.px_per_beat * 2.0, g.y + 2.0);
        app.mouse_up();
        let pts = points(&app.state);
        assert!(pts.len() >= 3, "{pts:?}");
        assert!(pts[0].1 < 200 && pts.last().unwrap().1 > 12600, "{pts:?}");

        let rows = app.state.session.project.channels.len();
        let m = app.events_cmd(EvCmd::TurnIntoClip);
        assert_eq!(m.as_deref(), Some("Created automation clip \"Kick - Channel volume\""), "{m:?}");
        let ch = app.state.session.project.channels.last().expect("clip channel");
        assert_eq!((app.state.session.project.channels.len(), ch.kind), (rows + 1, os_model::ChannelKind::Automation));
        let a = app.state.session.project.automation(ch.index).expect("clip");
        assert_eq!(a.targets, vec![os_model::target::channel(0, 0)]);
        assert!(a.points.len() >= 2 && a.points[0].value < 0.02);
        assert!(points(&app.state).is_empty(), "the events leave the pattern");
        assert!(!app.state.shown(Win::Events));
        crate::history_ui::undo(&mut app.state);
        assert_eq!(app.state.session.project.channels.len(), rows);
        assert_eq!(points(&app.state), pts, "undo brings the events back");
    }

    /// Edit automation in a window (§3a): with no editor showing it is Edit automation; with one, a second editor on the
    /// panning knob comes in front, 30 px off the first, which keeps the volume knob behind it; both are drawn; a click
    /// on the one behind brings it in front, the clipboard staying in front; closing the front one brings the other
    /// back, and closing that one closes the window.
    #[test]
    fn edit_automation_in_a_window() {
        let Ok(mut c) = Canvas::new(1920, 1080, 1.0) else { return };
        let mut d = Canvas::new(1920, 1080, 1.0).unwrap();
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        let item = |app: &App, k: KnobId| {
            let auto = app.automation_target(&Action::Knob(k));
            crate::rack::knob_menu(&app.state, k, auto, 0.0, 0.0).items.into_iter().find(|i| i.label == "Edit automation in a window").expect("the entry")
        };
        let target = |app: &App, k: KnobId| app.automation_target(&Action::Knob(k)).expect("automated").0;
        let (vol, pan) = (target(&app, KnobId::ChanVol(0)), target(&app, KnobId::ChanPan(0)));

        let w = item(&app, KnobId::ChanVol(0));
        assert!(w.enabled);
        crate::playlist::run(&mut app, w.cmd);
        assert!(app.state.shown(Win::Events) && app.state.in_front(Win::Events) && app.state.events_back.is_none());
        assert_eq!(app.state.events.target, vol);
        let first = crate::views::events::rect(&app.state);
        // The editor is drawn (its paint area is the window's).
        app.paint(&mut c, None);
        app.state.z.retain(|w| *w != Win::Events);
        app.paint(&mut d, None);
        app.state.z.push(Win::Events);
        let px = |c: &Canvas, x: f32, y: f32| c.pixmap.pixel(x as u32, y as u32).map(|p| (p.red(), p.green(), p.blue()));
        assert_ne!(px(&c, first.cx(), first.y + 4.0), px(&d, first.cx(), first.y + 4.0), "the editor is drawn");

        set(&mut app.state, 24, 0.75);
        app.state.events.sel = Some((0, 48));
        app.events_cmd(EvCmd::Copy);
        assert!(app.state.events.clipboard.is_some());
        let cmd = item(&app, KnobId::ChanPan(0)).cmd;
        crate::playlist::run(&mut app, cmd);
        assert_eq!(app.state.events.target, pan);
        assert_eq!(app.state.events_back.as_ref().map(|b| b.target), Some(vol));
        let second = crate::views::events::rect(&app.state);
        assert_eq!((second.x - first.x, second.y - first.y), (30.0, 30.0));
        assert!(app.state.events.clipboard.is_some(), "the clipboard is in front");

        // Both are drawn: the first's title, left of the second, is the first's title.
        app.paint(&mut c, None);
        let back = app.state.events_back.take();
        app.paint(&mut d, None);
        app.state.events_back = back;
        let (x, y) = (first.x + 12.0, first.y + 14.0);
        assert!(!second.contains(x, y));
        assert_ne!(px(&c, x, y), px(&d, x, y), "the editor behind is drawn");

        // A click on the one behind brings it in front.
        app.paint(&mut c, None);
        app.mouse_move(first.x + 200.0, first.y + 10.0);
        app.mouse_down();
        app.mouse_up();
        assert_eq!(app.state.events.target, vol);
        assert_eq!(app.state.events_back.as_ref().map(|b| b.target), Some(pan));
        assert_eq!(crate::views::events::rect(&app.state), first);
        assert!(app.state.events.clipboard.is_some() && app.state.events_back.as_ref().unwrap().clipboard.is_none());

        app.act(Action::CloseWin(Win::Events));
        assert!(app.state.shown(Win::Events) && app.state.events_back.is_none());
        assert_eq!(app.state.events.target, pan);
        assert!(app.state.events.clipboard.is_some());
        app.act(Action::CloseWin(Win::Events));
        assert!(!app.state.shown(Win::Events));
        // Opened again later: one window.
        let cmd = item(&app, KnobId::ChanVol(0)).cmd;
        crate::playlist::run(&mut app, cmd);
        assert!(app.state.shown(Win::Events) && app.state.events_back.is_none());
    }
}
