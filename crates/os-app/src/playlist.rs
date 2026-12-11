// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 thacer13
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Playlist state and editing: tools, clips, tracks, time markers, automation points, undo.
// spec: ui/playlist.md; flp/events/playlist.md (clips, windows, markers); flp/events/automation.md

mod render_context;

#[cfg(target_os = "android")]
use crate::text_clipboard as arboard;
use std::borrow::Cow;
use std::collections::HashMap;
pub use crate::edit::playlist::*;
pub use crate::icon::ICONS;
use std::path::{Path, PathBuf};

use os_model::{
    target, AutoMode, AutoPoint, ChannelKind, Clip, ClipSource, PlaylistTrack, Rgb, TimeMarker,
};
use os_ui::Rect;

use crate::app::{App, Drag, State};
use crate::snap::EditorSnap;
use crate::control::command::Command;

/// The shown arrangement's clips and tracks have their ids, for commands (a clip just made gets its own on the next
/// tick); only then, as a settle numbers everything new.
fn clip_ids(s: &mut State) {
    if clips(&s.session).iter().any(|c| c.id.is_none()) {
        crate::control_ui::settle_ids(s);
    }
}

/// A playlist edit made of `commands`: one undo step named `name` (none when nothing changed); the error as the
/// message.
fn arr_apply(s: &mut State, name: &'static str, commands: Vec<Command>) -> Option<String> {
    if commands.is_empty() {
        return None;
    }
    crate::control_ui::command(s, name, None, commands).err()
}

/// A playlist edit `f` of the interface's own (it works on the shown arrangement's clips and markers) applied as
/// commands: what it made of them goes in by `set_clips` and `set_markers`, as one undo step named `name` (when nothing
/// changed, the empty step the edit's snapshot made before). `f` works on the arrangement, which is put back before the commands apply its result, so the step
/// holds their undo and a client could have made the same edit. The selection `f` leaves is kept: the commands give
/// the clips their order.
pub fn arr_edit<R>(s: &mut State, name: &'static str, f: impl FnOnce(&mut State) -> R) -> R {
    arr_begin(s, name);
    let begun = s.playlist.arr_before.is_some();
    let r = f(s);
    // Nothing changed: the step a snapshot made before the edit, as before (a button's release drops it, a key's
    // keeps it).
    if begun && !arr_commit(s, Vec::new()) {
        snapshot_as(&mut s.session, name);
    }
    r
}

/// The shown arrangement's clips and markers as an edit or a drag starts (`arr_commit` turns what it makes of them
/// into commands), with the step's name. A project without an arrangement yet: the first edit makes one, the whole
/// arrangement's step.
pub fn arr_begin(s: &mut State, name: &'static str) {
    if s.session.project.arrangement().is_none() {
        snapshot_as(&mut s.session, name);
        s.playlist.arr_before = None;
        return;
    }
    clip_ids(s);
    if markers(&s.session).iter().any(|m| m.id.is_none()) {
        crate::control_ui::settle_ids(s);
    }
    s.playlist.arr_before = Some((name, clips(&s.session).to_vec(), markers(&s.session).to_vec()));
}

/// The edit begun by `arr_begin` applied as commands: what it made of the clips and markers goes in by `set_clips` and
/// `set_markers`, with `extra` (what else the edit changes, as commands), as one undo step; the arrangement is put
/// back first, so the step holds the commands' undo. The selection the edit left is kept (the commands give the clips
/// their order). False when nothing changed (no step, none of `extra` applied).
pub fn arr_commit(s: &mut State, extra: Vec<Command>) -> bool {
    let Some((name, clips0, markers0)) = s.playlist.arr_before.take() else {
        return false;
    };
    let (clips1, markers1) = (clips(&s.session).to_vec(), markers(&s.session).to_vec());
    let same = |a: &[Clip], b: &[Clip]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y && x.id.0 == y.id.0);
    let clips_changed = !same(&clips0, &clips1);
    let markers_changed = markers0 != markers1;
    if !clips_changed && !markers_changed {
        return false;
    }
    let sel = s.playlist.sel.clone();
    let p = &s.session.project;
    let mut commands = Vec::new();
    if clips_changed {
        let clips = clips1.iter().map(|clip| {
            let mut input = crate::control::command::ClipIn::of(clip, p);
            input.copy_timeline_length(clip);
            input
        }).collect();
        commands.push(Command::SetClips { clips });
    }
    if markers_changed {
        commands.push(Command::SetMarkers { markers: markers1.iter().map(crate::control::command::MarkerIn::of).collect() });
    }
    commands.extend(extra);
    {
        let a = arr_mut(&mut s.session);
        (a.clips, a.markers) = (clips0, markers0);
    }
    if let Err(e) = crate::control_ui::command(s, name, None, commands) {
        s.message = Some(e);
    }
    s.playlist.sel = sel;
    true
}

struct AutoEdit {
    name: &'static str,
    channel: u16,
    points: Vec<AutoPoint>,
    /// The untrimmed placement whose final point is being dragged, and its preview length.
    placement: Option<(u32, u32)>,
}

/// The points of automation channel `ch` (its index) as an edit or a drag of them starts (`auto_commit`).
pub fn auto_begin(s: &mut State, ch: u16, name: &'static str) {
    if s.session.project.automation(ch).is_some_and(|a| a.points.iter().any(|p| p.id.is_none())) || s.session.project.channels.iter().any(|c| c.id.is_none()) {
        crate::control_ui::settle_ids(s);
    }
    s.playlist.auto_before = s.session.project.automation(ch).map(|a| AutoEdit {
        name, channel: ch, points: a.points.clone(), placement: None,
    });
}

/// Commit the preview as one edit of the curve and, when its endpoint moved, the Playlist placement.
pub fn auto_commit(s: &mut State) -> bool {
    let Some(AutoEdit { name, channel: ch, points: before, placement }) = s.playlist.auto_before.take() else { return false };
    let Some(after) = s.session.project.automation(ch).map(|a| a.points.clone()) else { return false };
    let same = before.len() == after.len() && before.iter().zip(&after).all(|(a, b)| a == b && a.id.0 == b.id.0);
    let Some(channel) = s.session.project.channels.iter().find(|c| c.index == ch).map(|c| c.id.0) else { return false };
    let mut commands = Vec::new();
    if let Some((id, length)) = placement
        && clips(&s.session).iter().any(|c| c.id.0 == id && c.length != length)
    {
        commands.push(Command::SetClip { clip: id, position: None, track: None, length: Some(length), muted: None });
    }
    if !same {
        crate::edit::playlist::put_points(&mut s.session, ch, before);
        commands.push(Command::SetPoints { channel, points: after.iter().map(crate::control::command::PointIn::of).collect() });
    }
    if commands.is_empty() {
        return false;
    }
    if let Err(e) = crate::control_ui::command(s, name, None, commands) {
        s.message = Some(e);
    }
    true
}

/// The placement has its preview length only while drawing the Playlist.
pub(crate) fn automation_preview(s: &State, mut clip: Clip) -> Clip {
    if let Some((id, length)) = s.playlist.auto_before.as_ref().and_then(|edit| edit.placement)
        && clip.id.0 == id
    {
        clip.length = length;
    }
    clip
}

fn endpoint_ticks(s: &crate::session::Session, beat: f64) -> u32 {
    ((beat * f64::from(ppq(s))).round() as u32).max(1)
}

/// `auto_begin`, `f`, `auto_commit`: an edit of automation channel `ch`'s points as one step.
fn auto_edit(s: &mut State, ch: u16, f: impl FnOnce(&mut State)) {
    auto_begin(s, ch, ARRANGER_EDIT);
    f(s);
    auto_commit(s);
}

/// `Command::SetPlaylistTrack` on track `t` (0-based) setting nothing yet.
pub fn track_cmd(t: u16) -> Command {
    Command::set_playlist_track(t + 1)
}

/// Every track's mute state now (a project without an arrangement yet: a new one's, every track on).
fn tracks_on(s: &State) -> Vec<bool> {
    s.session.project.arrangement().map_or_else(|| vec![true; usize::from(TRACKS)], |a| a.tracks.iter().map(|t| t.enabled).collect())
}

/// The tracks on or off as `on` says, one step (the tracks whose state changes).
fn put_tracks_on(s: &mut State, on: Vec<bool>) {
    let now = tracks_on(s);
    // A new arrangement's tracks are on (`arr_mut`): those to change are the ones `on` switches off.
    let commands: Vec<Command> = on
        .iter()
        .enumerate()
        .filter(|&(k, v)| now.get(k).is_some_and(|n| n != v))
        .map(|(k, &v)| {
            let mut c = track_cmd(k as u16);
            if let Command::SetPlaylistTrack { enabled, .. } = &mut c {
                *enabled = Some(v);
            }
            c
        })
        .collect();
    if let Some(e) = arr_apply(s, ARRANGER_EDIT, commands) {
        s.message = Some(e);
    }
}

/// Track row pitch at the default size (spec: ui/main-window.md §6); a clip fills its row less the 3 px gap.
pub const ROW_H: f32 = 48.0;
/// Picker item pitch: FL's measured 30 px rows (§1), the smallest; a right-drag on the picker's scroll bar makes the
/// items up to [`PICK_ROW_MAX`] tall, previews of their contents (spec: ui/scroll-bars.md §3).
pub const PICK_ROW: f32 = 31.0;
pub const PICK_ROW_MAX: f32 = 200.0;
/// Track heights Alt+wheel can reach, and the step per wheel notch (§6; FL's `16 + 2 × h`, h = 0..=132, 3 per notch).
pub const ROW_MIN: f32 = 16.0;
pub const ROW_MAX: f32 = 280.0;
pub const ROW_STEP: f32 = 6.0;
/// Title strip of a clip incl. its top border (spec: ui/playlist.md §2).
pub const TITLE_H: f32 = 15.0;
/// Marker lane under the ruler, when the arrangement has time markers (§1).
pub const MARKER_H: f32 = 17.0;
/// Edge grab zone for resizing (OS choice, §3).
pub const EDGE: f32 = 6.0;

/// Playlist tools (§3) and their letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlTool {
    #[default]
    Draw,
    Paint,
    Delete,
    Mute,
    Slip,
    Slice,
    Select,
    Zoom,
    Playback,
}

impl PlTool {
    pub const ALL: [PlTool; 9] =
        [PlTool::Draw, PlTool::Paint, PlTool::Delete, PlTool::Mute, PlTool::Slip, PlTool::Slice, PlTool::Select, PlTool::Zoom, PlTool::Playback];

    pub fn from_letter(c: &str) -> Option<PlTool> {
        Some(match c.to_ascii_lowercase().as_str() {
            "p" => PlTool::Draw,
            "b" => PlTool::Paint,
            "d" => PlTool::Delete,
            "t" => PlTool::Mute,
            "s" => PlTool::Slip,
            "c" => PlTool::Slice,
            "e" => PlTool::Select,
            "z" => PlTool::Zoom,
            "y" => PlTool::Playback,
            _ => return None,
        })
    }

    pub fn hint(self) -> &'static str {
        match self {
            PlTool::Draw => "Draw (P) - click places the current clip, drag moves, edges resize, right-click deletes",
            PlTool::Paint => "Paint (B) - drag paints clips along the track",
            PlTool::Delete => "Delete (D) - click or drag deletes clips",
            PlTool::Mute => "Mute (T) - click or drag mutes / unmutes clips",
            PlTool::Slip => "Slip (S) - drag moves a clip's content inside it",
            PlTool::Slice => "Slice (C) - drag a line to cut clips",
            PlTool::Select => "Select (E) - drag a box to select (Ctrl adds, Shift toggles), right-click clears",
            PlTool::Zoom => "Zoom (Z) - drag a box to zoom, right-click toggles",
            PlTool::Playback => "Playback (Y) - hold to play from the mouse",
        }
    }
}

/// Snap settings (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Snap {
    None,
    #[default]
    Line,
    Cell,
    SixthStep,
    QuarterStep,
    ThirdStep,
    HalfStep,
    Step,
    SixthBeat,
    QuarterBeat,
    ThirdBeat,
    HalfBeat,
    Beat,
    Bar,
}

impl Snap {
    pub const MENU: [Snap; 14] = [
        Snap::Line,
        Snap::Cell,
        Snap::None,
        Snap::SixthStep,
        Snap::QuarterStep,
        Snap::ThirdStep,
        Snap::HalfStep,
        Snap::Step,
        Snap::SixthBeat,
        Snap::QuarterBeat,
        Snap::ThirdBeat,
        Snap::HalfBeat,
        Snap::Beat,
        Snap::Bar,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Snap::None => "(none)",
            Snap::Line => "Line",
            Snap::Cell => "Cell",
            Snap::SixthStep => "1/6 step",
            Snap::QuarterStep => "1/4 step",
            Snap::ThirdStep => "1/3 step",
            Snap::HalfStep => "1/2 step",
            Snap::Step => "Step",
            Snap::SixthBeat => "1/6 beat",
            Snap::QuarterBeat => "1/4 beat",
            Snap::ThirdBeat => "1/3 beat",
            Snap::HalfBeat => "1/2 beat",
            Snap::Beat => "Beat",
            Snap::Bar => "Bar",
        }
    }

    /// Snap unit in ticks at the zoom `bar_w` (Line / Cell = the drawn grid line).
    pub fn ticks(self, ppq: u32, bar_w: f32) -> u32 {
        let step = ppq / 4;
        match self {
            Snap::None => 1,
            Snap::Line | Snap::Cell => grid_ticks(ppq, bar_w),
            Snap::SixthStep => step / 6,
            Snap::QuarterStep => step / 4,
            Snap::ThirdStep => step / 3,
            Snap::HalfStep => step / 2,
            Snap::Step => step,
            Snap::SixthBeat => ppq / 6,
            Snap::QuarterBeat => ppq / 4,
            Snap::ThirdBeat => ppq / 3,
            Snap::HalfBeat => ppq / 2,
            Snap::Beat => ppq,
            Snap::Bar => ppq * 4,
        }
        .max(1)
    }
}

/// Ticks between the drawn grid lines: steps when a beat is wide, beats normally, bars when zoomed far out.
pub fn grid_ticks(ppq: u32, bar_w: f32) -> u32 {
    let beat_px = bar_w / 4.0;
    if beat_px >= 64.0 {
        ppq / 4
    } else if beat_px >= 6.0 {
        ppq
    } else {
        ppq * 4
    }
}

/// What a tool drag draws over the grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Overlay {
    Marquee(Rect),
    ZoomBox(Rect),
    /// Slice line at a tick over a span of tracks.
    Slice { tick: u32, t0: u16, t1: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    None,
    Check(bool),
    Radio(bool),
}

/// Commands of the playlist's popup menus (§10).
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Nothing,
    RecoverSlicex(u32),
    /// The tempo display menu's own part (spec: ui/tempo-menu.md).
    Tempo(crate::tempo_menu::TCmd),
    /// A knob menu's Remote control part (spec: ui/remote-control.md §1).
    Remote(crate::remote::RCmd),
    /// Settings > MIDI ▸ External clock sync: the device chosen (`None` = Off).
    MidiExt(Option<String>),
    /// Plugin window menu > Detached: rack row, new state (spec: ui/plugin-window.md "Docking and the window menu").
    #[cfg_attr(not(windows), allow(dead_code))]
    PluginDetach(usize, bool),
    /// Options ▸ Detached of the Mixer or the Channel rack: the window, its new state (spec: ui/mixer.md §6.2).
    Detach(crate::app::Win, bool),
    /// Change icon... ▸: a rack row or `fx_key`, and the index into `ICONS` (`None`: no icon).
    SetIcon(usize, Option<usize>),
    /// Plugin window menu > Channel: Save channel state as..., Browse channel states, and a channel state added.
    ChannelState(crate::channel_states::CsCmd),
    /// Plugin window menu > CPU: the window's channel row or `fx_key`, and which switch (`true` = Smart disable, else
    /// Allow threaded processing) to flip (spec: ui/plugin-window.md "CPU").
    PluginCpu(usize, bool),
    NotYet(&'static str),
    Tool(PlTool),
    /// The playlist's magnet setting (§4).
    Snap(EditorSnap),
    /// The main toolbar's global snap (spec: ui/global-snap.md §2).
    GlobalSnap(Snap),
    Undo,
    Cut,
    Copy,
    Paste,
    Duplicate,
    Delete,
    ShiftTime(i32),
    ShiftTracks(i32),
    Mute(bool),
    MakeUnique,
    InsertSpace,
    SliceInsertSpace,
    DeleteSpace,
    /// Shift+G / Alt+G (§3a): group the selected clips / take their groups apart.
    GroupClips,
    UngroupClips,
    /// Shift+Tab: the next common snap setting (§4).
    CycleSnap,
    Consolidate,
    SelectAll,
    Deselect,
    InvertSelection,
    SelectMuted,
    SelectSource,
    SelectTime,
    ZoomIn,
    ZoomOut,
    ZoomAll,
    ZoomSelection,
    /// Time markers (§7a). The ▸ menu's Time markers items: Add one... (the name box at the song position), Add auto,
    /// Add jump to next bar, Add one every ▸ (its list, then the base-name box for every n bars), Add time signature
    /// change... (the dialog), Place loop (a Loop marker on or off), Delete (in the time selection), Change to marker
    /// loop.
    AddMarker,
    AddAutoMarker,
    AddJumpMarker,
    MarkerEveryMenu,
    MarkerEvery(u32),
    /// Add two... (§7a): the base-name box, then "<base> -  start" and "<base> -  end" at the time selection's ends.
    AddTwoMarkers,
    /// Add key marker ▸ (§7a): its two-column list as a menu of its own, a root note (the list stays open) and a scale
    /// (`os_model::SCALES` index, −1 Default, −2 Black notes), which adds the key marker at the song position.
    KeyMarkerMenu,
    KeyRoot(u8),
    AddKeyMarker(i32),
    AddSignature,
    PlaceLoop,
    DeleteMarkers,
    ToMarkerLoop,
    /// The marker row's menus, at the clicked tick: Add marker..., Add time signature..., Place loop.
    MarkerAddAt(u32),
    MarkerSigAt(u32),
    PlaceLoopAt(u32),
    DeleteMarker(usize),
    RenameMarker(usize),
    /// Move content left (false) or right (true) of a marker's section.
    MoveContent(usize, bool),
    /// A marker's action: its kind (`TimeMarker::PLAIN` …); Time signature asks for the signature first.
    MarkerAction(usize, u8),
    ClipMute(usize),
    ClipRecordingTake(os_model::RecordingTake),
    ClipCompTake(usize),
    ClipDelete(usize),
    ClipUnique(usize),
    /// An audio clip as heard (trims, fades, gain, the channel's settings) rendered to a new sample, which it then plays.
    ClipUniqueSample(usize),
    ClipProperties(usize),
    ChopClips(Option<usize>),
    MergeClips,
    ClipHandleValue(usize, Handle),
    SetClipHandle(usize, Handle, f32),
    OpenExternalAudioEditor(u16),
    ClipEditSource(usize),
    ClipSelectSimilar(usize),
    ClipRename(usize),
    ClipRandomColor(usize),
    ClipPreview(usize),
    /// A picker item's menu (§10a) on an audio or automation clip source: the command and the source's channel index.
    Pick(PickCmd, u16),
    PointDelete(u16, usize),
    /// The point menu's Copy value / Paste value (the clipboard every control shares).
    PointCopy(u16, usize),
    PointPaste(u16, usize),
    PointMode(u16, usize, AutoMode),
    PointValue(u16, usize),
    TrackRename(u16),
    TrackHeight(u16, u16),
    TrackHeightValue(u16),
    TrackMute(u16),
    TrackSolo(u16),
    /// Group the track with the one above it, or take it out of its group (§6a).
    TrackGroup(u16),
    /// Track mode ▸ (§6c): unassigned, an audio track, an instrument track.
    TrackMode(u16, crate::track_links::Mode),
    /// Arrangements (§12): show arrangement `n`, add an empty one, clone / rename / delete the current one, copy
    /// arrangement `n`'s clips into the current one.
    ArrSelect(u16),
    ArrAdd,
    ArrClone,
    ArrRename,
    ArrDelete,
    ArrMerge(u16),
    /// Tools (§10): render every track to its own file; move clip starts onto the snap grid.
    ExportTracks,
    QuantizeStarts,
    /// Shift+M: resizing audio clips stretches them (§9b).
    StretchMode,
    /// Collapse / expand the group the track leads or belongs to (§6a).
    GroupCollapse(u16),
    TrackUp(u16),
    TrackDown(u16),
    TrackInsert(u16),
    TrackDelete(u16),
    TrackColor(u16, Option<Rgb>),
    TrackMuteClips(u16, bool),
    /// "Create automation clip" on a control: target, name, current value 0..1.
    CreateAutomation(u32, String, f64),
    /// Show the automation commands for a control that has no knob or fader menu.
    OpenAutomationMenu(u32, String, f64),
    /// Edit an automation clip target or an internal controller link.
    Automation(crate::automation_ui::CmdLink),
    /// "Edit automation" on a control: target, name, current value 0..1, a plugin parameter's range (`crate::events`).
    EditEvents(u32, String, f64, Option<(f64, f64)>),
    /// Edit automation in a window: a second event editor window (`App::edit_events_window`).
    EditEventsWindow(u32, String, f64, Option<(f64, f64)>),
    /// An entry of the event editor's menu.
    Events(crate::events::EvCmd),
    /// "Set as song start value" on a control: target, current value 0..1; "Remove start value": target
    /// (`crate::init`).
    InitControl(u32, f64),
    DeleteInit(u32),
    ResetEmptyTracks,
    /// TOOLS ▸ Lock all tracks to their clips (true) / Unlock all tracks from their clips (false) (`lock_tracks`).
    LockClips(bool),
    /// The ▸ menu's Prepare for performance mode and Performance mode (Ctrl+P) (spec: ui/performance-mode.md §1).
    PerfPrepare,
    /// A pick in Marker settings' Spacing list (true) or Marker count list.
    PerfMarkerPick(bool, u8),
    PerfToggle,
    /// Performance mode's view and scene checks (§3, §3a).
    PerfClipProgress,
    PerfTrackProgress,
    PerfPlusScene,
    PerfVelocitySubclips,
    /// A track's Performance settings ▸ entry (§4): track, which list (0 Press, 1 Motion, 2 Trigger sync, 3 Position
    /// sync, 4 Queue, 5 Tolerant), the choice.
    PerfSet(u16, u8, u8),
    /// Quantize song jumps ▸ (`PlaylistState::jump_quantize`).
    JumpQuantize(u8),
    /// Browser options menu (spec: ui/browser.md §4).
    Browser(crate::browser::BCmd),
    /// Plugin menus (spec: ui/plugin-menu.md).
    Plugin(crate::plugin_menu::PlugCmd),
    /// The project picker (spec: ui/project-picker.md).
    Project(crate::project_picker::ProjCmd),
    /// Channel rack menus (spec: ui/channel-rack.md §17-21).
    Rack(crate::rack::RCmd),
    /// Mixer menus (spec: ui/mixer.md §6-7).
    Mixer(crate::mixer::MCmd),
    /// A slot command from the plugin window menu of mixer track `.0`'s slot (a mixer or plugin menu command): the
    /// track is the selected one for the command only.
    SlotWin(u16, Box<Cmd>),
    /// Plugin parameter menus (spec: plugins/plugin-parameters.md §5-6).
    Param(crate::params::PCmd),
    /// "Enter value..." of a knob or parameter menu (spec: ui/type-in-value.md).
    TypeIn(crate::typein::Target),
    /// "Reset" of a knob, fader or slider menu: back to its default (spec: ui/mixer.md §6.3).
    Reset(crate::knobs::Control),
    /// Plugin presets (spec: plugins/presets.md).
    #[cfg_attr(not(windows), allow(dead_code))]
    Preset(crate::presets::PCmd),
    /// A Misc tab list entry: rack row, value, new value (spec: ui/plugin-window.md "Misc tab").
    #[cfg_attr(not(windows), allow(dead_code))]
    Misc(usize, crate::misc_page::M, f32),
    /// An entry of a menu a hosted plugin asked the host to pop up (VST 3 context menu): its `hosted` key, the menu,
    /// the entry (spec: plugins/vst3-hosting.md §9).
    PluginMenu(usize, u64, usize),
    /// Piano roll Tools menu (spec: ui/piano-roll.md §11).
    Piano(crate::piano_tools::NCmd),
    /// FILE ▸ Import ▸ MIDI file... and the piano roll's Import MIDI file... (true), Export MIDI... and Export as MIDI
    /// file... (spec: ui/midi-files.md §1).
    MidiImport(bool),
    MidiExport(bool),
    /// The Arpeggiate dialog's menus (spec: ui/piano-arpeggiate.md §1).
    Arp(crate::arpeggiate::ACmd),
    /// FILE ▸ Recent projects ▸ More: open recent project `n` (spec: ui/recent-projects.md §2).
    OpenRecent(usize),
    /// HELP ▸ Tutorials ▸: open a page in the web browser (`crate::help_links`).
    Web(&'static str),
    /// The Flam dialog's Options ▸ presets (spec: ui/piano-flam.md §5).
    FlamPreset(crate::flam::Preset),
    /// The Limit dialog's Key, scale and Snap ▸ menus (spec: ui/piano-limit.md §1).
    Limit(crate::piano_dlg::LCmd),
    /// The Claw machine dialog's Period and Trash every ▸ menus (spec: ui/piano-claw.md §1).
    Claw(crate::piano_dlg::CCmd),
    /// The LFO dialog's Shape ▸ menu (spec: ui/piano-lfo.md §1).
    LfoShape(crate::lfo::Shape),
    /// The Quantize dialog's template ▸ and duration menus (spec: ui/piano-quantize.md §1, §2).
    Quant(crate::quantize::QCmd),
    /// The Chop dialog's pattern ▸ menu (spec: ui/piano-chop.md §1): a pattern file, None for the built-in Default.
    ChopPattern(Option<std::path::PathBuf>),
    /// Settings > Audio menus: device, sample rate, buffer length (spec: ui/settings.md "Audio").
    Audio(crate::audio_cfg::Set),
    /// The toolbar CPU panel's menu (spec: ui/main-window.md §13).
    Cpu(crate::cpu::CpuCmd),
    /// The metronome button's menu: the click sound (spec: ui/metronome.md §2).
    MetronomeSound(os_engine::metronome::Sound),
    /// The metronome button's menu: the volume in dB (spec: ui/metronome.md §2).
    MetronomeVolume(i8),
    /// The Record button's menu checks (spec: ui/recording.md §2).
    Record(crate::record::Opt),
    /// Recording precount's length in bars (spec: ui/recording.md §3).
    RecPrecountBars(u32),
    /// One-click audio recording's input, and whether the take goes into the audio editor rather than the playlist
    /// (spec: ui/one-click-recording.md §2).
    OneClick(crate::capture::Input, bool),
    /// One-click audio recording into the audio editor: asks for the input (spec: ui/one-click-recording.md §2).
    OneClickEditor,
    /// The record popups: what to record, the metronome menu's precount, the score logger (spec: ui/recording.md).
    Rec(crate::record::RecCmd),
    /// Settings > Project ▸ Numerator / Denominator: the project's bar, beats per bar and steps per beat (events 17,
    /// 18; spec: ui/settings-choices.md "Project").
    Bar(u16, u16),
    /// Settings > Project ▸ Set as: time signature (true) or time division (event 35).
    TimeMode(bool),
    /// Settings > Project ▸ Timebase (PPQ).
    Timebase(u16),
    /// Settings > Project ▸ Advanced ▸ Panning law: event 23's value (0 Circular, 2 Triangular).
    PanningLaw(u8),
    /// The auto-scrolling button's menu (spec: ui/auto-scrolling.md §2).
    ContinuousScrolling,
    /// A PATTERNS command from a pattern's right-click menu in the picker (spec: ui/pattern-menu.md §3).
    Pattern(crate::patterns::Cmd),
    PickerFilter(crate::patterns::PatternFilter),
    RenamePickerGroup,
    RemovePickerGroup,
    /// The time display's mode, and its middle unit (Beat when true) (spec: ui/time-display.md §1).
    ClockMode(crate::clock::Mode),
    ClockBeat(bool),
    /// A Toolbars menu switch (spec: ui/toolbar-menu.md §8).
    Toolbar(crate::views::toolbar::Switch),
    /// VIEW ▸ Arrange windows ▸ (`crate::arrange`).
    Arrange(crate::arrange::Layout),
    /// VIEW ▸ Background ▸ Set image wallpaper... (`crate::wallpaper`).
    Wallpaper,
    /// A toolbar preset picked (spec: ui/toolbar-menu.md §8).
    ToolbarPreset(crate::toolbar::PresetId),
    /// The toolbar editor's Save preset as... and Delete preset.
    ToolbarSave,
    ToolbarDelete,
    /// A value picked in a list of the time signature dialog: denominator (true) or numerator (spec:
    /// ui/pattern-time-signature.md §1).
    TimeSig(bool, u8),
    /// A settings page combo declared in `crate::prefs`: that entry of its choices.
    Pref(&'static crate::prefs::Combo, usize),
    /// Settings > Info ▸ the genre menu: a genre, None for "(none)" (spec: ui/settings-choices.md "Info").
    Genre(Option<&'static str>),
    /// Settings > Theme ▸ a Themes tile's right-click menu (`crate::theme_library`).
    Theme(ThemeCmd),
    /// Settings > General ▸ Default template: "Empty" or "<category>/<template>" (`crate::templates`).
    Template(String),
    /// FILE ▸ New from template ▸: "Empty" or "<category>/<template>" (`crate::project_files`).
    NewTemplate(String),
    /// Settings > General ▸ Hints and warnings ▸ the Manage messages menu (`crate::messages`).
    Messages(crate::messages::Pick),
    /// Settings > Project ▸ Data folder's menus and the forms' lists (`crate::data_folder`).
    DataFolder(crate::data_folder::DCmd),
    MidiOutReset(u32, u32),
    MidiOutSendNow(u32),
    MidiController(crate::midi_controller_ui::Pick),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PItem {
    pub label: Cow<'static, str>,
    pub key: &'static str,
    pub cmd: Cmd,
    pub mark: Mark,
    pub enabled: bool,
    /// Drawn dim though it works (Manage messages: an entry that is off).
    pub dim: bool,
    /// Section header (not clickable).
    pub head: bool,
    pub sep: bool,
    /// Column break: the following items start a new column (not drawn).
    pub col: bool,
    pub children: Vec<PItem>,
}

impl PItem {
    pub fn new(label: impl Into<Cow<'static, str>>, cmd: Cmd) -> Self {
        PItem { label: label.into(), key: "", cmd, mark: Mark::None, enabled: true, dim: false, head: false, sep: false, col: false, children: Vec::new() }
    }
    pub fn key(mut self, k: &'static str) -> Self {
        self.key = k;
        self
    }
    pub fn mark(mut self, m: Mark) -> Self {
        self.mark = m;
        self
    }
    pub fn off(mut self) -> Self {
        self.enabled = false;
        self
    }
    pub fn dim(mut self, on: bool) -> Self {
        self.dim = on;
        self
    }
    pub fn head(label: impl Into<Cow<'static, str>>) -> Self {
        PItem { head: true, ..PItem::new(label, Cmd::Nothing) }
    }
    pub fn sep() -> Self {
        PItem { sep: true, ..PItem::new("", Cmd::Nothing) }
    }
    pub fn col() -> Self {
        PItem { col: true, ..PItem::new("", Cmd::Nothing) }
    }
    pub fn sub(label: impl Into<Cow<'static, str>>, children: Vec<PItem>) -> Self {
        PItem { children, ..PItem::new(label, Cmd::Nothing) }
    }
    pub fn not_yet(label: &'static str) -> Self {
        PItem::new(label, Cmd::NotYet(label)).off()
    }
}

/// A popup menu (the playlist ▸ menu, the snap menu, clip / point / track / knob menus).
#[derive(Debug, Clone, PartialEq)]
pub struct Popup {
    pub x: f32,
    pub y: f32,
    pub items: Vec<PItem>,
    /// Open submenu: index of its parent item.
    pub sub: Option<usize>,
    /// The first column shown of the list and of its open submenu, when they are wider than the window (spec:
    /// ui/menus.md "Menus wider than the window"; `views::playlist::popup_list`).
    pub scroll: [usize; 2],
}

/// A Themes tile's menu (Settings > Theme; `App::theme_cmd`): the tile's index in `SettingsUi::themes`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThemeCmd {
    Duplicate(usize),
    Rename(usize),
    Delete(usize),
    Show(usize),
}

/// The point's identity and the units and value shown when its edit began.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointValueEdit {
    channel: u32,
    point: u32,
    pub unit: PointUnit,
    shown: f64,
}

impl PointValueEdit {
    fn open(s: &mut State, ch: u16, i: usize) -> Option<Self> {
        crate::control_ui::settle_ids(s);
        let channel = s.session.project.channel(ch)?.id.0;
        let automation = s.session.project.automation(ch)?;
        let point = automation.points.get(i)?;
        Some(Self { channel, point: point.id.0, unit: point_unit(automation), shown: point.value })
    }

    fn text(self) -> String {
        match self.unit {
            PointUnit::Bpm(range) => format!("{:.3} BPM", f64::from(range.value_at(self.shown)) / 1000.0),
            PointUnit::Pitch { min, max } => format!("{:+.0} cents", min + ((max - min) * self.shown).round_ties_even()),
            PointUnit::Normalized => format!("{:.1}%", self.shown * 100.0),
        }
    }

    fn accept(self, s: &mut State, text: &str) -> Result<(), &'static str> {
        if text == self.text() {
            return Ok(());
        }
        let ch = s.session.project.channels.iter().find(|channel| channel.id.0 == self.channel)
            .ok_or("This automation clip is gone")?.index;
        let auto = s.session.project.automation(ch).ok_or("This automation clip is gone")?;
        let i = auto.points.iter().position(|point| point.id.0 == self.point).ok_or("This automation point is gone")?;
        if point_unit(auto) != self.unit {
            return Err("The point's units changed. Open its value editor again.");
        }
        let value = parse_point_value(self.unit, text).ok_or(match self.unit {
            PointUnit::Normalized => "Enter a percentage or a normalized value",
            PointUnit::Bpm(_) => "Enter BPM or a percentage",
            PointUnit::Pitch { .. } => "Enter cents, semitones, or a percentage",
        })?;
        if value != auto.points[i].value {
            auto_edit(s, ch, |s| set_point_value(&mut s.session, ch, i, value));
        }
        Ok(())
    }
}

/// What an inline text box edits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EditTarget {
    TrackName(u16),
    TrackHeight(u16),
    MarkerName(usize),
    NewMarker(u32),
    /// Add one every n bars: the base name of "<base> #1", "<base> #2" … (§7a).
    MarkerBase(u32),
    /// Add two...: the base name of the markers at the time selection's start and end (§7a).
    MarkerTwo(u32, u32),
    InternalMapping(u32),
    AutomationTempoRange(u32),
    PointValue(PointValueEdit),
    ClipHandleValue(u32, Handle),
    PatternName(u16),
    /// Mixer track name (spec: ui/mixer.md §2) and a mixer slot's plugin name (§7).
    MixerName(u16),
    SlotName(u16, u8),
    /// The name of member `.2` (its id) of the container at place (`.0`, `.1`): a track and slot, or a rack row and
    /// `container::CHANNEL` (Lemon Studio's design, `crate::container_ui::rename`).
    MemberName(u16, u8, u32),
    MacroName(u32, u8),
    MacroRange(u32, u8, u32, u16),
    SurfaceControl(u32, usize, crate::control_surface_ui::Field),
    MidiController(u32, crate::midi_controller_ui::Field),
    /// The mixer track menu's Insert multiple...: how many tracks to insert in front of this one.
    MixerInsert(u16),
    /// The mixer track menu's Create group...: the track's name, then the group's separators (`mixer::create_group`).
    MixerGroup(u16),
    /// TOOLS > Chord progression tool...: the progression written into the piano roll (`chord_tool::write`).
    Chords,
    /// The current arrangement's name (§12).
    ArrangementName,
    /// The value box of "Enter value..." and whether it reads normalized values (spec: ui/type-in-value.md).
    TypeIn(crate::typein::Target, bool),
    NoteProperty(crate::note_properties::Field),
    ScriptNumber(u8),
    Suno(crate::suno_mcp::Field),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextEdit {
    pub target: EditTarget,
    pub text: String,
    /// Where the box is drawn (screen).
    pub at: (f32, f32),
    /// The whole text is selected: typing replaces it (the value box opens so, spec: ui/type-in-value.md §1).
    pub sel: bool,
}

pub struct PlaylistState {
    /// The automation points' edit or drag under way (`auto_begin`): its step's name, the channel and its points before.
    auto_before: Option<AutoEdit>,
    /// The edit or drag under way (`arr_begin`): its step's name and the shown arrangement's clips and markers before.
    pub arr_before: Option<(&'static str, Vec<Clip>, Vec<TimeMarker>)>,
    pub tool: PlTool,
    /// The magnet's setting (§4); Main follows the global snap (spec: ui/global-snap.md).
    pub snap: EditorSnap,
    /// The current clip source (what Draw / Paint place); `None` = the current pattern.
    pub source: Option<ClipSource>,
    pub picker: PickKind,
    /// Picker list scroll, pixels.
    pub pick_scroll: f32,
    /// Picker item pitch of each list (patterns, audio clips, automation clips), pixels: a right-drag on the picker's
    /// scroll bar resizes the shown list's (`set_pick_row`).
    pub pick_rows: [f32; 3],
    /// Selected clips (indices into the first arrangement's clips).
    pub sel: Vec<usize>,
    /// Selected track (Ctrl+Up / Down, header click).
    pub track: u16,
    /// The ▸ menu's Quantize song jumps (§7a): a move of the song position while the song plays waits for the next
    /// beat (1), bar (2), 2, 4 or 8 bars (3 to 5); 0 = Off. Kept for the session only (Lemon Studio's choice).
    pub jump_quantize: u8,
    /// Add key marker ▸ (§7a): the Root note radio (0 = C) and the scale last added (a place in `os_model::SCALES`,
    /// −1 Default, −2 Black notes), which the list checks. Kept for the session only (Lemon Studio's choice).
    pub key_root: u8,
    pub key_scale: i32,
    /// Time selection (ticks).
    pub range: Option<(u32, u32)>,
    pub clipboard: Vec<Clip>,
    pub overlay: Option<Overlay>,
    pub popup: Option<Popup>,
    pub edit: Option<TextEdit>,
    /// The value box's mode last accepted: normalized (spec: ui/type-in-value.md §3).
    pub typein_norm: bool,
    /// Soloed track: its own state and the others' before the solo.
    pub solo: Option<(u16, Vec<bool>)>,
    /// Zoom tool: the view before "zoom out" (bar width, scroll x, scroll y).
    pub zoom_back: Option<(f32, f32, f32)>,
    /// Automation or audio clip under the mouse (its points / handles are drawn).
    pub hover_clip: Option<usize>,
    /// The audio clip handle under the mouse (drawn highlighted).
    pub hover_handle: Option<Handle>,
    /// Where the arrangement name sits in the title bar (its rename box opens there).
    pub arr_anchor: (f32, f32),
    /// The step of the arrangement just added or cloned, whose name box is open: the name typed joins that step, one
    /// step as in FL (spec: ui/undo-steps.md).
    pub arr_added: Option<u64>,
    /// Stretch mode (Shift+M, §9b): resizing an audio clip stretches it; while a resize runs, how many beats each
    /// audio clip's channel's whole sample lasted when it started.
    pub stretch: bool,
    pub stretch_base: Vec<(u16, f64)>,
    /// The clip brush (spec: ui/playlist.md §3, issue #381): the last clip clicked or resized. New clips of its source
    /// are placed / painted as copies of it (length, window, fades, gain), not of its mute ([`place`]); picking its
    /// source in the picker keeps only its length and window ([`pick_source`]).
    pub brush: Option<Clip>,
    /// The brush showed its whole source: new clips take the source's length as it is then (a pattern that grew).
    pub brush_whole: bool,
    /// Track row pitch (vertical zoom: Alt+wheel; saved in the project's playlist view).
    pub row_h: f32,
    /// Last header click (track, time) for double-click rename.
    pub last_header: Option<(u16, std::time::Instant)>,
    /// Last left click on an audio clip (clip, time): a second one soon after opens its sampler.
    pub last_clip: Option<(usize, std::time::Instant)>,
    /// Last left click in the ruler: a second one soon after clears the time selection.
    pub last_ruler: Option<std::time::Instant>,
    /// Performance mode's progress displays on the zone's clips and in the track headers, and whether Ctrl+click
    /// triggers a +Scene instead of a Scene (spec: ui/performance-mode.md §3, §3a).
    pub perf_clip_progress: bool,
    pub perf_track_progress: bool,
    pub perf_plus_scene: bool,
    /// A Performance mode MIDI note's velocity picks the slot's sub-clip (§3a).
    pub perf_velocity_subclips: bool,
}

/// Icon keys from here up to `plugins::FX_KEY` are mixer tracks: `TRACK_ICON_KEY + track` (no rack has that many rows).
pub const TRACK_ICON_KEY: usize = 1 << 23;

/// The owner of an icon `key`: a rack row, a mixer track (`TRACK_ICON_KEY + track`) or an `fx_key`.
fn icon_owner(p: &os_model::Project, key: usize) -> Option<IconOwner> {
    match crate::plugins::fx_of(key) {
        Some((t, k)) => Some(IconOwner::Slot(t, k)),
        None if key >= TRACK_ICON_KEY => Some(IconOwner::Track((key - TRACK_ICON_KEY) as u16)),
        None => p.channels.get(key).map(|c| IconOwner::Channel(c.id.0)),
    }
}

/// The icon chosen for `key` (a rack row, a mixer track's `TRACK_ICON_KEY + track` or an `fx_key`), if any.
pub fn window_icon(p: &os_model::Project, key: usize) -> Option<crate::icons::Icon> {
    icon_of(p, icon_owner(p, key)?)
}

/// Every icon chosen, by owner.
#[cfg(test)]
pub fn icons(p: &os_model::Project) -> HashMap<IconOwner, crate::icons::Icon> {
    let mut v = HashMap::new();
    for c in &p.channels {
        if let Some(i) = icon_of(p, IconOwner::Channel(c.id.0)) {
            v.insert(IconOwner::Channel(c.id.0), i);
        }
    }
    for m in &p.mixer {
        if let Some(i) = icon_of(p, IconOwner::Track(m.index)) {
            v.insert(IconOwner::Track(m.index), i);
        }
        for k in 0..10u8 {
            if let Some(i) = icon_of(p, IconOwner::Slot(m.index, k)) {
                v.insert(IconOwner::Slot(m.index, k), i);
            }
        }
    }
    v
}

/// Sets (or with `None` clears) the icon of `key`. A container member's icon is part of its container's state: one undo
/// step.
fn set_icon(s: &mut State, key: usize, icon: Option<usize>) {
    if let Some((t, k, id)) = crate::edit::container::of_key(&s.session, key) {
        let icon = icon.and_then(|i| ICONS.get(i)).map(|&(_, i)| i);
        crate::container_ui::edit_own(s, t, k, id, crate::container::ICON, |m| m.icon = icon);
        return;
    }
    let Some(owner) = icon_owner(&s.session.project, key) else { return };
    put_icon(&mut s.session, owner, icon.and_then(|i| ICONS.get(i)).map(|&(_, i)| i));
}

impl Default for PlaylistState {
    fn default() -> Self {
        PlaylistState {
            auto_before: None,
            arr_before: None,
            tool: PlTool::Draw,
            snap: EditorSnap::Main,
            source: None,
            picker: PickKind::Pattern,
            pick_scroll: 0.0,
            pick_rows: [PICK_ROW; 3],
            sel: Vec::new(),
            track: 0,
            jump_quantize: 0,
            key_root: 0,
            key_scale: -2,
            range: None,
            clipboard: Vec::new(),
            overlay: None,
            popup: None,
            edit: None,
            typein_norm: false,
            solo: None,
            zoom_back: None,
            hover_clip: None,
            hover_handle: None,
            arr_anchor: (300.0, 90.0),
            arr_added: None,
            stretch: false,
            stretch_base: Vec::new(),
            brush: None,
            brush_whole: false,
            row_h: ROW_H,
            last_header: None,
            last_clip: None,
            last_ruler: None,
            perf_clip_progress: true,
            perf_track_progress: false,
            perf_plus_scene: false,
            perf_velocity_subclips: true,
        }
    }
}

impl PlaylistState {
    /// Forget everything tied to the previous project (keeps tool, snap and the picker's item sizes; the track height
    /// comes with the project, `load_view`).
    pub fn reset(&mut self) {
        let (tool, snap, pick_rows) = (self.tool, self.snap, self.pick_rows);
        *self = PlaylistState { tool, snap, pick_rows, ..PlaylistState::default() };
    }

    /// The shown picker list's item pitch.
    pub fn pick_row(&self) -> f32 {
        self.pick_rows[self.picker as usize]
    }
}


// ---------------------------------------------------------------------------------------------------------
// Geometry

/// Height of a member row of a collapsed group: a thin strip showing its clips as bars (§6a).
pub const STRIP_H: f32 = 6.0;

/// Vertical layout of the tracks (§6a): every track's top in content pixels. Rows are `row_h` tall (`ROW_H` unless
/// zoomed); members of a collapsed group are `STRIP_H` strips.
#[derive(Debug, Clone, PartialEq)]
pub struct Rows {
    top: Vec<f32>,
    pub row_h: f32,
}

impl Rows {
    pub fn new(s: &State) -> Rows {
        let tracks = s.session.project.arrangement().map(|a| a.tracks.as_slice()).unwrap_or(&[]);
        // On the drawing grid, so tops and heights add up exactly (`PGeom::xs64`).
        let row_h = snap(f64::from(s.playlist.row_h.clamp(ROW_MIN, ROW_MAX)));
        let mut top = Vec::with_capacity(usize::from(TRACKS) + 1);
        let (mut y, mut collapsed) = (0.0, false);
        for t in 0..usize::from(TRACKS) {
            top.push(y);
            let tr = tracks.get(t);
            let grouped = t > 0 && tr.is_some_and(|x| x.grouped);
            if !grouped {
                collapsed = tr.is_some_and(|x| x.collapsed);
            }
            let height = tr.and_then(|track| track.height).map_or(row_h, f32::from);
            y += if grouped && collapsed { STRIP_H } else { height };
        }
        top.push(y);
        Rows { top, row_h }
    }

    /// A clip's height: its row less the 3 px gap.
    pub fn clip_h(&self) -> f32 {
        self.row_h - 3.0
    }

    pub fn top(&self, t: u16) -> f32 {
        self.top[usize::from(t.min(TRACKS))]
    }

    pub fn height(&self, t: u16) -> f32 {
        let i = usize::from(t.min(TRACKS - 1));
        self.top[i + 1] - self.top[i]
    }

    /// A collapsed group's member: drawn as a strip.
    pub fn strip(&self, t: u16) -> bool {
        self.height(t) == STRIP_H
    }

    /// The track at content height `y`.
    pub fn at(&self, y: f32) -> u16 {
        self.top.partition_point(|&v| v <= y).saturating_sub(1).min(usize::from(TRACKS) - 1) as u16
    }

    pub fn total(&self) -> f32 {
        self.top[usize::from(TRACKS)]
    }
}

/// Mapping between grid pixels and ticks / tracks for one frame.
#[derive(Debug, Clone)]
pub struct PGeom {
    pub grid: Rect,
    /// Pixels per tick.
    pub ppt: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub ppq: u32,
    pub bar_w: f32,
    pub rows: std::rc::Rc<Rows>,
}

/// `v` on the grid of 1/256 px that scrolled positions are drawn at (`PGeom::xs`).
pub fn snap64(v: f64) -> f64 {
    (v * 256.0 + 0.5).floor() / 256.0
}

/// [`snap64`] as a drawing coordinate.
pub fn snap(v: f64) -> f32 {
    snap64(v) as f32
}

impl PGeom {
    pub fn new(s: &State, grid: Rect) -> PGeom {
        let ppq = u32::from(s.session.project.ppq.max(4));
        let bar_w = s.playlist_bar_w;
        let rows = std::rc::Rc::new(Rows::new(s));
        PGeom { grid, ppt: bar_w / (ppq * 4) as f32, scroll_x: s.playlist_scroll.0, scroll_y: s.playlist_scroll.1, ppq, bar_w, rows }
    }

    /// Screen x of content x `px` (pixels from the song start), exact on the 1/256 px grid. Every position the
    /// playlist draws is such a point plus a fixed offset, computed in f64: a scroll by whole device pixels then moves
    /// every shape by exactly that much, so moving the drawn pixels (`App::playlist_scrolled`) equals a repaint.
    pub fn xs64(&self, px: f64) -> f64 {
        snap64(f64::from(self.grid.x) - f64::from(self.scroll_x) + px)
    }

    pub fn xs(&self, px: f64) -> f32 {
        self.xs64(px) as f32
    }

    /// Screen x of `tick`, unrounded to f32 (see [`PGeom::xs64`]).
    pub fn x64(&self, tick: f64) -> f64 {
        self.xs64(tick * f64::from(self.ppt))
    }

    pub fn x_of(&self, tick: f32) -> f32 {
        self.x64(f64::from(tick)) as f32
    }

    pub fn tick_at(&self, x: f32) -> f32 {
        (x - self.grid.x + self.scroll_x) / self.ppt
    }

    pub fn y_of(&self, track: u16) -> f32 {
        snap(f64::from(self.grid.y) - f64::from(self.scroll_y) + f64::from(self.rows.top(track)))
    }

    pub fn track_at(&self, y: f32) -> u16 {
        self.rows.at(y - self.grid.y + self.scroll_y)
    }

    /// A clip's rectangle: the row less its 3 px gap, or a thin bar on a collapsed group's strip (§6a).
    pub fn clip_rect(&self, c: &Clip) -> Rect {
        let x = self.x64(f64::from(c.position));
        let w = ((self.x64(f64::from(c.position) + f64::from(c.length)) - x) as f32).max(3.0);
        let x = x as f32;
        if self.rows.strip(c.track) {
            return Rect::new(x, self.y_of(c.track) + 1.0, w, STRIP_H - 2.0);
        }
        Rect::new(x, self.y_of(c.track), w, self.rows.height(c.track) - 3.0)
    }

    /// `clip_rect` for drawing: an edge further than 2048 px outside the grid is pulled in to that distance, so every
    /// drawn position stays small and exact on the drawing grid (`PGeom::xs64`); nothing drawn from an edge reaches
    /// that far. Also the clip's left edge in f64, where the content is measured from.
    pub fn clip_draw_rect(&self, c: &Clip) -> (Rect, f64) {
        const FAR: f64 = 2048.0;
        let r = self.clip_rect(c);
        let x = self.x64(f64::from(c.position));
        let x0 = x.max(f64::from(self.grid.x) - FAR);
        let x1 = (x + f64::from(r.w)).min(f64::from(self.grid.right()) + FAR);
        (Rect::new(x0 as f32, r.y, (x1 - x0).max(0.0) as f32, r.h), x)
    }

    /// The body of a clip below its title strip (automation curves, notes, waveforms).
    pub fn body(&self, c: &Clip) -> Rect {
        let r = self.clip_rect(c);
        Rect::new(r.x, r.y + TITLE_H, r.w, (r.h - TITLE_H - 1.0).max(1.0))
    }
}

// ---------------------------------------------------------------------------------------------------------
// Time markers (§7a)

/// Add one every `n` bars (§7a): "<base> #1", "<base> #2" … every `n` bars from the time selection's start until its
/// end, over the whole song without one (OS).
fn add_every(s: &mut State, n: u32, base: &str) {
    let end = clips(&s.session).iter().map(|c| c.end()).max().unwrap_or(0);
    let (a, b) = s.playlist.range.unwrap_or((0, end));
    let step = (bar(&s.session) * n).max(1);
    let all = (a..b).step_by(step as usize).enumerate().map(|(k, t)| TimeMarker::new(t, &format!("{base} #{}", k + 1))).collect();
    add_markers(s, all);
}

/// Markers `all` added, one step.
fn add_markers(s: &mut State, all: Vec<TimeMarker>) {
    let commands = all.iter().map(|m| Command::AddMarker { marker: crate::control::command::MarkerIn::of(m) }).collect();
    if let Some(e) = arr_apply(s, ARRANGER_EDIT, commands) {
        s.message = Some(e);
    }
}

/// Marker `i`'s id, for a command.
fn marker_id(s: &mut State, i: usize) -> Option<u32> {
    if markers(&s.session).iter().any(|m| m.id.is_none()) {
        crate::control_ui::settle_ids(s);
    }
    markers(&s.session).get(i).map(|m| m.id.0)
}

/// `Command::SetMarker` on marker `i` setting nothing yet.
fn marker_cmd(s: &mut State, i: usize) -> Option<Command> {
    Some(Command::SetMarker { marker: marker_id(s, i)?, position: None, name: None, kind: None, numerator: None, denominator: None })
}

/// The current clip source (the current pattern unless another was picked).
pub fn source(s: &State) -> ClipSource {
    s.playlist.source.unwrap_or(ClipSource::Pattern(s.pattern().max(1)))
}

/// The source Draw and Paint place on `track`: the one it is locked to, else the current one (`source`).
pub fn source_for(s: &State, track: u16) -> ClipSource {
    track_info(&s.session, track).and_then(|t| t.clip_lock).unwrap_or_else(|| source(s))
}

/// What clips sharing source `src` are (`crate::motion::key`): they flash together (spec: ui/animations.md §4.7).
pub fn source_key(src: ClipSource) -> u64 {
    crate::motion::key(match src {
        ClipSource::Pattern(n) => (0u8, n),
        ClipSource::Channel(ch) => (1u8, ch),
    })
}

/// The playlist's snap setting with Main read as the global snap (§4); Events and Markers have no unit, as (none).
pub fn grid_snap(s: &State) -> Snap {
    s.playlist.snap.grid(s.global_snap.now).unwrap_or(Snap::None)
}

/// `sn`'s unit in ticks in the playlist: as [`Snap::ticks`], but a bar is the project's (its time signature).
pub fn snap_ticks(s: &State, sn: Snap, bar_w: f32) -> u32 {
    match sn {
        Snap::Bar => s.session.project.bar_ticks(),
        sn => sn.ticks(ppq(&s.session), bar_w),
    }
}

/// The playlist's current snap unit in ticks at the zoom `bar_w` ([`snap_ticks`]).
pub fn snap_unit(s: &State, bar_w: f32) -> u32 {
    snap_ticks(s, grid_snap(s), bar_w)
}

/// Events and Markers catch a target this close: in FL's playlist a click 6.4 px from a marker landed on it, 7.6 and
/// 8.4 px away on the tick under the pointer (ui/playlist.md §4).
const CATCH_PX: f32 = 7.0;

/// What Events and Markers catch in the playlist: its time markers (measured), or the starts and ends of the
/// arrangement's clips (`skip`: clips being dragged; Lemon Studio's reading of the piano roll's rule); the one nearest
/// `tick` within 7 px.
fn catch(s: &State, g: &PGeom, tick: f32, skip: &[usize]) -> Option<u32> {
    let targets: Vec<u32> = match s.playlist.snap {
        EditorSnap::Events => clips(&s.session).iter().enumerate().filter(|(i, _)| !skip.contains(i)).flat_map(|(_, c)| [c.position, c.end()]).collect(),
        EditorSnap::Markers => markers(&s.session).iter().map(|m| m.position).collect(),
        _ => return None,
    };
    targets.into_iter().map(|t| (t, (t as f32 - tick).abs() * g.ppt)).filter(|&(_, px)| px <= CATCH_PX).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(t, _)| t)
}

/// Where a click at `tick` lands (§4): the nearest unit (Cell: the start of the cell it is in), the tick under the
/// pointer for (none); under Events and Markers a clip edge or marker within 7 px, else the tick. Alt: no snapping.
pub fn snap_place(s: &State, g: &PGeom, tick: f32, alt: bool) -> u32 {
    let t = tick.max(0.0);
    if !alt && let Some(c) = catch(s, g, t, &[]) {
        return c;
    }
    let sn = grid_snap(s);
    if alt || sn == Snap::None {
        return t as u32;
    }
    let bars = Bars::new(&s.session);
    if sn == Snap::Bar {
        return bars.nearest(t);
    }
    // Units count from the start of the bar the tick is in (the same as from 0 while every bar is a multiple of it).
    let u = snap_ticks(s, sn, g.bar_w);
    let o = bars.floor(t as u32);
    let r = t - o as f32;
    o + if sn == Snap::Cell { r as u32 / u * u } else { (r / u as f32).round() as u32 * u }
}

/// The song position set on the ruler: down to the unit (Alt: the tick under the pointer).
fn snap_down(s: &State, g: &PGeom, tick: f32, alt: bool) -> u32 {
    let t = tick.max(0.0) as u32;
    if alt {
        return t;
    }
    if let Some(c) = catch(s, g, tick.max(0.0), &[]) {
        return c;
    }
    let o = Bars::new(&s.session).floor(t);
    if grid_snap(s) == Snap::Bar {
        return o;
    }
    let u = snap_unit(s, g.bar_w);
    t - (t - o) % u
}

/// A drag's delta for the edge at `from` (a moved clip's start, a resized edge): under Events and Markers the edge goes
/// to a clip edge or marker within 7 px (`skip`: the dragged clips); otherwise [`snap_delta`].
fn snap_edge(s: &State, g: &PGeom, from: u32, dt: f32, alt: bool, skip: &[usize]) -> i64 {
    match catch(s, g, from as f32 + dt, skip) {
        Some(c) if !alt => i64::from(c) - i64::from(from),
        _ if !alt && grid_snap(s) == Snap::Bar => i64::from(Bars::new(&s.session).nearest(from as f32 + dt)) - i64::from(from),
        _ => snap_delta(s, g, dt, alt),
    }
}

/// Snap a tick delta to the nearest snap unit.
pub fn snap_delta(s: &State, g: &PGeom, dt: f32, alt: bool) -> i64 {
    if alt {
        return dt.round() as i64;
    }
    let u = snap_unit(s, g.bar_w) as f32;
    ((dt / u).round() * u) as i64
}

/// Place a clip of the current source on `track` at `tick`; returns its index. With a brush of that source the clip
/// is a copy of it (§3): every property but its place, mute, group and selection.
pub fn place(s: &mut State, track: u16, tick: u32) -> usize {
    let src = source_for(s, track);
    let brush = brush(s);
    place_in(&mut s.session, src, track, tick, brush)
}

/// The clip brush as the session's `place_in` takes it.
pub fn brush(s: &State) -> Option<crate::edit::playlist::Brush> {
    s.playlist.brush.map(|c| (c, s.playlist.brush_whole))
}

/// The brush's source and the length its next clip gets (the one-click take, `one_click::tick_in`).
pub fn brush_len(s: &State) -> Option<(ClipSource, u32)> {
    let b = s.playlist.brush?;
    Some((b.source, if s.playlist.brush_whole { source_len(&s.session, b.source) } else { b.length }))
}

/// Clip `c` becomes the brush (§3).
pub fn set_brush(s: &mut State, c: Clip) {
    s.playlist.brush_whole = c.window.is_none() && c.length == source_len(&s.session, c.source);
    s.playlist.brush = Some(c);
}

/// A source picked in the picker becomes the current one. The brush keeps only its length and window when it is of
/// that source (no fades, no gain), and goes when it is of another (FL, measured for issue #381; spec:
/// ui/playlist.md §3).
pub fn pick_source(s: &mut State, src: ClipSource) {
    s.playlist.source = Some(src);
    if let ClipSource::Pattern(n) = src {
        s.set_pattern(n);
    }
    s.playlist.brush = match s.playlist.brush {
        Some(b) if b.source == src => Some(Clip { window: b.window, ..fresh_clip(&s.session, src, b.length) }),
        _ => None,
    };
}

/// Delete clips by index (selection indices are remapped). They ripple away (spec: ui/animations.md §4.10).
pub fn delete(s: &mut State, mut idx: Vec<usize>) {
    idx.sort_unstable();
    idx.dedup();
    let arrangement = s.session.project.current_arrangement;
    for &i in &idx {
        if let Some(c) = clips(&s.session).get(i).copied() {
            let selected = s.playlist.sel.contains(&i);
            s.motion.borrow_mut().ripple(c, selected, arrangement);
        }
    }
    remove(s, idx);
}

/// Delete clips by index with no ripple, for edits that move what is around them too. `idx` is sorted, without
/// duplicates.
fn remove(s: &mut State, idx: Vec<usize>) {
    let a = arr_mut(&mut s.session);
    for &i in idx.iter().rev() {
        if i < a.clips.len() {
            a.clips.remove(i);
        }
    }
    let sel = std::mem::take(&mut s.playlist.sel);
    s.playlist.sel = sel.into_iter().filter(|i| !idx.contains(i)).map(|i| i - idx.iter().filter(|&&d| d < i).count()).collect();
    s.playlist.hover_clip = None;
    s.session.dirty = true;
}

/// Clips an edit applies to: the selection, else all.
pub fn targets(s: &State) -> Vec<usize> {
    if s.playlist.sel.is_empty() { (0..clips(&s.session).len()).collect() } else { s.playlist.sel.clone() }
}

/// Shift+G: put the selected clips (and the groups they belong to) into one new group. Returns how many.
pub fn group_clips(s: &mut State) -> usize {
    let idx = with_groups(&s.session, s.playlist.sel.clone());
    if idx.len() < 2 {
        return 0;
    }
    // The selected clips' own groups count as used (FL: group 1 + loose clips regrouped became group 2).
    let used: Vec<u16> = clips(&s.session).iter().map(Clip::group).collect();
    let g = free_group(&used);
    let arr = arr_mut(&mut s.session);
    for &i in &idx {
        if let Some(c) = arr.clips.get_mut(i) {
            c.set_group(g);
        }
    }
    s.playlist.sel = idx.clone();
    s.session.dirty = true;
    idx.len()
}

/// Alt+G / Alt+U: take the selected clips' groups apart and deselect them, as FL does. Returns how many clips
/// left a group.
pub fn ungroup_clips(s: &mut State) -> usize {
    let idx = with_groups(&s.session, s.playlist.sel.clone());
    let arr = arr_mut(&mut s.session);
    let mut n = 0;
    for &i in &idx {
        if let Some(c) = arr.clips.get_mut(i).filter(|c| c.group() != 0) {
            c.set_group(0);
            n += 1;
        }
    }
    if n > 0 {
        s.playlist.sel.retain(|i| !idx.contains(i));
        s.session.dirty = true;
    }
    n
}

/// Alt+wheel: change the track height by FL's 6 px steps around the track under the mouse (§6).
pub fn zoom_rows(s: &mut State, grid: Rect, y: f32, notches: f32) {
    let row = s.playlist.row_h + ROW_STEP * notches.round();
    set_row_h(s, grid, y, row);
}

/// Set the track height (clamped to [`ROW_MIN`]..[`ROW_MAX`], whole 2 px steps like the saved view's 16 + 2h),
/// keeping the track at window y `y` in place.
pub fn set_row_h(s: &mut State, grid: Rect, y: f32, row: f32) {
    let rows = Rows::new(s);
    let cy = s.playlist_scroll.1 + (y - grid.y);
    let t = rows.at(cy.max(0.0));
    let frac = ((cy - rows.top(t)) / rows.height(t).max(1.0)).clamp(0.0, 1.0);
    s.playlist.row_h = ((row / 2.0).round() * 2.0).clamp(ROW_MIN, ROW_MAX);
    let rows = Rows::new(s);
    s.playlist_scroll.1 = (rows.top(t) + frac * rows.height(t) - (y - grid.y)).max(0.0);
}

/// Set the shown picker list's item pitch (clamped to [`PICK_ROW`]..[`PICK_ROW_MAX`], whole pixels), keeping the item at
/// the middle of the list's `view` (its height) in place.
pub fn set_pick_row(s: &mut State, view: f32, row: f32) {
    // The list's content: 3 px down, the items, 1 px under them (`views::playlist::picker`).
    let n = crate::views::playlist::pick_items(s).len() as f32;
    let max = |pitch: f32| (n * pitch + 4.0 - view).max(0.0);
    let old = s.playlist.pick_row();
    let scroll = s.playlist.pick_scroll.min(max(old));
    let mid = ((scroll + view / 2.0 - 3.0) / old).clamp(0.0, n);
    let new = row.round().clamp(PICK_ROW, PICK_ROW_MAX);
    s.playlist.pick_rows[s.playlist.picker as usize] = new;
    s.playlist.pick_scroll = (3.0 + mid * new - view / 2.0).clamp(0.0, max(new));
}

/// Take the project's stored playlist view (event 242): track height, time zoom and scroll (spec:
/// flp/events/playlist.md "Arranger view"). A project without one gets the default height. The song position starts
/// at the Start marker (§7a).
pub fn load_view(s: &mut State) {
    s.session.song_pos = start_marker(&s.session).unwrap_or(0);
    s.playlist.row_h = ROW_H;
    let Some(v) = s.session.project.playlist_view else { return };
    s.playlist.row_h = (v.row_px() as f32).clamp(ROW_MIN, ROW_MAX);
    let tpp = v.ticks_per_px();
    if tpp.is_finite() && tpp > 0.0 {
        s.playlist_bar_w = (f64::from(ref_bar(&s.session)) / tpp).clamp(4.0, 600.0) as f32;
        let left = v.left();
        let tpp = f64::from(ref_bar(&s.session)) / f64::from(s.playlist_bar_w);
        s.playlist_scroll.0 = if left.is_finite() { (left / tpp).max(0.0) as f32 } else { 0.0 };
    }
    s.playlist_scroll.1 = v.scroll_y() as f32;
}

/// Write the playlist's track height, time zoom and scroll into the project for saving (event 242).
pub fn store_view(s: &mut State) {
    let mut v = s.session.project.playlist_view.unwrap_or_else(|| os_model::PlaylistView::new(s.session.project.ppq));
    let tpp = f64::from(ref_bar(&s.session)) / f64::from(s.playlist_bar_w.max(1.0));
    v.set_ticks_per_px(tpp);
    v.set_left(f64::from(s.playlist_scroll.0) * tpp);
    v.set_scroll_y(s.playlist_scroll.1.max(0.0).round() as u32);
    v.set_height(((s.playlist.row_h.clamp(ROW_MIN, ROW_MAX) - ROW_MIN) / 2.0).round() as u32);
    crate::edit::playlist::put_view(&mut s.session, v);
}

/// Shift+Tab: the next of the common snap settings (Line, Cell, Beat, Bar, none); from any other setting, Line.
pub fn next_snap(p: EditorSnap) -> EditorSnap {
    const CYCLE: [Snap; 5] = [Snap::Line, Snap::Cell, Snap::Beat, Snap::Bar, Snap::None];
    let at = match p {
        EditorSnap::Grid(sn) => CYCLE.iter().position(|&x| x == sn),
        _ => None,
    };
    EditorSnap::Grid(at.map_or(Snap::Line, |i| CYCLE[(i + 1) % CYCLE.len()]))
}

/// Stretch mode (§9b): an audio clip resized to `len` ticks at `pos` keeps showing the same part of its sample: its
/// channel's stretch time becomes the whole sample's stretched length times the new / old clip length, the multiplier
/// back at 1, the method and pitch kept (FL does this). False when not stretching.
pub fn stretch_clip(s: &mut State, i: usize, orig: &Clip, pos: u32, len: u32) -> bool {
    let ClipSource::Channel(ch) = orig.source else { return false };
    let Some(&(_, base)) = s.playlist.stretch_base.iter().find(|b| b.0 == ch) else { return false };
    // Up to Lemon Sampler's longest TIME.
    let beats = (base * f64::from(len) / f64::from(orig.length.max(1))).clamp(1.0 / 192.0, 4096.0);
    crate::edit::playlist::set_stretch_time(&mut s.session, ch, beats);
    // The length that time allows (clamped), the window unchanged.
    let len = (f64::from(orig.length) * beats / base).round().max(1.0) as u32;
    let end = orig.position + orig.length;
    if let Some(c) = arr_mut(&mut s.session).clips.get_mut(i) {
        c.length = len;
        c.position = if pos != orig.position { end.saturating_sub(len) } else { pos };
    }
    s.session.dirty = true;
    true
}

/// What clip `i` of `count` is known by as it glides (`Motion::clip_glide`). Clips deleted or added change the count,
/// so a glide doesn't pass to the clip that takes the index.
pub fn glide_key(i: usize, count: usize) -> u64 {
    crate::motion::key(("clip glide", i, count))
}

/// Ctrl+B: duplicate the selection (or all clips) right after itself, or by the time selection's length.
pub fn duplicate(s: &mut State) {
    let idx = targets(s);
    let cs: Vec<Clip> = idx.iter().filter_map(|&i| clips(&s.session).get(i).copied()).collect();
    let (Some(a), Some(b)) = (cs.iter().map(|c| c.position).min(), cs.iter().map(Clip::end).max()) else { return };
    let span = match s.playlist.range {
        Some((r0, r1)) if r1 > r0 => r1 - r0,
        _ => {
            // Whole bars, as FL duplicates sections.
            let bar = bar(&s.session);
            (b - a).div_ceil(bar) * bar
        }
    };
    let arr = arr_mut(&mut s.session);
    let first = arr.clips.len();
    for c in cs {
        let mut n = c;
        n.position += span;
        n.set_id(0);
        arr.clips.push(n);
    }
    let n = arr.clips.len();
    regroup_copies(&mut s.session, first);
    s.playlist.sel = (first..n).collect();
    if let Some((r0, r1)) = s.playlist.range {
        s.playlist.range = Some((r0 + span, r1 + span));
    }
    s.session.dirty = true;
}

pub fn copy(s: &mut State) {
    let idx = if s.playlist.sel.is_empty() { Vec::new() } else { s.playlist.sel.clone() };
    s.playlist.clipboard = idx.iter().filter_map(|&i| clips(&s.session).get(i).copied()).collect();
}

/// Paste at the song position, keeping the clips' tracks and spacing.
pub fn paste(s: &mut State) {
    let cb = s.playlist.clipboard.clone();
    let Some(first) = cb.iter().map(|c| c.position).min() else { return };
    let at = s.session.song_pos;
    let arr = arr_mut(&mut s.session);
    let start = arr.clips.len();
    for c in cb {
        let mut n = c;
        n.position = at + (c.position - first);
        n.set_id(0);
        arr.clips.push(n);
    }
    let n = arr.clips.len();
    regroup_copies(&mut s.session, start);
    s.playlist.sel = (start..n).collect();
    s.session.dirty = true;
}

/// Insert the selection's length at its start. Slice and insert also splits the clips spanning that boundary.
fn insert_space(s: &mut State, slice_overlaps: bool) {
    let (r0, r1) = s.playlist.range.filter(|r| r.1 > r.0).unwrap_or_else(|| (s.session.song_pos, s.session.song_pos + bar(&s.session)));
    let len = r1 - r0;
    if slice_overlaps {
        slice(&mut s.session, r0, 0, TRACKS - 1);
    }
    let arr = arr_mut(&mut s.session);
    for c in &mut arr.clips {
        if c.position >= r0 {
            c.position += len;
        }
    }
    for m in &mut arr.markers {
        if m.position >= r0 {
            m.position += len;
        }
    }
    s.session.dirty = true;
}

/// Ctrl+Delete: remove the time selection and pull later clips left.
pub fn delete_space(s: &mut State) -> bool {
    let Some((r0, r1)) = s.playlist.range.filter(|r| r.1 > r.0) else { return false };
    let len = r1 - r0;
    // Cut clips at both edges, drop what lies inside, move the rest.
    for t in [r0, r1] {
        let ids: Vec<usize> = clips(&s.session).iter().enumerate().filter(|(_, c)| c.position < t && c.end() > t).map(|(i, _)| i).collect();
        for i in ids {
            split(&mut s.session, i, t);
        }
    }
    let inside: Vec<usize> = clips(&s.session).iter().enumerate().filter(|(_, c)| c.position >= r0 && c.end() <= r1).map(|(i, _)| i).collect();
    remove(s, inside);
    let arr = arr_mut(&mut s.session);
    for c in &mut arr.clips {
        if c.position >= r1 {
            c.position -= len;
        }
    }
    arr.markers.retain(|m| m.position < r0 || m.position >= r1);
    for m in &mut arr.markers {
        if m.position >= r1 {
            m.position -= len;
        }
    }
    s.playlist.sel.clear();
    s.session.dirty = true;
    true
}

/// Shift+Up / Down: move the selected clips' tracks (or the selected track) and their clips by `d`, swapping with
/// the neighbours (track names, colours and states go along).
pub fn shift_tracks(s: &mut State, d: i32) {
    let sel = s.playlist.sel.clone();
    if !sel.is_empty() {
        clip_ids(s);
        let all = clips(&s.session);
        let lo = sel.iter().filter_map(|&i| all.get(i)).map(|c| i32::from(c.track)).min().unwrap_or(0);
        let hi = sel.iter().filter_map(|&i| all.get(i)).map(|c| i32::from(c.track)).max().unwrap_or(0);
        if lo + d < 0 || hi + d >= i32::from(TRACKS) {
            return;
        }
        // The playlist's tracks are 1-based in commands.
        let commands = sel
            .iter()
            .filter_map(|&i| all.get(i))
            .map(|c| Command::SetClip { clip: c.id.0, position: None, track: Some((i32::from(c.track) + d) as u16 + 1), length: None, muted: None })
            .collect();
        if let Some(e) = arr_apply(s, ARRANGER_EDIT, commands) {
            s.message = Some(e);
        }
        return;
    }
    let t = i32::from(s.playlist.track);
    let u = t + d;
    if u < 0 || u >= i32::from(TRACKS) {
        return;
    }
    if let Some(e) = arr_apply(s, ARRANGER_EDIT, vec![Command::SwapPlaylistTracks { track: t as u16 + 1, with: u as u16 + 1 }]) {
        s.message = Some(e);
    }
    s.playlist.track = u as u16;
}

/// Delete track `t` with its clips (the rest move up).
pub fn delete_track(s: &mut State, t: u16) {
    let gone: Vec<usize> = clips(&s.session).iter().enumerate().filter(|(_, c)| c.track == t).map(|(i, _)| i).collect();
    remove(s, gone);
    let arr = arr_mut(&mut s.session);
    for c in &mut arr.clips {
        if c.track > t {
            c.track -= 1;
        }
    }
    let n = arr.tracks.len();
    for k in usize::from(t)..n - 1 {
        let next = arr.tracks[k + 1].clone();
        arr.tracks[k] = PlaylistTrack { number: arr.tracks[k].number, ..next };
    }
    arr.tracks[n - 1] = PlaylistTrack::new(n as u32);
    s.session.dirty = true;
}

/// Track LED: mute / unmute only this track. During a solo the other tracks stay as they are and the solo is over (its
/// saved states are forgotten), with "Restore previous state after solo" on or off, as in the channel rack and the
/// mixer: unmuting a second track after a solo leaves both on.
pub fn toggle_track(s: &mut State, t: u16) {
    s.playlist.solo = None;
    let mut on = tracks_on(s);
    if let Some(v) = on.get_mut(usize::from(t)) {
        *v = !*v;
    }
    put_tracks_on(s, on);
}

/// Ctrl+click / right-click on the LED: solo the track (others muted); again ends the solo (see [`end_solo`]). A solo
/// moved to another track keeps the states from before the first one.
pub fn toggle_solo(s: &mut State, t: u16) {
    // A solo no longer in effect (another arrangement shown, tracks moved or an undo since) is over: its saved states
    // belong to the tracks as they were, as in the channel rack and the mixer.
    if !solo_in_effect(s) {
        s.playlist.solo = None;
    }
    let mut states = tracks_on(s);
    if let Some((was, _)) = s.playlist.solo {
        states = end_solo(s);
        if was == t {
            return put_tracks_on(s, states);
        }
    }
    let on = (0..states.len()).map(|k| k == usize::from(t)).collect();
    s.playlist.solo = Some((t, states));
    put_tracks_on(s, on);
}

/// Whether the last solo still holds: its track alone on, in a playlist of as many tracks as when it started.
fn solo_in_effect(s: &mut State) -> bool {
    let Some((t, states)) = s.playlist.solo.clone() else { return false };
    let on = tracks_on(s);
    on.len() == states.len() && on.iter().enumerate().all(|(k, &v)| v == (k == usize::from(t)))
}

/// Unsolo: every track on, or, with "Restore previous state after solo" on, the states from before the solo (spec:
/// ui/settings-choices.md "Miscellaneous").
/// The states the solo ends with (the solo is over); the states now without one.
fn end_solo(s: &mut State) -> Vec<bool> {
    let now = tracks_on(s);
    match s.playlist.solo.take() {
        Some((_, states)) => {
            let back = crate::prefs::check(&crate::prefs::RESTORE_AFTER_SOLO);
            now.iter().enumerate().map(|(k, &v)| !back || states.get(k).copied().unwrap_or(v)).collect()
        }
        None => now,
    }
}

/// Make selected pattern and automation clips independent of the clips outside the selection.
fn make_unique(s: &mut State, idx: &[usize]) -> Result<Option<ClipSource>, String> {
    use crate::control::command::ClipIn;

    enum NewSource {
        Pattern(u16),
        Channel(usize),
    }

    clip_ids(s);
    let p = &s.session.project;
    let mut top = p.patterns.iter().map(|p| p.number).max().unwrap_or(0);
    let mut automation_copies = HashMap::new();
    let mut replacements = HashMap::new();
    let mut copies = Vec::new();
    let (mut last, mut last_pattern) = (None, None);
    for &i in idx {
        let Some(clip) = clips(&s.session).get(i) else { continue };
        let id = clip.id.0;
        if replacements.contains_key(&id) {
            continue;
        }
        let source = match clip.source {
            ClipSource::Pattern(n) => {
                top = top.max(n).checked_add(1).filter(|&n| n <= crate::edit::patterns::MAX)
                    .ok_or("Make unique: no room for another pattern")?;
                let base = p.pattern(n).and_then(|p| p.name.clone()).unwrap_or_else(|| format!("Pattern {n}"));
                copies.push(Command::CopyPattern { from: n, to: top, name: Some(format!("{base} #2")) });
                last_pattern = Some(top);
                NewSource::Pattern(top)
            }
            ClipSource::Channel(ch) => {
                let Some(channel) = p.channel(ch).filter(|ch| ch.kind == ChannelKind::Automation) else { continue };
                // Selected instances of one automation channel continue to share an editable curve.
                let result = *automation_copies.entry(channel.id.0).or_insert_with(|| {
                    let result = copies.len();
                    copies.push(Command::CloneChannel { channel: channel.id.0, at_end: true });
                    result
                });
                NewSource::Channel(result)
            }
        };
        replacements.insert(id, source);
        last = Some(id);
    }
    let Some(last) = last else { return Ok(None) };

    let sel = s.playlist.sel.clone();
    let result = crate::control_ui::command_then(s, "Make unique", copies, |s, results| {
        let clips = clips(&s.session).iter().map(|clip| {
            let mut record = ClipIn::of(clip, &s.session.project);
            match replacements.get(&clip.id.0) {
                Some(NewSource::Pattern(n)) => record.pattern = Some(*n),
                Some(NewSource::Channel(i)) => record.channel = Some(results[*i]["channel"].as_u64().unwrap_or_default() as u32),
                None => {}
            }
            record
        }).collect();
        vec![Command::SetClips { clips }]
    });
    // The operation leaves playlist order alone. Cloning a rack channel can clear the selection.
    s.playlist.sel = sel;
    result?;
    let source = clips(&s.session).iter().find(|clip| clip.id.0 == last).map(|clip| clip.source);
    s.playlist.source = source;
    if let Some(next) = last_pattern {
        s.set_pattern(next);
    }
    Ok(source)
}

#[derive(Clone, Copy)]
struct ClipSourceWindow {
    span: (f64, f64),
    keep_timeline_length: bool,
}

fn change_clip_source(s: &State, clip: u32, channel: Option<u32>, window: Option<ClipSourceWindow>) -> Command {
    let p = &s.session.project;
    let list = clips(&s.session).iter().map(|x| {
        let mut c = crate::control::command::ClipIn::of(x, p);
        if x.id.0 == clip {
            if let Some(channel) = channel {
                c.channel = Some(channel);
            }
            if (channel.is_some() && window.is_none()) || window.is_some_and(|window| window.keep_timeline_length) {
                c.copy_timeline_length(x);
            }
            if let Some(ClipSourceWindow { span: (a, b), .. }) = window {
                c.window = Some(vec![a, b]);
            }
        }
        c
    }).collect();
    Command::SetClips { clips: list }
}

/// Copy a channel and reassign the one clip to it, applying any new settings in the same undo step.
fn clone_clip_source(
    s: &mut State,
    channel: u32,
    clip: u32,
    name: &'static str,
    window: Option<ClipSourceWindow>,
    change: impl FnOnce(&State, u32) -> Vec<Command>,
) -> Result<u32, String> {
    let then = move |s: &State, r: &[serde_json::Value]| {
        let new = r[0]["channel"].as_u64().unwrap_or_default() as u32;
        let mut commands = change(s, new);
        commands.push(change_clip_source(s, clip, Some(new), window));
        commands
    };
    let r = crate::control_ui::command_then(s, name, vec![Command::CloneChannel { channel, at_end: true }], then)?;
    Ok(r[0]["channel"].as_u64().unwrap_or_default() as u32)
}

/// Make unique on an audio clip: copy its source channel and attach this clip to the copy.
pub fn make_unique_audio(s: &mut State, i: usize) -> Option<String> {
    clip_ids(s);
    let c = clips(&s.session).get(i)?;
    let ClipSource::Channel(ch) = c.source else { return None };
    let (channel, clip) = (s.session.project.channel(ch)?.id.0, c.id.0);
    let id = match clone_clip_source(s, channel, clip, "Make unique", None, |_, _| Vec::new()) {
        Ok(id) => id,
        Err(e) => return Some(e),
    };
    let made = s.session.project.channels.iter().find(|c| c.id.0 == id)?;
    s.playlist.source = Some(ClipSource::Channel(made.index));
    Some(format!("Made unique: {}", made.name.as_deref().unwrap_or_default()))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioClipPlayback {
    pub pitch: i32,
    pub pan: f64,
    pub reversed: bool,
}

impl AudioClipPlayback {
    fn of(channel: &os_model::Channel) -> Self {
        Self { pitch: channel.pitch_cents, pan: channel.pan, reversed: channel.sound.fx.flags & os_model::SampleFx::REVERSE != 0 }
    }
}

pub fn clip_playback(s: &State, i: usize) -> Option<(u32, AudioClipPlayback)> {
    let clip = clips(&s.session).get(i)?;
    let row = audio_clip_row(&s.session, clip)?;
    Some((clip.id.0, AudioClipPlayback::of(&s.session.project.channels[row])))
}

/// Mirror the audible file interval. The sampler adds its independent start offset to both trim points, so fold
/// that offset into the mirrored window and use a zero offset on the edited clip's own sampler channel.
fn reverse_window(s: &State, clip: &Clip, channel: &os_model::Channel) -> Result<(Option<(f64, f64)>, bool), String> {
    let offset = f64::from((channel.sound.start_offset() as f32).clamp(0.0, 1.0));
    if clip.window.is_none() && offset == 0.0 {
        return Ok((None, false));
    }
    if !reversible_sample_fx(channel.sound.fx) {
        return Err("Reverse with a trim or start offset requires time-dependent sample preprocessing to be off.".into());
    }
    let sound = &channel.sound;
    if sound.stretch_mode() != os_model::stretch_mode::RESAMPLE
        && (sound.stretch[..3] != [0; 3] || os_model::stretch_mode::realtime(sound.stretch_mode()))
    {
        return Err("Reverse with a trim or start offset requires Resample mode when stretching is active.".into());
    }
    let flags = sound.sampler_flags.unwrap_or(if channel.kind == ChannelKind::AudioClip {
        os_model::ChannelSound::AUDIO_CLIP_FLAGS
    } else {
        os_model::ChannelSound::DEFAULT_FLAGS
    });
    let path = channel.sample_path.as_deref().ok_or("Reverse needs the clip's sample file.")?;
    let wave = s.session.samples.wave(&s.session.settings, path).ok_or("Reverse could not read the clip's sample file.")?;
    if flags & os_model::ChannelSound::USE_LOOP != 0 {
        let loop_points = sound.loop_points.is_some_and(|[a, b]| b > a && (a > 0 || b < wave.frames as i64));
        let file = crate::plugins::resolve_sample(&s.session.settings, path);
        if loop_points || lemon_sampler::file_loops(Path::new(&file)) {
            return Err("Reverse with a trim or start offset requires loop playback to be off.".into());
        }
    }
    if wave.rate < 8_000 {
        return Err("Reverse with a trim or start offset requires a source sample rate of at least 8 kHz.".into());
    }
    let frames = wave.frames as f64;
    let to_frames = f64::from(wave.rate) / 1000.0;
    let (a, b) = clip.window.unwrap_or((0.0, frames / to_frames));
    let first = (frames * offset + a * to_frames).floor().clamp(0.0, frames);
    let last = (frames * offset + b * to_frames).round_ties_even().clamp(0.0, frames);
    if !offset.is_finite() || !a.is_finite() || !b.is_finite() || a < 0.0 || last <= first {
        return Err("Reverse needs a non-empty trim within the clip's sample.".into());
    }
    Ok((Some(((frames - last) / to_frames, (frames - first) / to_frames)), offset > 0.0))
}

/// Audio clip treatments use an ordinary sampler channel for playback. Fork it only when there is another user of
/// the channel, so a clip edit never changes the sound of another clip, pattern or layer.
pub fn edit_clip_playback(s: &mut State, id: u32, playback: AudioClipPlayback) -> Result<(), String> {
    let arrangement = s.session.project.arrangement().ok_or("Clip properties: the arrangement was removed")?;
    let clip = arrangement.clips.iter().find(|c| c.id.0 == id).ok_or("Clip properties: the clip was removed")?;
    let row = audio_clip_row(&s.session, clip).ok_or("Clip properties: the clip no longer plays audio")?;
    let p = &s.session.project;
    let ch = &p.channels[row];
    let was = AudioClipPlayback::of(ch);
    let pan_changed = (was.pan - playback.pan).abs() > 1e-9;
    if was.pitch == playback.pitch && !pan_changed && was.reversed == playback.reversed {
        return Ok(());
    }
    let (window, clear_offset) = if was.reversed != playback.reversed {
        reverse_window(s, clip, ch)?
    } else {
        (None, false)
    };
    let window = window.map(|span| ClipSourceWindow {
        span,
        keep_timeline_length: was.pitch == playback.pitch && clip.timeline_length == Some(clip.length)
            && crate::track_rec::has_capture_clock(&s.session, ch.index),
    });
    let src = clip.source;
    let row_id = ch.id.0;
    let index = ch.index;
    let shared = p.arrangements.iter().any(|a| {
        a.clips.iter().any(|c| c.id.0 != id && c.source == src)
            || a.tracks.iter().any(|t| t.clip_lock == Some(src) || t.link.channel == Some(index))
    }) || p.patterns.iter().any(|p| p.notes.iter().any(|n| n.channel == index))
        || p.channels.iter().any(|c| c.layer_children.contains(&index));
    let changes = move |s: &State, channel| {
        let mut commands = Vec::new();
        let mut set = Command::set_channel(channel);
        if let Command::SetChannel { pitch, pan, pitch_range, stretch, .. } = &mut set {
            if was.pitch != playback.pitch {
                *pitch = Some(playback.pitch);
                let c = s.session.project.channels.iter().find(|c| c.id.0 == channel).expect("clip channel exists");
                let need = playback.pitch.unsigned_abs().div_ceil(100) as u8;
                if need > c.misc.pitch_range {
                    *pitch_range = Some(need.min(48));
                }
                if !c.sound.channel_pitch_applies() {
                    *stretch = Some(os_model::stretch_mode::STRETCH as u32);
                }
            }
            if pan_changed {
                *pan = Some(playback.pan);
            }
        }
        if was.pitch != playback.pitch || pan_changed {
            commands.push(set);
        }
        if was.reversed != playback.reversed {
            commands.push(Command::SetSampleReverse {
                channel,
                reversed: playback.reversed,
                clear_offset,
            });
        }
        commands
    };
    if shared || clear_offset {
        clone_clip_source(s, row_id, id, "Clip properties", window, changes)?;
    } else {
        let mut commands = changes(s, row_id);
        if window.is_some() {
            commands.push(change_clip_source(s, id, None, window));
        }
        crate::control_ui::command(s, "Clip properties", None, commands)?;
    }
    Ok(())
}

/// Make unique as sample on an audio clip: render its source window, fades, gain and channel playback settings to a
/// WAV beside the project. The replacement plays the whole file through the original live mixer path. One undo step.
pub fn make_unique_sample(s: &mut State, i: usize) -> String {
    let Some(c) = clips(&s.session).get(i).copied() else { return "Make unique as sample: no clip".into() };
    let ClipSource::Channel(ch) = c.source else { return "Make unique as sample: not an audio clip".into() };
    let Some(row) = s.session.project.channels.iter().position(|x| x.index == ch) else { return "Make unique as sample: the clip's channel is gone".into() };
    // Render the clip at its timeline position with the tempo that plays it there. Keep timing sources, while
    // the replacement still runs through the original live mixer path.
    let mut p = s.session.project.clone();
    p.tempo = Some(s.tempo());
    p.mixer = vec![os_model::MixerTrack::new(0)];
    p.channels[row].mixer_track = 0;
    master_input(&mut p);
    let tempo_target = |word| target::same(word, target::TEMPO);
    // Preserve the pattern clips' layout and length for scheduling tempo events, while silencing their notes.
    for pattern in &mut p.patterns {
        pattern.controls.retain(|control| tempo_target(control.kind));
        for note in &mut pattern.notes {
            note.group |= os_model::Note::MUTED;
        }
    }
    let tempo_channels: std::collections::HashSet<_> = p.automations.iter_mut().filter_map(|automation| {
        automation.targets.retain(|&word| tempo_target(word));
        (!automation.targets.is_empty()).then_some(automation.channel)
    }).collect();
    let mut alone = c;
    alone.muted = false;
    // A fade the automatic crossfades derived from its neighbours (no handle bit) is theirs.
    if !alone.fade_in_set() {
        alone.set_fade_in_length(0.0);
    }
    if !alone.fade_out_set() {
        alone.set_fade_out_length(0.0);
    }
    if let Some(arr) = p.arrangement_mut() {
        arr.clips.retain(|clip| track_on(&s.session, clip.track) && match clip.source {
            ClipSource::Pattern(_) => true,
            ClipSource::Channel(ch) => tempo_channels.contains(&ch),
        });
        arr.clips.push(alone);
        if let Some(track) = arr.tracks.get_mut(usize::from(alone.track)) {
            track.enabled = true;
        }
    }
    let rate = 44100;
    let mut lib = os_engine::SampleLibrary::new(crate::factory_folder::dir(&s.session.settings));
    let mut e = os_engine::Engine::new(&p, &mut lib, rate, os_engine::PlayMode::Song);
    e.set_span(u64::from(c.position), u64::from(c.end()));
    let first_frame = e.position();
    let mut audio = e.render_all(512);
    let Some(last_frame) = e.song_end_frame().filter(|&frame| frame > first_frame) else {
        return "Make unique as sample: could not render the clip's time span".into();
    };
    audio.resize(2 * (last_frame - first_frame) as usize, 0.0);
    let dir = render_dir(s);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return format!("Make unique as sample: {e}");
    }
    let base: String = crate::edit::rack::channel_name(&s.session, row).chars().map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let file = (1..).map(|k| dir.join(if k == 1 { format!("{base} (unique).wav") } else { format!("{base} (unique {k}).wav") })).find(|f| !f.exists()).expect("unbounded");
    let written = std::fs::File::create(&file).and_then(|f| {
        let mut w = std::io::BufWriter::new(f);
        os_engine::wav::write_f32_stereo(&mut w, rate, &audio)
    });
    if let Err(e) = written {
        return format!("Make unique as sample: {e}");
    }
    let path = file.to_string_lossy().into_owned();
    if s.session.samples.wave(&s.session.settings, &path).is_none() {
        return format!("Make unique as sample: could not read back {}", file.display());
    }
    // A plain audio clip channel for the new sample, on the old one's mixer track and in its colour, and the clip
    // playing all of it: one step.
    crate::mixer::track_ids(s);
    clip_ids(s);
    let old = &s.session.project.channels[row];
    let add = Command::AddChannel {
        name: std::path::Path::new(&path).file_stem().map(|n| n.to_string_lossy().into_owned()),
        plugin: None,
        sample: Some(path.clone()),
        track: crate::edit::mixer::track(&s.session, old.mixer_track).map(|m| m.id.0),
        kind: Some("audio_clip".into()),
        color: crate::control::command::color_text(old.color),
        target: None,
        points: Vec::new(),
        children: Vec::new(),
    };
    let clip = clips(&s.session)[i].id.0;
    let then = move |s: &State, r: &[serde_json::Value]| -> Vec<Command> {
        let id = r.first().and_then(|v| v["channel"].as_u64()).unwrap_or(0) as u32;
        let p = &s.session.project;
        let list = clips(&s.session)
            .iter()
            .map(|x| {
                if x.id.0 != clip {
                    return crate::control::command::ClipIn::of(x, p);
                }
                let mut cl = *x;
                cl.window = None;
                cl.set_gain(1.0);
                cl.set_fade_in(None);
                cl.set_fade_out(None);
                cl.set_fade_in_tension(0.0);
                cl.set_fade_out_tension(0.0);
                let mut c = crate::control::command::ClipIn::of(&cl, p);
                (c.pattern, c.channel) = (None, Some(id));
                c.preserve_timeline_length(x.length);
                c
            })
            .collect();
        let values = std::collections::BTreeMap::from([("main_pitch".to_string(), 0.0)]);
        vec![Command::SetMisc { channel: id, values }, Command::SetClips { clips: list }]
    };
    if let Err(e) = crate::control_ui::command_then(s, "Make unique as sample", vec![add], then) {
        return format!("Make unique as sample: {e}");
    }
    if let Some(index) = s.session.project.channels.last().map(|c| c.index) {
        s.playlist.source = Some(ClipSource::Channel(index));
    }
    format!("Made unique as sample: {}", file.display())
}

/// First track at or below `from` with no clips overlapping `[a, b)`.
pub fn free_track(s: &State, from: u16, a: u32, b: u32) -> u16 {
    (from..TRACKS).find(|&t| !clips(&s.session).iter().any(|c| c.track == t && c.position < b && c.end() > a)).unwrap_or(from)
}

/// The track below the last one that has clips.
pub fn track_after_used(s: &State) -> u16 {
    clips(&s.session).iter().map(|c| c.track + 1).max().unwrap_or(0).min(TRACKS - 1)
}

/// Create an automation clip for `target` (§8): a new type-5 channel named `name` (its colour from
/// `State::clip_colors`), two flat points at `value`,
/// a clip over the time selection, else `automation_span` (spec: plugins/plugin-parameters.md §5), on the first free
/// track below the last used one. The channel becomes the rack's only selected one, in the filter group "Automation"
/// with the filter on it, as the original's rack shows after every Create automation clip (spec: ui/channel-rack.md
/// §19, measured 2026-11-02).
pub fn create_automation(s: &mut State, tgt: u32, name: &str, value: f64) -> u16 {
    // One undo step, "Create automation clip": the channel, its group and the filter, the clip and the control's start
    // value while "Initialize controls automatically" is on (spec: ui/settings-choices.md "Advanced: Initialize
    // controls automatically").
    let value = value.clamp(0.0, 1.0);
    let init = crate::init::automatic(&s.session.settings, tgt, value).is_some();
    crate::control_ui::settle_ids(s);
    crate::follow::keep_rack_view(s);
    let name = unique_channel_name(&s.session, name);
    let index = s.session.project.channels.iter().map(|c| c.index + 1).max().unwrap_or(0);
    let (a, b) = match s.playlist.range {
        Some((r0, r1)) if r1 > r0 => (r0, r1),
        _ => automation_span(s),
    };
    let beats = f64::from(b - a) / f64::from(ppq(&s.session));
    let points = os_flp::project::new_automation(index, tgt, value, beats).points.iter().map(crate::control::command::PointIn::of).collect();
    // Spec: ui/settings-choices.md "Light mode and clip note colours (2026-10-16)" (`clip_colors`).
    let color = crate::control::command::color_text(Some(s.session.clip_colors.new_channel(index)));
    let first = vec![Command::AddChannel { name: Some(name), plugin: None, sample: None, track: None, kind: Some("automation".into()), color, target: Some(tgt), points, children: Vec::new() }];
    let track = free_track(s, track_after_used(s), a, b);
    let made = crate::control_ui::command_then(s, crate::history::CREATE_AUTOMATION, first, |s, r| {
        let id = r.first().and_then(|v| v["channel"].as_u64()).map(|id| id as u32);
        let Some(row) = s.session.project.channels.iter().position(|c| Some(c.id.0) == id) else { return Vec::new() };
        let mut v: Vec<Command> = crate::rack::join_group_cmd(s, row, "Automation").into_iter().collect();
        v.push(Command::AddClip { track: track + 1, position: a, length: Some(b - a), pattern: None, channel: id });
        if init {
            v.push(Command::SetStartValue { target: tgt, value: Some(value) });
        }
        v
    });
    if let Err(e) = made {
        s.message = Some(e);
        return index;
    }
    if let Some(row) = s.session.project.channels.iter().position(|c| c.index == index) {
        s.selected_channel = row;
        s.rack.select_only(row);
    }
    if let Some(i) = clips(&s.session).iter().rposition(|c| c.source == ClipSource::Channel(index)) {
        s.playlist.sel = vec![i];
    }
    s.playlist.source = Some(ClipSource::Channel(index));
    s.playlist.picker = PickKind::Automation;
    index
}

/// Turn into automation clip (spec: ui/event-editor.md §5): an automation clip channel at the end of the rack named
/// `name` (made unique), linked to `target`, with `points`, in the rack group "Automation" and the playlist's clip
/// source, as ADD > Automation clip makes one; the control's events leave the selected pattern. One undo step.
/// Returns its rack row.
pub fn automation_channel(s: &mut State, target: u32, name: &str, points: Vec<os_model::AutoPoint>) -> usize {
    match converted_automation_channel(s, target, name, points, os_model::TempoRange::LEGACY) {
        Ok(row) => row,
        Err(error) => {
            s.message = Some(error);
            0
        }
    }
}

pub(crate) fn converted_automation_channel(
    s: &mut State, target: u32, name: &str, points: Vec<os_model::AutoPoint>, range: os_model::TempoRange,
) -> Result<usize, String> {
    crate::control_ui::settle_ids(s);
    crate::follow::keep_rack_view(s);
    let name = unique_channel_name(&s.session, name);
    let index = s.session.project.channels.iter().map(|c| c.index + 1).max().unwrap_or(0);
    let color = crate::control::command::color_text(Some(s.session.clip_colors.new_channel(index)));
    let points = points.iter().map(crate::control::command::PointIn::of).collect();
    let first = vec![Command::AddChannel { name: Some(name), plugin: None, sample: None, track: None, kind: Some("automation".into()), color, target: Some(target), points, children: Vec::new() }];
    let n = s.pattern();
    crate::control_ui::command_then(s, crate::events::TURN_INTO_CLIP, first, |s, r| {
        let Some(id) = r.first().and_then(|v| v["channel"].as_u64()).map(|id| id as u32) else { return Vec::new() };
        let Some(row) = s.session.project.channels.iter().position(|c| c.id.0 == id) else { return Vec::new() };
        let mut v: Vec<Command> = crate::rack::join_group_cmd(s, row, "Automation").into_iter().collect();
        if range != os_model::TempoRange::LEGACY {
            let (min, max) = range.bounds();
            v.push(Command::SetAutomationTempoRange { channel: id, min, max });
        }
        // The control's events leave the pattern: the clip drives it now.
        if let Some(p) = s.session.project.pattern(n).filter(|p| p.controls.iter().any(|c| os_model::target::same(c.kind, target))) {
            let kept = p.controls.iter().filter(|c| !os_model::target::same(c.kind, target));
            let controls = kept.map(|c| crate::control::command::ControlIn { position: c.position, value: c.value, channel: None, param: None, kind: Some(c.kind), id: (c.id.0 != 0).then_some(c.id.0) }).collect();
            v.push(Command::SetControls { pattern: p.id.0, controls });
        }
        v
    })?;
    s.playlist.source = Some(ClipSource::Channel(index));
    s.playlist.picker = PickKind::Automation;
    s.session.project.channels.iter().position(|c| c.index == index).ok_or_else(|| "Could not find the new automation clip".into())
}

/// Where a new automation clip goes without a time selection (spec: ui/settings-choices.md "Miscellaneous: seven
/// more checks, Default template and Startup project", "Create automation clips at the playback position"): from the
/// song position with the check on, from bar 1 with it off; to the song's end (the largest end of a clip that is not
/// muted, audio/song-structure.md) when that lies after the start, else for the current pattern's length.
pub fn automation_span(s: &State) -> (u32, u32) {
    let a = if crate::prefs::check(&crate::prefs::AUTOMATION_AT_PLAYBACK_POSITION) { s.session.song_pos } else { 0 };
    let end = clips(&s.session).iter().filter(|c| !c.muted).map(|c| c.end()).max().unwrap_or(0);
    let b = if end > a { end } else { a + source_len(&s.session, ClipSource::Pattern(s.pattern())).max(1) };
    (a, b)
}

/// ADD > Audio clip and ADD > Automation clip (spec: ui/add-clip-channels.md §3): a channel of `kind` at the end of
/// the rack named "Audio Clip" / "Automation Clip" (made unique), on the master, the only selected channel, in the
/// rack filter group "Audio" / "Automation" with the filter on it, and the playlist's clip source; no clip is
/// placed. An audio clip has no sample and the default stretch and declick settings; an automation clip has FL's
/// two default points and no target. One undo step. Returns the rack row.
pub fn add_clip_channel(s: &mut State, kind: ChannelKind) -> usize {
    let audio = kind == ChannelKind::AudioClip;
    let name = unique_channel_name(&s.session, if audio { "Audio Clip" } else { "Automation Clip" });
    let color = (!audio).then(|| Rgb::new(0x5a, 0x74, 0x4c));
    let group = if audio { "Audio" } else { "Automation" };
    let row = add_kind_channel(s, if audio { "Add audio clip" } else { "Add automation clip" }, if audio { "audio_clip" } else { "automation" }, name, color, Vec::new(), Some(group));
    s.selected_channel = row;
    s.rack.select_only(row);
    crate::rack::autosize(s);
    let index = s.session.project.channels.get(row).map_or(0, |c| c.index);
    s.playlist.source = Some(ClipSource::Channel(index));
    s.playlist.picker = if audio { PickKind::Audio } else { PickKind::Automation };
    row
}

/// A channel of kind `kind` (`Command::AddChannel`) named `name`, in filter group `group` (made when the project has
/// none, and shown), one step `step`; the rack's selection and the clip source before it go back with its undo
/// (`follow::RackView`). Its row.
fn add_kind_channel(s: &mut State, step: &'static str, kind: &str, name: String, color: Option<Rgb>, children: Vec<u32>, group: Option<&str>) -> usize {
    let view = crate::follow::RackView::now(s);
    let c = Command::AddChannel {
        name: Some(name),
        plugin: None,
        sample: None,
        track: None,
        kind: Some(kind.into()),
        color: crate::control::command::color_text(color),
        target: None,
        points: Vec::new(),
        children,
    };
    let join = |s: &State, r: &[serde_json::Value]| -> Vec<Command> {
        let id = r.first().and_then(|v| v["channel"].as_u64()).unwrap_or(0) as u32;
        let row = s.session.project.channels.iter().position(|c| c.id.0 == id);
        group.zip(row).and_then(|(g, row)| crate::rack::join_group_cmd(s, row, g)).into_iter().collect()
    };
    let id = match crate::control_ui::command_then(s, step, vec![c], join) {
        Ok(r) => r.first().and_then(|v| v["channel"].as_u64()).unwrap_or(0) as u32,
        Err(e) => {
            s.message = Some(e);
            return s.session.project.channels.len().saturating_sub(1);
        }
    };
    if let Some(step) = s.session.history.newest_id() {
        s.rack_views.insert(step, view);
    }
    s.session.project.channels.iter().position(|c| c.id.0 == id).unwrap_or(s.session.project.channels.len().saturating_sub(1))
}

/// ADD > Layer (spec: ui/add-clip-channels.md §4, Lemon Studio's design): a layer channel at the end of the rack named
/// "Layer" (made unique), on the master, at full volume so its children keep their levels; its children are the
/// channels selected in the rack, in rack order (FL's Set children, done at once). It becomes the only selected
/// channel. One undo step. Returns the rack row.
pub fn add_layer_channel(s: &mut State) -> usize {
    crate::mixer::track_ids(s);
    let children: Vec<u32> = s.rack.sel.iter().filter_map(|&r| s.session.project.channels.get(r)).map(|c| c.id.0).collect();
    let name = unique_channel_name(&s.session, "Layer");
    let row = add_kind_channel(s, "Add layer", "layer", name, None, children, None);
    s.selected_channel = row;
    s.rack.select_only(row);
    row
}

/// Add an audio clip channel for a sample file and place it at `tick` on `track` (§9). The channel's colour comes from
/// `State::clip_colors`.
pub fn add_audio_clip(s: &mut State, path: &str, track: u16, tick: u32) -> Option<usize> {
    add_audio_clip_as(s, path, track, tick, "Arranger edit")
}

/// `add_audio_clip` as the undo step `name` (One-click audio recording's "Recorded items").
pub fn add_audio_clip_as(s: &mut State, path: &str, track: u16, tick: u32, name: &'static str) -> Option<usize> {
    s.session.samples.wave(&s.session.settings, path)?;
    let c = Command::AddAudioClip { path: path.to_string(), track: track + 1, position: tick, mixer: None };
    let r = crate::control_ui::command(s, name, None, vec![c]).ok()?;
    let clip = r.first().and_then(|v| v["clip"].as_u64())? as u32;
    clips(&s.session).iter().position(|c| c.id.0 == clip)
}

/// `add_audio_clip_as` with no undo step of its own (the caller took one), its channel on mixer track `mixer` (`None`:
/// the track after the highest any channel uses).
pub fn add_audio_clip_in(s: &mut State, path: &str, track: u16, tick: u32, mixer: Option<u16>) -> Option<usize> {
    let brush = brush(s);
    crate::follow::around(s, |s| add_audio_clip_on(&mut s.session, path, track, tick, mixer, brush))
}

// ---------------------------------------------------------------------------------------------------------
// Automation points (§8)

/// Height of a value in a clip body.
pub fn value_y(body: Rect, v: f64) -> f32 {
    snap(f64::from(body.bottom()) - 2.0 - v * f64::from(body.h - 4.0))
}

pub fn value_at_y(body: Rect, y: f32) -> f64 {
    f64::from(((body.bottom() - 2.0 - y) / (body.h - 4.0).max(1.0)).clamp(0.0, 1.0))
}

/// The text shown for an automation value: the target's own unit where known (spec: audio/voice-levels.md "Values
/// from automation").
pub fn value_text(s: &State, ch: u16, v: f64) -> String {
    let Some(auto) = s.session.project.automation(ch) else { return format!("{:.0}%", v * 100.0) };
    if auto.targets.len() > 1 && point_unit(auto) == PointUnit::Normalized {
        return format!("{:.0}%", v * 100.0);
    }
    let tgt = auto.target().map(target::decode);
    match tgt {
        Some(target::Target::Tempo) => format!("{:.3} BPM", f64::from(auto.tempo_range.value_at(v)) / 1000.0),
        Some(target::Target::ChannelPan(_) | target::Target::MixerPan(_)) => crate::knobs::pan_text(((v - 0.5) * 2.0) as f32),
        Some(target::Target::ChannelPitch(_)) => format!("{:+} cents", os_engine::laws::auto_pitch_cents(v)),
        Some(target::Target::MainVolume | target::Target::MixerVolume(_) | target::Target::MixerSend(..)) => crate::views::mixer::fader_db_text(v),
        Some(target::Target::MixerSeparation(_)) => crate::mixer::sep_text((2.0 * v - 1.0).clamp(-1.0, 1.0)),
        // The rack's swing knob, mixer box and LED as they show the value (spec: flp/events/automation.md "Targets").
        Some(target::Target::MainSwing) => format!("{:.0}%", f64::from(target::swing_of(v)) / 1.28),
        Some(target::Target::MainPitch) => format!("{:+} cents", target::main_pitch_of(v)),
        Some(target::Target::ChannelMixerTrack(_)) => crate::views::rack::insert_name(target::mixer_track_of(v, crate::mixer::max_insert(&s.session.project))),
        Some(target::Target::ChannelOn(_)) => (if target::channel_on(v) { "On" } else { "Off" }).into(),
        Some(target::Target::SlotOn(..)) => (if v.round_ties_even() == 1.0 { "On" } else { "Off" }).into(),
        Some(t @ (target::Target::ChannelParam(..) | target::Target::SlotParam(..))) => {
            crate::params_ui::value_text(s, t, v).unwrap_or_else(|| format!("{:.0}%", v * 100.0))
        }
        _ => format!("{:.0}%", v * 100.0),
    }
}

// ---------------------------------------------------------------------------------------------------------
// Menus (§10)

pub fn options_menu(s: &State, x: f32, y: f32) -> Popup {
    let snap_items = snap_items(s);
    let tools = PlTool::ALL.iter().map(|&t| PItem::new(format!("{t:?}"), Cmd::Tool(t)).mark(Mark::Radio(s.playlist.tool == t))).collect();
    let items = vec![
        PItem::sub(
            "Edit",
            vec![
                PItem::new("Undo", Cmd::Undo).key("Ctrl+Z"),
                PItem::new("Cut", Cmd::Cut).key("Ctrl+X"),
                PItem::new("Copy", Cmd::Copy).key("Ctrl+C"),
                PItem::new("Paste", Cmd::Paste).key("Ctrl+V"),
                PItem::new("Duplicate", Cmd::Duplicate).key("Ctrl+B"),
                PItem::new("Delete", Cmd::Delete).key("Del"),
                PItem::sep(),
                PItem::new("Shift left", Cmd::ShiftTime(-1)).key("Shift+Left"),
                PItem::new("Shift right", Cmd::ShiftTime(1)).key("Shift+Right"),
                PItem::new("Shift up", Cmd::ShiftTracks(-1)).key("Shift+Up"),
                PItem::new("Shift down", Cmd::ShiftTracks(1)).key("Shift+Down"),
                PItem::new("Make unique", Cmd::MakeUnique).key("Shift+Ctrl+C"),
                PItem::sep(),
                PItem::new("Mute", Cmd::Mute(true)).key("Alt+M"),
                PItem::new("Unmute", Cmd::Mute(false)).key("Shift+Alt+M"),
                PItem::sep(),
                PItem::new("Insert space", Cmd::InsertSpace).key("Ctrl+Ins"),
                PItem::new("Slice and insert space", Cmd::SliceInsertSpace).key("Ctrl+Alt+Ins"),
                PItem::new("Delete space", Cmd::DeleteSpace).key("Ctrl+Del"),
            ],
        ),
        PItem::sub(
            "Tools",
            vec![
                PItem::new("Consolidate arranger selection", Cmd::Consolidate).key("Ctrl+Alt+C"),
                PItem::new("Export all arranger tracks", Cmd::ExportTracks),
                PItem::new("Chop selected clips at grid", Cmd::ChopClips(None)),
                PItem::new("Merge selected clips", Cmd::MergeClips),
                PItem::new("Quick quantize start times", Cmd::QuantizeStarts),
            ],
        ),
        PItem::sub("Tool", tools),
        PItem::sub("Snap", snap_items),
        PItem::sub(
            "Select",
            vec![
                PItem::new("Deselect", Cmd::Deselect).key("Ctrl+D"),
                PItem::new("Select all", Cmd::SelectAll).key("Ctrl+A"),
                PItem::new("Select by selected source", Cmd::SelectSource).key("Shift+C"),
                PItem::new("Select muted", Cmd::SelectMuted),
                PItem::new("Invert selection", Cmd::InvertSelection).key("Shift+I"),
                PItem::sep(),
                PItem::new("Select time around selection", Cmd::SelectTime).key("Ctrl+Enter"),
            ],
        ),
        PItem::sub(
            "Group",
            vec![PItem::new("Group", Cmd::GroupClips).key("Shift+G"), PItem::new("Ungroup", Cmd::UngroupClips).key("Alt+G")],
        ),
        PItem::sub(
            "Zoom",
            vec![
                PItem::new("Zoom in", Cmd::ZoomIn).key("PgUp"),
                PItem::new("Zoom out", Cmd::ZoomOut).key("PgDn"),
                PItem::new("Zoom out far", Cmd::ZoomAll).key("Shift+4"),
                PItem::new("Zoom on selection", Cmd::ZoomSelection).key("Shift+5"),
            ],
        ),
        PItem::sub("Time markers", time_marker_items(s)),
        PItem::sub("Quantize song jumps", jump_items(s)),
        PItem::sep(),
        PItem::new("Reset empty tracks", Cmd::ResetEmptyTracks),
        PItem::sep(),
        PItem::new("Prepare for performance mode", Cmd::PerfPrepare),
        PItem::new("Performance mode", Cmd::PerfToggle).key("Ctrl+P").mark(Mark::Check(crate::perform_ui::on(s))),
        PItem::new("Performance clip progress", Cmd::PerfClipProgress).mark(Mark::Check(s.playlist.perf_clip_progress)),
        PItem::new("Performance track progress", Cmd::PerfTrackProgress).mark(Mark::Check(s.playlist.perf_track_progress)),
        PItem::new("Ctrl+click triggers +Scene", Cmd::PerfPlusScene).mark(Mark::Check(s.playlist.perf_plus_scene)),
        PItem::new("Velocity picks sub-clips", Cmd::PerfVelocitySubclips).mark(Mark::Check(s.playlist.perf_velocity_subclips)),
    ];
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// The ▸ menu's Time markers submenu (§7a), in FL's order. FL's Ctrl+T for Add auto is not bound: in Lemon Studio
/// Ctrl+T switches the typing keyboard. Add two... is greyed without a time selection, as in FL. Add one every and
/// Add key marker open their lists as menus of their own (a submenu holds no submenus here).
fn time_marker_items(s: &State) -> Vec<PItem> {
    let two = PItem::new("Add two...", Cmd::AddTwoMarkers);
    vec![
        PItem::new("Add one...", Cmd::AddMarker).key("Alt+T"),
        PItem::new("Add auto", Cmd::AddAutoMarker),
        if s.playlist.range.is_some() { two } else { two.off() },
        PItem { children: every_items(), ..PItem::new("Add one every", Cmd::MarkerEveryMenu) },
        PItem::new("Add jump to next bar", Cmd::AddJumpMarker),
        PItem::new("Add time signature change...", Cmd::AddSignature).key("Shift+Alt+T"),
        PItem { children: key_items(s), ..PItem::new("Add key marker", Cmd::KeyMarkerMenu) },
        PItem::new("Place loop", Cmd::PlaceLoop).key("Shift+T"),
        PItem::new("Delete", Cmd::DeleteMarkers),
        PItem::new("Change to marker loop", Cmd::ToMarkerLoop),
    ]
}

/// Quantize song jumps ▸ (§7a): Off, Beats, Bars, 2, 4 or 8 bars.
fn jump_items(s: &State) -> Vec<PItem> {
    JUMP_UNITS.iter().enumerate().map(|(k, l)| PItem::new(*l, Cmd::JumpQuantize(k as u8)).mark(Mark::Radio(s.playlist.jump_quantize == k as u8))).collect()
}

const JUMP_UNITS: [&str; 6] = ["Off", "Beats", "Bars", "2 bars", "4 bars", "8 bars"];

/// The unit a song position move waits for while the song plays (Quantize song jumps), in ticks; `None` = Off. Bars
/// are the project's (time signature markers do not change them).
pub fn jump_unit(s: &State) -> Option<u32> {
    let bar = s.session.project.bar_ticks();
    match s.playlist.jump_quantize {
        1 => Some(u32::from(s.session.project.ppq.max(1))),
        2 => Some(bar),
        3 => Some(bar * 2),
        4 => Some(bar * 4),
        5 => Some(bar * 8),
        _ => None,
    }
}

/// Add key marker ▸ (§7a), FL's two columns: "Root note" with C … B (radio), then "Scale" with Default, Black notes
/// and the scale list; the scale last added is checked.
pub fn key_items(s: &State) -> Vec<PItem> {
    let pl = &s.playlist;
    let mut items = vec![PItem::head("Root note")];
    items.extend(os_model::NOTE_NAMES.iter().enumerate().map(|(k, n)| PItem::new(*n, Cmd::KeyRoot(k as u8)).mark(Mark::Radio(pl.key_root == k as u8))));
    items.extend([PItem::col(), PItem::head("Scale")]);
    let check = |k: i32| Mark::Check(pl.key_scale == k);
    items.extend([PItem::new("Default", Cmd::AddKeyMarker(-1)).mark(check(-1)), PItem::new("Black notes", Cmd::AddKeyMarker(-2)).mark(check(-2)), PItem::sep()]);
    items.extend(os_model::SCALES.iter().enumerate().map(|(k, (n, _))| PItem::new(*n, Cmd::AddKeyMarker(k as i32)).mark(check(k as i32))));
    items
}

/// Add one every ▸ (§7a): every bar, 2, 4 or 8 bars.
fn every_items() -> Vec<PItem> {
    [(1, "Bar"), (2, "2 bars"), (4, "4 bars"), (8, "8 bars")].into_iter().map(|(n, l)| PItem::new(l, Cmd::MarkerEvery(n))).collect()
}

/// The magnet's Snap menu and the ▸ menu's Snap submenu (§4): Main, Line, Cell, (none) to Bar, Events and Markers.
fn snap_items(s: &State) -> Vec<PItem> {
    let now = s.playlist.snap;
    let radio = |p: EditorSnap| PItem::new(p.label(), Cmd::Snap(p)).mark(Mark::Radio(now == p));
    let mut items = vec![radio(EditorSnap::Main), PItem::sep(), radio(EditorSnap::Grid(Snap::Line)), radio(EditorSnap::Grid(Snap::Cell)), PItem::sep()];
    items.extend(Snap::MENU.iter().filter(|sn| !matches!(sn, Snap::Line | Snap::Cell)).map(|&sn| radio(EditorSnap::Grid(sn))));
    items.extend([PItem::sep(), radio(EditorSnap::Events), radio(EditorSnap::Markers)]);
    items
}

pub fn snap_menu(s: &State, x: f32, y: f32) -> Popup {
    Popup { x, y, items: snap_items(s), sub: None, scroll: [0; 2] }
}

/// The commands of a picker item's menu (§10a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickCmd {
    Preview,
    SelectInPlaylist,
    Group,
    Rename,
    ChangeColor,
    RandomColor,
    LoadSample,
    EditSample,
    CutItself,
    Clone,
    Delete,
}

/// Runs a picker item's command on the channel with index `ch` (§10a).
fn pick(app: &mut App, c: PickCmd, ch: u16) -> Option<String> {
    let row = app.state.session.project.channels.iter().position(|x| x.index == ch)?;
    let src = ClipSource::Channel(ch);
    let at = crate::patterns::box_at_mouse(app.mouse);
    let s = &mut app.state;
    match c {
        PickCmd::Preview => {
            // The source as one clip of its own length (the fitted length, else that of a clip of it).
            let fit = audio_fits(&s.session).and_then(|f| f.get(&ch).copied().flatten()).map(|fit| fit.ticks.round().max(1.0) as u32);
            let len = fit.or_else(|| clips(&s.session).iter().find(|c| c.source == src).map(|c| c.length))?;
            app.preview_clip(&Clip::new(0, len, 0, src));
        }
        PickCmd::SelectInPlaylist => s.playlist.sel = clips(&s.session).iter().enumerate().filter(|(_, c)| c.source == src).map(|(i, _)| i).collect(),
        PickCmd::Group => crate::rack::open_box(s, crate::rack::RBox::GroupSel, at),
        PickCmd::Rename => crate::rack::open_box(s, crate::rack::RBox::Channel(row), at),
        PickCmd::ChangeColor => {
            crate::rack::open_box(s, crate::rack::RBox::Channel(row), at);
            if let Some(b) = s.pat_ui.name_box.as_mut() {
                b.palette = true;
            }
        }
        PickCmd::RandomColor => {
            crate::edit::rack::random_color(&mut s.session, row, u64::from(ch));
            s.session.dirty = true;
        }
        PickCmd::LoadSample => return crate::rack::run(app, crate::rack::RCmd::LoadSample(row)),
        PickCmd::EditSample => return edit_sample(app, row),
        // Through the rack's command, so it is one undo step there too.
        PickCmd::CutItself => return crate::rack::run(app, crate::rack::RCmd::CutItself(row)),
        PickCmd::Clone => crate::rack::clone_rows(app, &[row]),
        PickCmd::Delete => crate::rack::ask_delete(s, vec![row]),
    }
    None
}

/// Edit sample... of a picker item (Lemon Studio's design; the original opens its audio editor): rack row `row`'s
/// sample goes into Tesla on the master track, its first Tesla when that holds no sample, else a new one in the first
/// free slot, as Open capture in audio editor puts the retro audio capture there (spec: plugins/tesla/README.md
/// "Recording into Tesla from Lemon Studio"). Tesla keeps the file's path; the channel keeps its sample as it was.
fn edit_sample(app: &mut App, row: usize) -> Option<String> {
    let path = app.state.session.project.channels.get(row)?.sample_path.clone().filter(|p| !p.is_empty())?;
    let file = std::path::PathBuf::from(crate::plugins::resolve_sample(&app.state.session.settings, &path));
    let name = file.file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
    // A WAV keeps its own sample format; other files are decoded as the engine plays them.
    let sample = match std::fs::read(&file).map_err(|e| e.to_string()).and_then(|b| tesla::wav::read(&b)) {
        Ok(s) => s,
        Err(_) => match os_engine::sample::load(&file) {
            Ok(s) => tesla::sample::Sample::from_channels(s.rate, vec![s.left, s.right], tesla::sample::Format::Float32),
            Err(e) => return Some(format!("{name} could not be read: {e}")),
        },
    };
    let text = file.to_string_lossy().into_owned();
    if app.tesla_for_recording(0, |s| {
        s.sample = sample;
        s.path = text;
    }) {
        Some(format!("{name} is in the audio editor"))
    } else {
        app.state.message.take()
    }
}

/// "Edit automation clip..." of a parameter menu (spec: plugins/plugin-parameters.md §5.2, a Lemon Studio choice): the
/// playlist comes to the front with automation clip channel `ch` as the current clip source, its clips in the shown
/// arrangement selected, and the first of them in view (its start at the left edge, its track at the top). Whether the
/// arrangement has one.
pub fn reveal_source(s: &mut State, ch: u16) -> bool {
    let src = ClipSource::Channel(ch);
    s.playlist.source = Some(src);
    s.playlist.picker = PickKind::Automation;
    s.playlist.sel = clips(&s.session).iter().enumerate().filter(|(_, c)| c.source == src).map(|(i, _)| i).collect();
    s.raise(crate::app::Win::Playlist);
    let Some(first) = clips(&s.session).iter().filter(|c| c.source == src).min_by_key(|c| (c.position, c.track)).copied() else { return false };
    s.playlist_scroll.0 = first.position as f32 / ref_bar(&s.session) as f32 * s.playlist_bar_w;
    s.playlist_scroll.1 = Rows::new(s).top(first.track);
    true
}

pub fn point_menu(s: &State, ch: u16, i: usize, x: f32, y: f32) -> Popup {
    let a = s.session.project.automation(ch);
    let n = a.map_or(0, |a| a.points.len());
    let mode = a.and_then(|a| a.points.get(i)).map(|p| p.mode);
    let title = PItem { head: true, ..PItem::new(format!("Point {}/{}", i + 1, n), Cmd::Nothing) };
    let mut items = vec![title, PItem::new("Delete", Cmd::PointDelete(ch, i))];
    items.push(PItem::head("Mode"));
    for m in AutoMode::MENU {
        items.push(PItem::new(m.name(), Cmd::PointMode(ch, i, m)).mark(Mark::Radio(mode == Some(m))));
    }
    items.push(PItem::sep());
    items.push(PItem::new("Copy value", Cmd::PointCopy(ch, i)));
    items.push(if s.value_clip.is_some() { PItem::new(paste_label(s), Cmd::PointPaste(ch, i)) } else { PItem::new("Paste value", Cmd::Nothing).off() });
    items.push(PItem::new("Enter value...", Cmd::PointValue(ch, i)));
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// "Paste value" with the copied value as a percentage, as FL writes it ("Paste value (23%)").
pub fn paste_label(s: &State) -> String {
    match s.value_clip {
        Some(v) => format!("Paste value ({}%)", (v * 100.0).round()),
        None => "Paste value".to_string(),
    }
}

pub fn track_menu(s: &State, t: u16, x: f32, y: f32) -> Popup {
    let on = track_on(&s.session, t);
    let colors: Vec<PItem> = [
        ("Default", None),
        ("Red", Some(Rgb::new(0xa0, 0x40, 0x40))),
        ("Orange", Some(Rgb::new(0xb0, 0x6c, 0x34))),
        ("Green", Some(Rgb::new(0x5a, 0x8c, 0x4a))),
        ("Teal", Some(Rgb::new(0x3c, 0x7c, 0x78))),
        ("Blue", Some(Rgb::new(0x48, 0x6c, 0xa4))),
        ("Purple", Some(Rgb::new(0x80, 0x52, 0x84))),
    ]
    .into_iter()
    .map(|(n, c)| PItem::new(n, Cmd::TrackColor(t, c)))
    .collect();
    let height = track_info(&s.session, t).and_then(|track| track.height).unwrap_or_default();
    let mut sizes = [("Follow vertical zoom", 0), ("Compact", 28), ("Medium", 56), ("Large", 96), ("Extra large", 144)]
        .into_iter()
        .map(|(label, pixels)| PItem::new(label, Cmd::TrackHeight(t, pixels)).mark(Mark::Radio(height == pixels)))
        .collect::<Vec<_>>();
    sizes.push(PItem::sep());
    sizes.push(PItem::new("Custom height...", Cmd::TrackHeightValue(t)));
    let items = vec![
        PItem::head("Track"),
        PItem::new("Rename...", Cmd::TrackRename(t)),
        PItem::sub("Height", sizes),
        PItem::sub("Color", colors),
        PItem::sub("Track mode", crate::track_links_ui::mode_items(s, t, |m| Cmd::TrackMode(t, m))),
        PItem::sep(),
        PItem::new("Mute", Cmd::TrackMute(t)).mark(Mark::Check(!on)),
        PItem::new("Solo", Cmd::TrackSolo(t)).mark(Mark::Check(s.playlist.solo.as_ref().is_some_and(|x| x.0 == t))),
        PItem::new("Mute all clips", Cmd::TrackMuteClips(t, true)),
        PItem::new("Unmute all clips", Cmd::TrackMuteClips(t, false)),
        PItem::sep(),
        PItem::new("Group with above track", Cmd::TrackGroup(t)).mark(Mark::Check(track_info(&s.session, t).is_some_and(|x| x.grouped))),
        PItem::new("Collapse group", Cmd::GroupCollapse(t))
            .mark(Mark::Check(group_track(&s.session, t).or(Some(t)).and_then(|g| track_info(&s.session, g)).is_some_and(|x| x.collapsed))),
        PItem::sep(),
        PItem::new("Insert one", Cmd::TrackInsert(t)),
        PItem::new("Delete one", Cmd::TrackDelete(t)),
        PItem::new("Move up", Cmd::TrackUp(t)),
        PItem::new("Move down", Cmd::TrackDown(t)),
        PItem::sep(),
        PItem::sub("Performance settings", perf_items(&s.session, t)),
    ];
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// The actions a time marker can take, as its menu lists them (§7a), with their kinds (spec: flp/events/playlist.md
/// "Marker kinds").
pub const MARKER_ACTIONS: [(&str, u8); 9] = [
    ("None", TimeMarker::PLAIN),
    ("Start", TimeMarker::START),
    ("Loop", TimeMarker::LOOP),
    ("Marker loop", TimeMarker::MARKER_LOOP),
    ("Marker skip", TimeMarker::SKIP),
    ("Marker pause", TimeMarker::PAUSE),
    ("Time signature", TimeMarker::SIGNATURE),
    ("Start recording", TimeMarker::PUNCH_IN),
    ("Stop recording", TimeMarker::PUNCH_OUT),
];

/// The marker row's own items (§7a), acting at `tick`: away from the markers they are its whole menu.
pub fn lane_items(tick: u32) -> Vec<PItem> {
    vec![
        PItem::new("Add marker...", Cmd::MarkerAddAt(tick)),
        PItem::new("Add time signature...", Cmd::MarkerSigAt(tick)),
        PItem::new("Place loop", Cmd::PlaceLoopAt(tick)),
    ]
}

pub fn lane_menu(tick: u32, x: f32, y: f32) -> Popup {
    Popup { x, y, items: lane_items(tick), sub: None, scroll: [0; 2] }
}

/// The short right-click menu of the toolbar's and the mixer's knobs and faders: "Reset" for a knob or fader,
/// "Create automation clip" (§8) and the initial value's items (`crate::init_ui::items`) when the control can be automated,
/// "Enter value..." when it takes one (spec: ui/type-in-value.md §8).
pub fn knob_menu(s: &State, auto: Option<(u32, String, f64)>, typein: Option<crate::typein::Target>, x: f32, y: f32) -> Popup {
    // Reset first, as on the rack's and the mixer's knobs (spec: ui/mixer.md §6.3, ui/channel-rack.md §19).
    let reset = match typein {
        Some(crate::typein::Target::Knob(k)) => Some(crate::knobs::Control::Knob(k)),
        Some(crate::typein::Target::Fader(t)) => Some(crate::knobs::Control::Fader(t)),
        _ => None,
    };
    let mut items: Vec<PItem> = reset.map(|c| PItem::new("Reset", Cmd::Reset(c))).into_iter().collect();
    let events = crate::events::menu_item(auto.as_ref(), None);
    let event_window = crate::events::window_item(auto.as_ref(), None);
    let target = auto.as_ref().map(|a| a.0);
    if let Some((tgt, name, value)) = auto {
        let [init, delete] = crate::init_ui::items(s, Some((tgt, value)));
        items.extend([
            PItem::head("Automation"),
            PItem::new("Create automation clip", Cmd::CreateAutomation(tgt, name, value)),
            init,
            delete,
            events,
            event_window,
        ]);
        if let Some(ch) = crate::params::driving_clip(&s.session, tgt) {
            items.push(PItem::new("Edit automation clip...", Cmd::Param(crate::params::PCmd::EditClip(ch))));
        }
        items.extend(crate::automation_ui::clip_items(s, tgt));
    }
    if typein.is_some() {
        items.extend(crate::remote_ui::menu_items(s, typein));
    }
    if let Some(tgt) = target {
        items.extend(crate::automation_ui::controller_items(s, tgt));
    }
    if let Some(t) = typein {
        items.extend([PItem::head("Value"), PItem::new("Enter value...", Cmd::TypeIn(t))]);
    }
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

// ---------------------------------------------------------------------------------------------------------
// Mouse

/// Drags inside the playlist.
#[derive(Debug, Clone)]
pub enum PlDrag {
    /// `fresh` = the clip was just placed (its undo step stays even without a move).
    Move { x0: f32, y0: f32, orig: Vec<(usize, Clip)>, fresh: bool },
    ResizeL { x0: f32, orig: Vec<(usize, Clip)> },
    ResizeR { x0: f32, orig: Vec<(usize, Clip)> },
    Slip { x0: f32, i: usize, orig: Clip },
    Erase,
    Mute { on: bool },
    Paint { track: u16, start: u32, len: u32 },
    /// A box from (x0, y0): the clips it touches join `base`, or with `toggle` (Shift, the Select tool) change from how
    /// they are in `base`.
    Marquee { x0: f32, y0: f32, base: Vec<usize>, toggle: bool },
    Slice { y0: f32 },
    /// Right button held on empty grid: a horizontal drag turns into a slice (§3).
    RightPending { x0: f32, y0: f32 },
    ZoomBox { x0: f32, y0: f32 },
    Playback,
    SongPos,
    /// A slot held with the mouse in performance mode (Press Hold & stop, Hold & motion).
    Perform,
    TimeSel { t0: u32 },
    Marker { i: usize, dt: i64, t0: u32 },
    Point { ch: u16, clip: usize, i: usize, x0: f32, y0: f32, beat0: f64, v0: f64, lock: Option<bool> },
    Tension { ch: u16, i: usize, last_y: f32, tension: f32 },
    /// An audio clip's fade-in (`out` false) or fade-out handle (§9a).
    Fade { clip: usize, out: bool },
    FadeTension { clip: usize, out: bool, y0: f32, t0: f32 },
    /// An audio clip's gain handle: dB from where the drag started.
    Gain { clip: usize, y0: f32, db0: f32 },
    /// A crossfade's handle (§9a): later clip `b`, earlier clip `a`, `b`'s gain at the middle when the drag started.
    Crossfade { a: usize, b: usize, y0: f32, m0: f64 },
}

/// The handles an audio clip shows while the mouse is over it (§9a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    FadeIn,
    FadeOut,
    TensionIn,
    TensionOut,
    Gain,
    /// The handle in the middle of a crossfade (on the later clip).
    Crossfade,
}

/// Tension per logical pixel of a tension-handle drag, and dB per pixel of a gain drag (§9a, OS: FL's per-pixel
/// steps at 150 %).
const TENSION_PER_PX: f32 = 0.28;
const DB_PER_PX: f32 = 0.15;
/// Logical pixels of a crossfade-handle drag per unit of the later clip's gain at the middle (§9a, OS: 1/120 per
/// pixel).
const XFADE_PX: f64 = 120.0;

/// A crossfade as drawn (§9a): later clip `b`'s fade-in and earlier clip `a`'s fade-out across their overlap, from `x0`
/// to `x1` on `b`'s body, and the two tensions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Xfade {
    pub a: usize,
    pub b: usize,
    pub x0: f32,
    pub x1: f32,
    pub t_in: f32,
    pub t_out: f32,
}

/// The crossfade handle (§9a), drawn and grabbed alike: its x at the overlap's middle, the y of the later clip's gain
/// there (the big circle) and of the earlier clip's (the small ring), on `b`'s body.
pub fn xfade_handle(g: &PGeom, b: &Clip, x: &Xfade) -> (f32, f32, f32) {
    let body = g.body(b);
    let y = |v: f64| body.bottom() - v as f32 * body.h;
    ((x.x0 + x.x1) / 2.0, y(os_model::fade_curve(0.5, f64::from(x.t_in))), y(os_model::fade_curve(0.5, f64::from(x.t_out))))
}

/// Radius of the crossfade handle's big circle, and how far from its middle a press grabs it.
pub const XFADE_R: f32 = 4.5;
const XFADE_GRAB: f32 = 6.0;

/// The middle of a fade curve drawn across `body` from `x0` to `x1` (the same height for a fade-in and a fade-out).
pub fn fade_mid(body: Rect, x0: f32, x1: f32, tension: f32, _out: bool) -> (f32, f32) {
    let v = os_model::fade_curve(0.5, f64::from(tension)) as f32;
    ((x0 + x1) / 2.0, body.bottom() - v * body.h)
}

/// The handle of audio clip `i` under (x, y), if any (§9a).
pub fn handle_at(s: &State, g: &PGeom, i: usize, x: f32, y: f32) -> Option<Handle> {
    let c = clips(&s.session).get(i)?;
    if !is_audio_clip(&s.session, g, c) || c.muted || !matches!(s.playlist.tool, PlTool::Draw | PlTool::Paint | PlTool::Select) {
        return None;
    }
    let body = g.body(c);
    let (fx_in, fx_out) = fade_xs(&s.session, g, c);
    let near = |hx: f32, hy: f32, r: f32| (x - hx).abs() <= r && (y - hy).abs() <= r;
    // A crossfade's handle, on the later clip (§9a).
    if let Some(xf) = crossfade(&s.session, g, i).filter(|xf| xf.x1 - xf.x0 > 10.0) {
        let (hx, hy, _) = xfade_handle(g, c, &xf);
        if near(hx, hy, XFADE_GRAB) {
            return Some(Handle::Crossfade);
        }
    }
    if let Some((_, t)) = c.stored_fade_in().filter(|_| !managed(&s.session, c, false)) {
        let (mx, my) = fade_mid(body, body.x, fx_in, t, false);
        if fx_in - body.x > 10.0 && near(mx, my, 5.0) {
            return Some(Handle::TensionIn);
        }
    }
    if let Some((_, t)) = c.stored_fade_out().filter(|_| !managed(&s.session, c, true)) {
        let (mx, my) = fade_mid(body, fx_out, body.right(), t, true);
        if body.right() - fx_out > 10.0 && near(mx, my, 5.0) {
            return Some(Handle::TensionOut);
        }
    }
    if near(fx_in + 3.0, body.y + 3.0, 5.0) {
        return Some(Handle::FadeIn);
    }
    if near(fx_out - 3.0, body.y + 3.0, 5.0) {
        return Some(Handle::FadeOut);
    }
    if near(body.cx(), body.bottom() - 2.0, 6.0) {
        return Some(Handle::Gain);
    }
    None
}

/// Hint text of a clip handle.
pub fn handle_hint(c: &Clip, h: Handle) -> String {
    match h {
        Handle::FadeIn => format!("Fade in: {:.0} ms", c.stored_fade_in().map_or(0.0, |f| f.0)),
        Handle::FadeOut => format!("Fade out: {:.0} ms", c.stored_fade_out().map_or(0.0, |f| f.0)),
        Handle::TensionIn => format!("Fade in tension: {:+.2}", c.fade_in_tension()),
        Handle::TensionOut => format!("Fade out tension: {:+.2}", c.fade_out_tension()),
        Handle::Gain => format!("Clip gain: {:+.1} dB", 20.0 * c.gain().log10()),
        Handle::Crossfade => format!("Crossfade tension: {:+.2}", c.fade_in_tension()),
    }
}

/// Edge of a clip under x: -1 left, 1 right, 0 body.
fn edge(r: Rect, x: f32) -> i32 {
    let z = EDGE.min(r.w / 4.0);
    if x <= r.x + z {
        -1
    } else if x >= r.right() - z {
        1
    } else {
        0
    }
}

fn handle_value(c: &Clip, h: Handle) -> f32 {
    match h {
        Handle::FadeIn => c.stored_fade_in().map_or(0.0, |f| f.0),
        Handle::FadeOut => c.stored_fade_out().map_or(0.0, |f| f.0),
        Handle::TensionIn | Handle::Crossfade => c.fade_in_tension(),
        Handle::TensionOut => c.fade_out_tension(),
        Handle::Gain => 20.0 * c.gain().log10(),
    }
}

fn handle_menu(i: usize, h: Handle, x: f32, y: f32) -> Popup {
    let (title, enter, reset) = match h {
        Handle::FadeIn => ("Fade in", "Enter duration (ms)...", "Reset fade in"),
        Handle::FadeOut => ("Fade out", "Enter duration (ms)...", "Reset fade out"),
        Handle::TensionIn => ("Fade in curve", "Enter tension...", "Reset curve"),
        Handle::TensionOut => ("Fade out curve", "Enter tension...", "Reset curve"),
        Handle::Crossfade => ("Crossfade curve", "Enter tension...", "Reset curve"),
        Handle::Gain => ("Clip gain", "Enter gain (dB)...", "Reset gain"),
    };
    let mut items = vec![
        PItem::head(title),
        PItem::new(enter, Cmd::ClipHandleValue(i, h)),
        PItem::new(reset, Cmd::SetClipHandle(i, h, 0.0)),
    ];
    let tension = match h {
        Handle::FadeIn => Some(Handle::TensionIn),
        Handle::FadeOut => Some(Handle::TensionOut),
        Handle::Gain => None,
        _ => Some(h),
    };
    if let Some(tension) = tension {
        items.push(PItem::sub("Curve", [
            ("Slow rise", -4.0),
            ("Default", 0.0),
            ("Fast rise", 4.0),
        ].into_iter().map(|(label, v)| PItem::new(label, Cmd::SetClipHandle(i, tension, v))).collect()));
    }
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

fn set_handle(s: &mut State, id: u32, h: Handle, value: f32) -> Option<String> {
    if !value.is_finite() {
        return Some("Enter a finite number".into());
    }
    let i = clips(&s.session).iter().position(|c| c.id.0 == id)?;
    let mut c = clips(&s.session)[i];
    let other = match h {
        Handle::FadeIn => c.stored_fade_out().map_or(0.0, |f| f.0),
        Handle::FadeOut => c.stored_fade_in().map_or(0.0, |f| f.0),
        _ => 0.0,
    };
    let ms = (f64::from(c.length) * fade_ms_per_tick(&s.session)) as f32;
    let length = value.clamp(0.0, (ms - other).max(0.0));
    let tension = value.clamp(-40.0, 40.0);
    let crossfade = (h == Handle::Crossfade).then(|| {
        os_model::crossfade::partner_before(&s.session.project, clips(&s.session), i)
    }).flatten();
    match h {
        Handle::FadeIn => c.set_fade_in((length > 0.0).then(|| (length, c.fade_in_tension()))),
        Handle::FadeOut => c.set_fade_out((length > 0.0).then(|| (length, c.fade_out_tension()))),
        Handle::TensionIn | Handle::Crossfade => c.set_fade_in_tension(tension),
        Handle::TensionOut => c.set_fade_out_tension(tension),
        Handle::Gain => c.set_gain(10f32.powf(value.clamp(-60.0, 24.0) / 20.0)),
    }
    let mut list = clips(&s.session).to_vec();
    list[i] = c;
    if let Some(other) = crossfade {
        list[other].set_fade_out_tension(os_model::crossfade::opposite(tension));
    }
    if list == clips(&s.session) {
        return None;
    }
    let p = &s.session.project;
    let list = list.iter().map(|c| crate::control::command::ClipIn::of(c, p)).collect();
    arr_apply(s, ARRANGER_EDIT, vec![Command::SetClips { clips: list }])
}

/// Mouse press on the grid. `right` = the right button.
pub fn press_grid(app: &mut App, grid: Rect, right: bool) {
    let (x, y) = app.mouse;
    let s = &mut app.state;
    s.playlist.popup = None;
    let g = PGeom::new(s, grid);
    let track = g.track_at(y);
    let tick = g.tick_at(x).max(0.0);
    let hit = clip_at(&s.session, &g, x, y);
    let tool = s.playlist.tool;
    let alt = app.alt;

    // Performance mode: a click on a clip in the zone launches it, a right click stops its track (spec:
    // ui/performance-mode.md §3).
    if let Some((ci, (t, _))) = hit.and_then(|ci| crate::perform_ui::slot_of(s, ci).map(|slot| (ci, slot))) {
        let now = app.state.session.transport.playing().then(|| app.state.session.transport.tick().max(0.0) as u32);
        let s = &mut app.state;
        if right {
            crate::perform_ui::stop(s, t, now, alt);
            s.message = Some(format!("{}: stopping", track_name(&s.session, t)));
        } else if app.ctrl {
            // Ctrl+click: the clip's clip group, track group or column as a scene (§3a).
            let plus = s.playlist.perf_plus_scene;
            s.message = crate::perform_ui::trigger_clip_scene(s, ci, now, alt, plus);
        } else {
            s.message = crate::perform_ui::trigger(s, ci, now, alt, app.shift);
            if s.session.perform.held.is_some() {
                app.drag = Some(Drag::Pl(PlDrag::Perform));
            }
        }
        return app.invalidate();
    }

    // Audio clip handles: fades, fade tensions and gain.
    if let Some(ci) = hit {
        if let Some(h) = handle_at(s, &g, ci, x, y) {
            if right {
                s.playlist.popup = Some(handle_menu(ci, h, x, y));
                return app.invalidate();
            }
            arr_begin(s, ARRANGER_EDIT);
            let c = clips(&s.session)[ci];
            app.drag = Some(Drag::Pl(match h {
                Handle::FadeIn => PlDrag::Fade { clip: ci, out: false },
                Handle::FadeOut => PlDrag::Fade { clip: ci, out: true },
                Handle::TensionIn => PlDrag::FadeTension { clip: ci, out: false, y0: y, t0: c.fade_in_tension() },
                Handle::TensionOut => PlDrag::FadeTension { clip: ci, out: true, y0: y, t0: c.fade_out_tension() },
                Handle::Gain => PlDrag::Gain { clip: ci, y0: y, db0: 20.0 * c.gain().log10() },
                Handle::Crossfade => {
                    let a = crossfade(&s.session, &g, ci).map_or(ci, |xf| xf.a);
                    PlDrag::Crossfade { a, b: ci, y0: y, m0: os_model::fade_curve(0.5, f64::from(c.fade_in_tension())) }
                }
            }));
            app.hint = Cow::Owned(handle_hint(&c, h));
            app.invalidate();
            return;
        }
    }

    // Automation points: drag, add, menu (Draw / Paint / Select tools) (§8).
    if let Some(ci) = hit {
        let c = clips(&s.session)[ci];
        // Open the title strip's menu before checking double-clicks on the clip body.
        let r = g.clip_rect(&c);
        if !right && x < r.x + 14.0 && y < r.y + TITLE_H && r.w > 20.0 {
            s.playlist.popup = Some(clip_menu(s, ci, r.x, r.y + TITLE_H));
            return;
        }
        // Double-clicking an audio clip opens its channel's sampler and selects that channel in the rack (§9); a
        // pattern clip makes its pattern the current one and opens the piano roll (§2b, as FL does). Which modifier
        // opens what on an audio clip is General ▸ Input ▸ Manage shortcuts' (`crate::shortcuts::clip_double_click`):
        // with neither row's modifier (a row set to "(disabled)"), the second click is a plain one.
        if !right && matches!(tool, PlTool::Draw | PlTool::Paint | PlTool::Select) {
            let audio = audio_clip_row(&s.session, &c);
            if audio.is_some() || matches!(c.source, ClipSource::Pattern(_)) {
                let now = crate::anim::now();
                let double = s.playlist.last_clip.is_some_and(|(i, t)| i == ci && now.duration_since(t).as_millis() < 450);
                s.playlist.last_clip = (!double).then_some((ci, now));
                let opens = audio.map(|_| crate::shortcuts::clip_double_click(alt));
                if double && opens != Some(None) {
                    // The clips sharing its source flash (spec: ui/animations.md §4.7).
                    s.motion.get_mut().flash(source_key(c.source));
                    if let Some(row) = audio {
                        match opens.flatten() {
                            Some(crate::shortcuts::ClipOpen::Channel) => {
                                s.rack.select_only(row);
                                s.session.pending_open = Some(row);
                                app.focus_channel(row);
                            }
                            Some(crate::shortcuts::ClipOpen::Properties) => {
                                run(app, Cmd::ClipProperties(ci));
                            }
                            None => {}
                        }
                    } else {
                        run(app, Cmd::ClipEditSource(ci));
                    }
                    app.invalidate();
                    return;
                }
            }
        }
        let auto_clip = matches!(c.source, ClipSource::Channel(ch) if s.session.project.automation(ch).is_some());
        if auto_clip && matches!(tool, PlTool::Draw | PlTool::Paint | PlTool::Select) && g.body(&c).contains(x, y) {
            let ClipSource::Channel(ch) = c.source else { return };
            if right && app.shift && !app.ctrl {
                // Shift+right-click takes the envelope level at the insertion position, independently of pointer y.
                let at = if alt { tick } else { snap_round(s, &g, tick, false) as f32 };
                let (from, to) = window(&s.session, &c);
                let beat = from + f64::from(at - c.position as f32) / f64::from(g.ppq);
                if (from..to).contains(&beat)
                    && let Some(a) = s.session.project.automation(ch)
                    && !a.points.iter().any(|point| point.beat == beat)
                    && let Some(value) = a.value_at(beat)
                {
                    auto_edit(s, ch, |s| split_point(&mut s.session, ch, beat, value));
                    app.hint = Cow::Owned(value_text(s, ch, value));
                }
                return app.invalidate();
            }
            if !app.ctrl && let Some(i) = point_near(&s.session, &g, ci, x, y) {
                if right {
                    s.playlist.popup = Some(point_menu(s, ch, i, x, y));
                    return;
                }
                auto_begin(s, ch, ARRANGER_EDIT);
                let a = s.session.project.automation(ch).unwrap();
                let p = a.points[i];
                // A natural placement follows the last point. A cropped or resized instance keeps its window.
                if i > 0 && i + 1 == a.points.len()
                    && c.window.is_none()
                    && (c.length == source_len(&s.session, c.source) || c.length == endpoint_ticks(&s.session, p.beat))
                {
                    clip_ids(s);
                    let id = clips(&s.session)[ci].id.0;
                    if let Some(edit) = &mut s.playlist.auto_before {
                        edit.placement = Some((id, c.length));
                    }
                }
                app.drag = Some(Drag::Pl(PlDrag::Point { ch, clip: ci, i, x0: x, y0: y, beat0: p.beat, v0: p.value, lock: None }));
                app.hint = Cow::Owned(value_text(s, ch, p.value));
                return;
            }
            if (!right || !app.ctrl) && let Some(i) = handle_near(&s.session, &g, ci, x, y) {
                let tension = s.session.project.automation(ch).map_or(0.0, |a| a.points[i].tension);
                if right {
                    if tension != 0.0 {
                        auto_begin(s, ch, "Reset automation tension");
                        set_point_tension(&mut s.session, ch, i, 0.0);
                        auto_commit(s);
                    }
                } else {
                    auto_begin(s, ch, ARRANGER_EDIT);
                    app.drag = Some(Drag::Pl(PlDrag::Tension { ch, i, last_y: y, tension }));
                }
                return app.invalidate();
            }
            if !app.ctrl && edge(g.clip_rect(&c), x) == 0 && curve_dist(&s.session, &g, ci, x, y).is_some_and(|d| d <= 6.0) {
                // Left-click on the curve adds a point (owner); FL's right-click adds one too.
                auto_begin(s, ch, ARRANGER_EDIT);
                let beat = beat_at(&s.session, &g, &c, x);
                let v = value_at_y(g.body(&c), y);
                if let Some(i) = add_point(&mut s.session, ch, beat, v) {
                    app.drag = Some(Drag::Pl(PlDrag::Point { ch, clip: ci, i, x0: x, y0: y, beat0: beat, v0: v, lock: None }));
                    app.hint = Cow::Owned(value_text(s, ch, v));
                }
                app.invalidate();
                return;
            }
        }
    }

    // Ctrl+drag selects in any tool; Ctrl+click toggles a clip (§3).
    if app.ctrl && !right {
        match hit {
            Some(i) => {
                // A grouped clip toggles with its group.
                let group = with_groups(&s.session, vec![i]);
                if s.playlist.sel.contains(&i) {
                    s.playlist.sel.retain(|j| !group.contains(j));
                } else {
                    s.playlist.sel.extend(group.into_iter().filter(|j| !s.playlist.sel.contains(j)).collect::<Vec<_>>());
                }
            }
            None => {
                let base = s.playlist.sel.clone();
                app.drag = Some(Drag::Pl(PlDrag::Marquee { x0: x, y0: y, base, toggle: false }));
            }
        }
        app.invalidate();
        return;
    }

    // A right click on empty grid clears the selection, in any tool (as FL's).
    if right && hit.is_none() && !app.state.playlist.sel.is_empty() {
        app.state.playlist.sel.clear();
        app.invalidate();
    }
    let s = &mut app.state;
    if right {
        match tool {
            // Alt+right plays the clip as its menu's Preview does, in any tool that deletes with this button.
            _ if alt && hit.is_some() && !matches!(tool, PlTool::Select | PlTool::Zoom) => {
                if let Some(c) = hit.and_then(|ci| clips(&s.session).get(ci).copied()) {
                    app.preview_clip(&c);
                }
                return;
            }
            PlTool::Select => return,
            PlTool::Zoom => {
                zoom_toggle(app);
                return;
            }
            // The Slice tool's right button on empty grid still draws a slice line.
            PlTool::Slice if hit.is_none() => {
                app.drag = Some(Drag::Pl(PlDrag::RightPending { x0: x, y0: y }));
                return;
            }
            // Any other tool: the right button is the Delete tool while held (also starting on empty grid).
            _ => {
                arr_begin(s, "Arranger delete clip");
                app.drag = Some(Drag::Pl(PlDrag::Erase));
                erase_at(app, grid);
                return;
            }
        }
    }

    match tool {
        PlTool::Delete => {
            arr_begin(s, "Arranger delete clip");
            app.drag = Some(Drag::Pl(PlDrag::Erase));
            erase_at(app, grid);
        }
        PlTool::Mute => {
            let Some(i) = hit else { return };
            arr_begin(s, ARRANGER_EDIT);
            let on = !clips(&s.session)[i].muted;
            app.drag = Some(Drag::Pl(PlDrag::Mute { on }));
            mute_at(app, grid, on);
        }
        PlTool::Slip => {
            let Some(i) = hit else { return };
            arr_begin(s, ARRANGER_EDIT);
            let orig = clips(&s.session)[i];
            app.drag = Some(Drag::Pl(PlDrag::Slip { x0: x, i, orig }));
        }
        PlTool::Slice => {
            app.drag = Some(Drag::Pl(PlDrag::Slice { y0: y }));
            let t = snap_round(s, &g, tick, alt);
            s.playlist.overlay = Some(Overlay::Slice { tick: t, t0: track, t1: track });
        }
        PlTool::Zoom => app.drag = Some(Drag::Pl(PlDrag::ZoomBox { x0: x, y0: y })),
        PlTool::Playback => {
            let t = snap_down(s, &g, tick, true);
            s.session.song_pos = t;
            app.drag = Some(Drag::Pl(PlDrag::Playback));
            app.play_song_from(t);
        }
        // The Select tool's drag is a box wherever it starts, on a clip too (it moves nothing, as FL's): plain, the box
        // is the selection; with Shift, the clips it touches change from selected to not and back.
        PlTool::Select => {
            let toggle = app.shift;
            let base = if toggle { s.playlist.sel.clone() } else { Vec::new() };
            let under = hit.map(|i| with_groups(&s.session, vec![i])).unwrap_or_default();
            s.playlist.sel = base.clone();
            for i in under {
                match s.playlist.sel.iter().position(|&j| j == i) {
                    Some(k) if toggle => {
                        s.playlist.sel.remove(k);
                    }
                    Some(_) => {}
                    None => s.playlist.sel.push(i),
                }
            }
            app.drag = Some(Drag::Pl(PlDrag::Marquee { x0: x, y0: y, base, toggle }));
        }
        PlTool::Draw | PlTool::Paint => match hit {
            // Right-Shift+drag on empty grid with Draw / Paint: a quick slice line, as the Slice tool (§3).
            None if app.rshift => {
                app.drag = Some(Drag::Pl(PlDrag::Slice { y0: y }));
                let t = snap_round(s, &g, tick, alt);
                s.playlist.overlay = Some(Overlay::Slice { tick: t, t0: track, t1: track });
            }
            // An instrument track takes no audio clips (§6c).
            None if !crate::track_links::fits(&s.session, source_for(s, track), track) => {
                s.message = Some(crate::track_links::NOT_FOR_AUDIO.into());
            }
            None => {
                // FL's name for placing the current source's clip (spec: ui/settings-choices.md "Undo history").
                arr_begin(s, "Arranger fill paint clip");
                s.playlist.sel.clear();
                let start = snap_place(s, &g, tick, alt);
                let i = place(s, track, start);
                let c = clips(&s.session)[i];
                if tool == PlTool::Paint {
                    app.drag = Some(Drag::Pl(PlDrag::Paint { track, start, len: c.length.max(1) }));
                } else {
                    app.drag = Some(Drag::Pl(PlDrag::Move { x0: x, y0: y, orig: vec![(i, c)], fresh: true }));
                }
            }
            Some(i) => {
                // Stretch mode: a resize also changes the clip's channel (its stretch), which the whole playlist's
                // snapshot holds.
                if s.playlist.stretch {
                    snapshot(&mut s.session);
                } else {
                    arr_begin(s, ARRANGER_EDIT);
                }
                let c = clips(&s.session)[i];
                // Clicking a clip makes its source current (§3).
                s.playlist.source = Some(c.source);
                if let ClipSource::Pattern(n) = c.source {
                    s.set_pattern(n);
                }
                s.playlist.picker = source_kind(&s.session, c.source);
                // The clicked clip is the brush the next clips of its source copy (issue #381).
                set_brush(s, c);
                // Grouped clips go along (§3a); clicking one selects its whole group.
                let grouped = clips(&s.session)[i].group() != 0;
                let mut group = with_groups(&s.session, if s.playlist.sel.contains(&i) { s.playlist.sel.clone() } else { vec![i] });
                if !s.playlist.sel.contains(&i) {
                    s.playlist.sel = if grouped { group.clone() } else { Vec::new() };
                }
                // The clicked clip first.
                group.retain(|&j| j != i);
                group.insert(0, i);
                let r = g.clip_rect(&c);
                let e = edge(r, x);
                if app.shift && e == 0 {
                    // Shift+drag copies: the copies move, the originals stay.
                    let arr = arr_mut(&mut s.session);
                    let first = arr.clips.len();
                    let copies: Vec<Clip> = group.iter().filter_map(|&j| arr.clips.get(j).copied()).collect();
                    for mut cp in copies {
                        cp.set_id(0);
                        arr.clips.push(cp);
                    }
                    group = (first..arr.clips.len()).collect();
                    regroup_copies(&mut s.session, first);
                    s.session.dirty = true;
                }
                let orig: Vec<(usize, Clip)> = group.iter().filter_map(|&j| clips(&s.session).get(j).map(|c| (j, *c))).collect();
                s.playlist.stretch_base = if s.playlist.stretch && e != 0 {
                    orig.iter()
                        .filter_map(|(_, c)| match c.source {
                            ClipSource::Channel(ch) if source_kind(&s.session, c.source) == PickKind::Audio => {
                                // The whole sample's length in beats as the clip shows it (unknown until its waveform is
                                // in): its stretched length, and the channel's pitch where that applies (OS: the clip then
                                // stays under the mouse).
                                let x = channel_of(&s.session, ch)?;
                                let secs = sample_secs(&s.session, x);
                                let k = clip_to_src(&s.session, c, 1.0);
                                (secs > 0.0 && k > 0.0).then(|| (ch, secs * 1000.0 / k / f64::from(ppq(&s.session))))
                            }
                            _ => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                app.drag = Some(Drag::Pl(match e {
                    -1 => PlDrag::ResizeL { x0: x, orig },
                    1 => PlDrag::ResizeR { x0: x, orig },
                    _ => PlDrag::Move { x0: x, y0: y, orig, fresh: app.shift },
                }));
                // Held without a move, the clips are cloned (Click-and-hold & special gesture functions).
                if e == 0 && !app.shift {
                    app.hold_start(crate::hold::Kind::Clips);
                }
            }
        },
    }
    app.invalidate();
}

/// Round a tick to the nearest snap line (Slice tool).
fn snap_round(s: &State, g: &PGeom, tick: f32, alt: bool) -> u32 {
    if alt {
        return tick.max(0.0).round() as u32;
    }
    let u = snap_unit(s, g.bar_w) as f32;
    ((tick / u).round() * u).max(0.0) as u32
}

fn erase_at(app: &mut App, grid: Rect) {
    let (x, y) = app.mouse;
    let g = PGeom::new(&app.state, grid);
    if let Some(i) = clip_at(&app.state.session, &g, x, y) {
        delete(&mut app.state, vec![i]);
        app.invalidate();
    }
}

fn mute_at(app: &mut App, grid: Rect, on: bool) {
    let (x, y) = app.mouse;
    let g = PGeom::new(&app.state, grid);
    let Some(i) = clip_at(&app.state.session, &g, x, y) else { return };
    let s = &mut app.state;
    let clip = clips(&s.session)[i];
    if clip.muted == on {
        return;
    }
    if !on && clip.recording.is_some() {
        // Promote just the fragment under the pointer. The gesture's arrangement edit commits every crossed
        // fragment together when released.
        match crate::track_rec::comp_take(&s.session, i, (clip.position, clip.end())) {
            Ok(Some(comp)) => arr_mut(&mut s.session).clips = comp,
            Ok(None) => return,
            Err(message) => {
                s.message = Some(message.into());
                app.invalidate();
                return;
            }
        }
    } else {
        arr_mut(&mut s.session).clips[i].muted = on;
    }
    s.session.dirty = true;
    app.invalidate();
}

/// Mouse moved during a playlist drag.
pub fn drag_move(app: &mut App, d: PlDrag, grid: Rect) {
    // Drags that only move, resize or select things inside the playlist repaint just the playlist.
    let inside = matches!(
        d,
        PlDrag::Move { .. }
            | PlDrag::ResizeL { .. }
            | PlDrag::ResizeR { .. }
            | PlDrag::Slip { .. }
            | PlDrag::Marquee { .. }
            | PlDrag::ZoomBox { .. }
            | PlDrag::TimeSel { .. }
            | PlDrag::Marker { .. }
            | PlDrag::Point { .. }
            | PlDrag::Tension { .. }
    );
    // Moving, resizing or slipping clips changes only those clips and the overview's miniature; an audio clip's fade,
    // tension or gain handle only that clip (and the hint bar). A stretch-mode resize changes every clip of the
    // stretched channels: the whole window.
    let stretching = !app.state.playlist.stretch_base.is_empty() && matches!(d, PlDrag::ResizeL { .. } | PlDrag::ResizeR { .. });
    let handle = matches!(d, PlDrag::Fade { .. } | PlDrag::FadeTension { .. } | PlDrag::Gain { .. } | PlDrag::Crossfade { .. });
    let moved: Option<Vec<usize>> = match &d {
        _ if stretching => None,
        PlDrag::Move { orig, .. } | PlDrag::ResizeL { orig, .. } | PlDrag::ResizeR { orig, .. } => Some(orig.iter().map(|&(i, _)| i).collect()),
        PlDrag::Slip { i, .. } => Some(vec![*i]),
        PlDrag::Fade { clip, .. } | PlDrag::FadeTension { clip, .. } | PlDrag::Gain { clip, .. } => Some(vec![*clip]),
        PlDrag::Crossfade { a, b, .. } => Some(vec![*a, *b]),
        _ => None,
    };
    let rects = |s: &State, idx: &[usize]| -> Vec<Rect> {
        let g = PGeom::new(s, grid);
        idx.iter().filter_map(|&i| clips(&s.session).get(i)).map(|c| g.clip_rect(c).outset(6.0).intersect(&grid)).collect()
    };
    let before = moved.as_deref().map(|idx| rects(&app.state, idx));
    let (x, y) = app.mouse;
    let alt = app.alt;
    let shift = app.shift;
    let s = &mut app.state;
    let g = PGeom::new(s, grid);
    // Where what the magnet may move was: it is drawn on its way from there (spec: ui/animations.md §4.10).
    let glide_from: Vec<(usize, Rect)> = match &d {
        PlDrag::Move { .. } | PlDrag::ResizeL { .. } | PlDrag::ResizeR { .. } => {
            moved.iter().flatten().filter_map(|&i| clips(&s.session).get(i).map(|c| (i, g.clip_rect(c)))).collect()
        }
        _ => Vec::new(),
    };
    match d {
        PlDrag::Move { x0, y0, orig, .. } => {
            let skip: Vec<usize> = orig.iter().map(|&(i, _)| i).collect();
            let mut dt = orig.first().map_or(0, |(_, c)| snap_edge(s, &g, c.position, (x - x0) / g.ppt, alt, &skip));
            let min_pos = orig.iter().map(|(_, c)| i64::from(c.position)).min().unwrap_or(0);
            dt = dt.max(-min_pos);
            let dk = i32::from(g.track_at(y)) - i32::from(g.track_at(y0));
            let lo = orig.iter().map(|(_, c)| i32::from(c.track)).min().unwrap_or(0);
            let hi = orig.iter().map(|(_, c)| i32::from(c.track)).max().unwrap_or(0);
            let dk = dk.clamp(-lo, i32::from(TRACKS) - 1 - hi);
            // A clip an instrument track can't take (an audio clip) stays on its own track (§6c).
            let to: Vec<u16> = orig
                .iter()
                .map(|(_, o)| {
                    let t = (i32::from(o.track) + dk) as u16;
                    if crate::track_links::fits(&s.session, o.source, t) { t } else { o.track }
                })
                .collect();
            let arr = arr_mut(&mut s.session);
            for (&(i, o), t) in orig.iter().zip(to) {
                if let Some(c) = arr.clips.get_mut(i) {
                    c.position = (i64::from(o.position) + dt) as u32;
                    c.track = t;
                }
            }
            s.session.dirty = true;
        }
        PlDrag::ResizeR { x0, orig } => {
            let skip: Vec<usize> = orig.iter().map(|&(i, _)| i).collect();
            let dt = orig.first().map_or(0, |(_, c)| snap_edge(s, &g, c.end(), (x - x0) / g.ppt, alt, &skip));
            let min = if alt || grid_snap(s) == Snap::Bar { 1 } else { snap_unit(s, g.bar_w) } as i64;
            for &(i, o) in &orig {
                let len = (i64::from(o.length) + dt).max(min) as u32;
                if !stretch_clip(s, i, &o, o.position, len) {
                    resize_right(&mut s.session, i, &o, len);
                }
            }
        }
        PlDrag::ResizeL { x0, orig } => {
            let skip: Vec<usize> = orig.iter().map(|&(i, _)| i).collect();
            let dt = orig.first().map_or(0, |(_, c)| snap_edge(s, &g, c.position, (x - x0) / g.ppt, alt, &skip));
            for &(i, o) in &orig {
                let dt = dt.clamp(-i64::from(o.position), i64::from(o.length) - 1);
                let (pos, len) = ((i64::from(o.position) + dt) as u32, (i64::from(o.length) - dt) as u32);
                if !stretch_clip(s, i, &o, pos, len) {
                    resize_left(&mut s.session, i, &o, dt);
                }
            }
        }
        PlDrag::Slip { x0, i, orig } => {
            let dt = snap_delta(s, &g, (x - x0) / g.ppt, alt);
            slip(&mut s.session, i, &orig, dt);
        }
        PlDrag::Erase => return erase_at(app, grid),
        PlDrag::Mute { on } => return mute_at(app, grid, on),
        PlDrag::Paint { track, start, len } => {
            // Clips back to back along the track from the first, up to the mouse (either direction).
            let t = g.tick_at(x).max(0.0) as i64;
            let k = (t - i64::from(start)).div_euclid(i64::from(len));
            let src = source_for(s, track);
            for j in k.min(0)..=k.max(0) {
                let pos = i64::from(start) + j * i64::from(len);
                if pos < 0 {
                    continue;
                }
                let pos = pos as u32;
                let taken = clips(&s.session).iter().any(|c| c.track == track && c.position < pos + len && c.end() > pos);
                if !taken {
                    arr_mut(&mut s.session).clips.push(Clip::new(pos, len, track, src));
                    s.session.dirty = true;
                }
            }
        }
        PlDrag::Marquee { x0, y0, base, toggle } => {
            let r = Rect::span(x0.min(x), x0.max(x), y0.min(y), y0.max(y));
            s.playlist.overlay = Some(Overlay::Marquee(r));
            let mut sel = base.clone();
            for (i, c) in clips(&s.session).iter().enumerate() {
                let cr = g.clip_rect(c).intersect(&r);
                if cr.w <= 0.0 || cr.h <= 0.0 {
                    continue;
                }
                match sel.iter().position(|&j| j == i) {
                    Some(k) if toggle && base.contains(&i) => {
                        sel.remove(k);
                    }
                    Some(_) => {}
                    None => sel.push(i),
                }
            }
            s.playlist.sel = sel;
        }
        PlDrag::Slice { y0 } => {
            let t = snap_round(s, &g, g.tick_at(x), alt);
            let (a, b) = (g.track_at(y0.min(y)), g.track_at(y0.max(y)));
            s.playlist.overlay = Some(Overlay::Slice { tick: t, t0: a, t1: b });
        }
        PlDrag::RightPending { x0, y0 } => {
            if (x - x0).abs() > 4.0 || (y - y0).abs() > 4.0 {
                // From now on it is a slice line that follows the mouse.
                let t = snap_round(s, &g, g.tick_at(x), alt);
                let (a, b) = (g.track_at(y0.min(y)), g.track_at(y0.max(y)));
                s.playlist.overlay = Some(Overlay::Slice { tick: t, t0: a, t1: b });
                app.drag = Some(Drag::Pl(PlDrag::Slice { y0 }));
            }
        }
        PlDrag::ZoomBox { x0, y0 } => {
            s.playlist.overlay = Some(Overlay::ZoomBox(Rect::span(x0.min(x), x0.max(x), y0.min(y), y0.max(y))));
        }
        PlDrag::Playback | PlDrag::Perform => {}
        PlDrag::SongPos => {
            s.session.song_pos = snap_down(s, &g, g.tick_at(x), alt);
            crate::init::apply(&mut s.session);
        }
        PlDrag::TimeSel { t0 } => {
            let t = snap_round(s, &g, g.tick_at(x), alt);
            s.playlist.range = (t != t0).then(|| (t0.min(t), t0.max(t)));
        }
        PlDrag::Marker { i, t0, .. } => {
            let t = snap_round(s, &g, g.tick_at(x), alt);
            let _ = t0;
            if let Some(m) = arr_mut(&mut s.session).markers.get_mut(i) {
                m.position = t;
            }
        }
        PlDrag::Point { ch, clip, i, x0, y0, beat0, v0, lock } => {
            let Some(c) = clips(&s.session).get(clip).copied() else { return };
            let body = g.body(&c);
            // Shift locks the axis that moved most first (owner, §8).
            let lock = if shift { lock.or_else(|| ((x - x0).abs() > 3.0 || (y - y0).abs() > 3.0).then(|| (x - x0).abs() >= (y - y0).abs())) } else { None };
            app.drag = Some(Drag::Pl(PlDrag::Point { ch, clip, i, x0, y0, beat0, v0, lock }));
            let s = &mut app.state;
            let mut beat = beat0 + f64::from((x - x0) / g.ppt) / f64::from(g.ppq);
            // Value-only edits keep the source time, including points off the current grid.
            if !alt && x != x0 {
                let u = f64::from(snap_unit(s, g.bar_w)) / f64::from(g.ppq);
                let (w0, _) = window(&s.session, &c);
                beat = w0 + ((beat - w0) / u).round() * u;
            }
            let mut v = v0 + f64::from((y0 - y) / (body.h - 4.0).max(1.0));
            match lock {
                Some(true) => v = v0,
                Some(false) => beat = beat0,
                None => {}
            }
            move_point(&mut s.session, ch, i, beat, v);
            if let Some((point_beat, point_value)) = s.session.project.automation(ch)
                .and_then(|a| a.points.get(i)).map(|point| (point.beat, point.value))
            {
                let length = if point_beat == beat0 { c.length } else { endpoint_ticks(&s.session, point_beat) };
                if let Some((id, proposed)) = s.playlist.auto_before.as_mut().and_then(|edit| edit.placement.as_mut())
                    && *id == c.id.0
                {
                    *proposed = length;
                }
                v = point_value;
            }
            app.hint = Cow::Owned(value_text(&app.state, ch, v));
        }
        PlDrag::Tension { ch, i, last_y, tension } => {
            // Apply the modifier to this motion only, so pressing it mid-drag does not jump.
            let scale = if app.ctrl { 800.0 } else { 80.0 };
            let next = (tension + (last_y - y) / scale).clamp(-1.0, 1.0);
            if next != tension {
                set_point_tension(&mut s.session, ch, i, next);
            }
            app.drag = Some(Drag::Pl(PlDrag::Tension { ch, i, last_y: y, tension: next }));
            app.hint = Cow::Owned(format!("Curve tension {next:+.2}"));
        }
        PlDrag::Fade { clip, out } => {
            let Some(c) = clips(&s.session).get(clip).copied() else { return };
            let body = g.body(&c);
            let (fx_in, fx_out) = fade_xs(&s.session, &g, &c);
            // A fade reaches at most to where the other one starts.
            let px = if out { (body.right() - x).clamp(0.0, body.right() - fx_in) } else { (x - body.x).clamp(0.0, fx_out - body.x) };
            let ms = (f64::from(px / g.ppt) * fade_ms_per_tick(&s.session)) as f32;
            let c = &mut arr_mut(&mut s.session).clips[clip];
            let on = (px >= 2.0).then_some(ms);
            // A fade set with its handle gets its bit (and leaves the automatic crossfades); dragged to nothing, the
            // edge is theirs again (spec: audio/audio-clips.md "Automatic crossfades").
            if out {
                let t = c.fade_out_tension();
                c.set_fade_out(on.map(|ms| (ms, t)));
            } else {
                let t = c.fade_in_tension();
                c.set_fade_in(on.map(|ms| (ms, t)));
            }
            let c = *c;
            app.hint = Cow::Owned(handle_hint(&c, if out { Handle::FadeOut } else { Handle::FadeIn }));
            app.state.session.dirty = true;
        }
        PlDrag::FadeTension { clip, out, y0, t0 } => {
            let t = (t0 + (y0 - y) * TENSION_PER_PX).clamp(-40.0, 40.0);
            let c = &mut arr_mut(&mut s.session).clips[clip];
            // The tension alone: the length and the bit stay (a stored fade without its bit plays with the switch off).
            if out {
                if c.stored_fade_out().is_some() {
                    c.set_fade_out_tension(t);
                }
            } else if c.stored_fade_in().is_some() {
                c.set_fade_in_tension(t);
            }
            let c = *c;
            app.hint = Cow::Owned(handle_hint(&c, if out { Handle::TensionOut } else { Handle::TensionIn }));
            app.state.session.dirty = true;
        }
        PlDrag::Gain { clip, y0, db0 } => {
            let db = (db0 + (y0 - y) * DB_PER_PX).clamp(-60.0, 24.0);
            let c = &mut arr_mut(&mut s.session).clips[clip];
            c.set_gain(10f32.powf(db / 20.0));
            let c = *c;
            app.hint = Cow::Owned(handle_hint(&c, Handle::Gain));
            app.state.session.dirty = true;
        }
        PlDrag::Crossfade { a, b, y0, m0 } => {
            // The later clip's gain at the middle moves 1/120 per logical pixel; its fade-in takes the tension that
            // gives it, the earlier clip's fade-out the negative (§9a).
            let t = os_model::crossfade::tension_for_mid(m0 + f64::from(y0 - y) / XFADE_PX) as f32;
            let arr = arr_mut(&mut s.session);
            if a < arr.clips.len() && b < arr.clips.len() {
                arr.clips[b].set_fade_in_tension(t);
                arr.clips[a].set_fade_out_tension(os_model::crossfade::opposite(t));
                let c = arr.clips[b];
                app.hint = Cow::Owned(handle_hint(&c, Handle::Crossfade));
                app.state.session.dirty = true;
            }
        }
    }
    let glided = clips_jumped(&app.state, &g, grid, alt, glide_from);
    match (moved, before) {
        (Some(idx), Some(mut dirty)) => {
            dirty.extend(rects(&app.state, &idx));
            dirty.extend(glided);
            if !handle {
                dirty.push(crate::views::playlist::overview_rect(&app.state, grid).outset(1.0));
            }
            for r in dirty {
                app.damage_rect(r);
            }
            if handle {
                app.damage_band(crate::app::HINT_RECT);
            }
        }
        _ if inside || stretching => app.damage_win(crate::app::Win::Playlist),
        _ => app.invalidate(),
    }
}

/// A drag moved the clips of `from` (each with where it was): those the magnet moved are drawn on their way. With no
/// magnet (Alt, or a step too small to see) a clip stays with the mouse sideways; a track is always a step. Returns
/// what to paint for their drawings.
fn clips_jumped(s: &State, g: &PGeom, grid: Rect, alt: bool, from: Vec<(usize, Rect)>) -> Vec<Rect> {
    /// A magnet's step this small (px) is no step.
    const NO_STEP: f32 = 3.0;
    let stepped = !alt && snap_unit(s, g.bar_w) as f32 * g.ppt >= NO_STEP;
    let count = clips(&s.session).len();
    let mut dirty = Vec::new();
    for (i, r0) in from {
        let Some(c) = clips(&s.session).get(i) else { continue };
        let r1 = g.clip_rect(c);
        let (left, right, down) = (r0.x - r1.x, r0.right() - r1.right(), r0.y - r1.y);
        let (left, right) = if stepped { (left, right) } else { (0.0, 0.0) };
        if left == 0.0 && right == 0.0 && down == 0.0 {
            continue;
        }
        let far = s.motion.borrow_mut().clip_jumped(glide_key(i, count), left, right, down);
        if let Some((l, r, d)) = far {
            let drawn = Rect::span(r1.x + l, r1.right() + r, r1.y + d, r1.bottom() + d);
            dirty.push(drawn.union(&r1).outset(6.0).intersect(&grid));
        }
    }
    dirty
}

/// Button released.
pub fn drag_end(app: &mut App, d: PlDrag, grid: Rect) {
    let s = &mut app.state;
    let g = PGeom::new(s, grid);
    let overlay = s.playlist.overlay.take();
    // A resized clip, as it is now, is the brush the next clips of its source copy.
    if let PlDrag::ResizeL { orig, .. } | PlDrag::ResizeR { orig, .. } = &d
        && let Some(&c) = orig.first().and_then(|&(i, _)| clips(&s.session).get(i))
    {
        set_brush(s, c);
    }
    // Audio clips that land on an audio track play through its mixer track (§6c), in the drag's step.
    let mut extra = Vec::new();
    if let PlDrag::Move { orig, .. } = &d {
        let idx: Vec<usize> = orig.iter().map(|&(i, _)| i).collect();
        crate::mixer::track_ids(s);
        for (ch, m) in crate::track_links::route_moves(&s.session, &idx) {
            let id = s.session.project.channels.iter().find(|c| c.index == ch).map(|c| c.id.0);
            let track = s.session.project.mixer.iter().find(|x| x.index == m).map(|x| x.id.0);
            if let (Some(id), Some(track)) = (id, track) {
                let mut c = Command::set_channel(id);
                if let Command::SetChannel { track: t, .. } = &mut c {
                    *t = Some(track);
                }
                extra.push(c);
            }
        }
    }
    // A drag of automation points (`auto_begin` at the press) as one step.
    auto_commit(s);
    // The drag's edit of the clips (`arr_begin` at the press) as one step; a click that changed nothing makes none.
    let begun = s.playlist.arr_before.is_some();
    if !begun {
        if let PlDrag::Move { orig, .. } = &d {
            let idx: Vec<usize> = orig.iter().map(|&(i, _)| i).collect();
            crate::track_links::route_clips(&mut s.session, &idx);
        }
    }
    arr_commit(s, extra);
    match d {
        PlDrag::Perform => {
            let now = app.state.session.transport.playing().then(|| app.state.session.transport.tick().max(0.0) as u32);
            crate::perform_ui::release(&mut app.state, now);
        }
        PlDrag::Slice { .. } => {
            // Nothing sliced: no step.
            if let Some(Overlay::Slice { tick, t0, t1 }) = overlay {
                if arr_edit(s, ARRANGER_EDIT, |s| slice(&mut s.session, tick, t0, t1)) == 0 {
                    crate::history::unrecord(&mut s.session);
                }
            }
        }
        PlDrag::ZoomBox { x0, y0 } => zoom_to(app, grid, x0, y0),
        PlDrag::Playback => app.state.session.transport.stop(),
        PlDrag::SongPos => app.song_pos_release(),
        PlDrag::ResizeL { .. } | PlDrag::ResizeR { .. } if !s.playlist.stretch_base.is_empty() => {
            // Stretched channels: their Lemon Sampler takes the new stretch settings (§9b).
            for (ch, _) in std::mem::take(&mut s.playlist.stretch_base) {
                let Some(row) = s.session.project.channels.iter().position(|c| c.index == ch) else { continue };
                s.session.plugins.set_sampler_stretch(row, &s.session.project.channels[row].sound);
            }
        }
        // A drag on the snapshot (stretch mode): a click that changed nothing leaves no undo step.
        PlDrag::Move { orig, fresh: false, .. } | PlDrag::ResizeL { orig, .. } | PlDrag::ResizeR { orig, .. } if !begun => {
            let same = orig.iter().all(|(i, o)| clips(&s.session).get(*i) == Some(o));
            if same && !app.shift {
                crate::history::unrecord(&mut s.session);
            }
        }
        // A drag on the snapshot (stretch mode): a click that changed nothing leaves no undo step.
        PlDrag::Move { orig, fresh: false, .. } | PlDrag::ResizeL { orig, .. } | PlDrag::ResizeR { orig, .. } if !begun => {
            let same = orig.iter().all(|(i, o)| clips(&s.session).get(*i) == Some(o));
            if same && !app.shift {
                crate::history::unrecord(&mut s.session);
            }
        }
        // A moved marker went back in position order with its step (`set_markers`, above).
        PlDrag::Marker { .. } => {
            // The song position went to the marker: playback follows, as from the ruler (§7a).
            if app.state.session.transport.playing() && (app.state.session.transport.song() || !app.state.session.transport.paused()) {
                let p = app.state.session.song_pos;
                app.play_song_from(p);
            }
        }
        _ => {}
    }
    let _ = g;
    app.invalidate();
}

/// Zoom tool / Ctrl+right-drag: zoom the time axis to the dragged box (a click zooms in 2x).
fn zoom_to(app: &mut App, grid: Rect, x0: f32, y0: f32) {
    let (x1, y1) = app.mouse;
    let s = &mut app.state;
    let g = PGeom::new(s, grid);
    s.playlist.zoom_back = Some((s.playlist_bar_w, s.playlist_scroll.0, s.playlist_scroll.1));
    let bar = (g.ppq * 4) as f32;
    if (x1 - x0).abs() < 4.0 {
        let t = g.tick_at(x1);
        s.playlist_bar_w = (s.playlist_bar_w * 2.0).min(600.0);
        s.playlist_scroll.0 = (t / bar * s.playlist_bar_w - (x1 - grid.x)).max(0.0);
    } else {
        let (t0, t1) = (g.tick_at(x0.min(x1)).max(0.0), g.tick_at(x0.max(x1)).max(0.0));
        s.playlist_bar_w = (grid.w / ((t1 - t0).max(1.0) / bar)).clamp(4.0, 600.0);
        s.playlist_scroll.0 = t0 / bar * s.playlist_bar_w;
        s.playlist_scroll.1 = (s.playlist_scroll.1 + y0.min(y1) - grid.y).max(0.0);
    }
}

/// Zoom tool right-click: the default zoom <-> the last zoom.
fn zoom_toggle(app: &mut App) {
    let s = &mut app.state;
    let normal = crate::views::playlist::BAR_W;
    if (s.playlist_bar_w - normal).abs() > 0.01 {
        s.playlist.zoom_back = Some((s.playlist_bar_w, s.playlist_scroll.0, s.playlist_scroll.1));
        s.playlist_bar_w = normal;
        s.playlist_scroll.0 = 0.0;
    } else if let Some((z, sx, sy)) = s.playlist.zoom_back {
        s.playlist.zoom_back = Some((s.playlist_bar_w, s.playlist_scroll.0, s.playlist_scroll.1));
        s.playlist_bar_w = z;
        s.playlist_scroll = (sx, sy);
    }
    app.invalidate();
}

/// Zoom so the clips `idx` (or all) fill the view (Shift+Z, "Zoom on selection").
pub fn zoom_on(s: &mut State, grid: (f32, f32), idx: &[usize]) {
    let cs: Vec<Clip> = idx.iter().filter_map(|&i| clips(&s.session).get(i).copied()).collect();
    let (Some(a), Some(b)) = (cs.iter().map(|c| c.position).min(), cs.iter().map(|c| c.end()).max()) else { return };
    let bar = ref_bar(&s.session) as f32;
    let span = ((b - a) as f32 / bar).max(1.0);
    s.playlist_bar_w = (grid.0 / span).clamp(4.0, 600.0);
    s.playlist_scroll.0 = a as f32 / bar * s.playlist_bar_w;
    let top = cs.iter().map(|c| c.track).min().unwrap_or(0);
    // The selected tracks fill the view's height, on FL's 2 px height steps (§5; FL measured only at the maximum).
    let n = f32::from(cs.iter().map(|c| c.track).max().unwrap_or(0) - top + 1);
    let fit = ROW_MIN + ((grid.1 / n - ROW_MIN) / 2.0).floor() * 2.0;
    s.playlist.row_h = fit.clamp(ROW_MIN, ROW_MAX);
    s.playlist_scroll.1 = Rows::new(s).top(top);
}

fn cmd_is_clone(c: &Cmd) -> bool {
    matches!(c, Cmd::ArrClone)
}

/// Shows arrangement number `n` (event 100, spec: flp/events/playlist.md): selection and undo belong to the one
/// left; a playing song continues with the new one.
pub fn show_arrangement(s: &mut State, n: u16) {
    crate::edit::playlist::show_arrangement_in(&mut s.session, n);
    s.playlist.sel.clear();
    s.playlist.hover_clip = None;
    s.playlist.hover_handle = None;
    crate::history::forget_playlist(&mut s.session);
    s.session.dirty = true;
}

/// The arrangement menu of the playlist title (§12, as FL 26 shows it): the arrangements (the current one ticked),
/// then Clone, Rename, Delete, Merge with, Add one.
pub fn arrangement_menu(s: &State, x: f32, y: f32) -> Popup {
    let cur = s.session.project.arrangement().map(|a| a.number);
    let mut items = vec![PItem::head("Arrangements")];
    for a in &s.session.project.arrangements {
        let name = a.name.clone().unwrap_or_else(|| "Arrangement".into());
        items.push(PItem::new(name, Cmd::ArrSelect(a.number)).mark(Mark::Radio(Some(a.number) == cur)));
    }
    let others: Vec<PItem> = s
        .session.project
        .arrangements
        .iter()
        .filter(|a| Some(a.number) != cur)
        .map(|a| PItem::new(a.name.clone().unwrap_or_else(|| "Arrangement".into()), Cmd::ArrMerge(a.number)))
        .collect();
    items.push(PItem::head("Current Arrangement"));
    items.push(PItem::new("Clone...", Cmd::ArrClone));
    items.push(PItem::new("Rename...", Cmd::ArrRename));
    let delete = PItem::new("Delete", Cmd::ArrDelete);
    items.push(if s.session.project.arrangements.len() > 1 { delete } else { delete.off() });
    items.push(if others.is_empty() { PItem::new("Merge with...", Cmd::Nothing).off() } else { PItem::sub("Merge with...", others) });
    items.push(PItem::sep());
    items.push(PItem::new("Add one...", Cmd::ArrAdd));
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// Ruler press: left moves the song position (playback follows), right starts a time selection (§7).
pub fn press_ruler(app: &mut App, grid: Rect, right: bool) {
    let x = app.mouse.0;
    let alt = app.alt;
    let s = &mut app.state;
    s.playlist.popup = None;
    let g = PGeom::new(s, grid);
    let t = snap_round(s, &g, g.tick_at(x), alt);
    if right {
        s.playlist.range = None;
        s.playlist.last_ruler = None;
        app.drag = Some(Drag::Pl(PlDrag::TimeSel { t0: t }));
    } else {
        // A double click clears the time selection (a Lemon Studio choice, besides FL's right click).
        let now = crate::anim::now();
        let double = s.playlist.last_ruler.is_some_and(|t| now.duration_since(t).as_millis() < 450);
        s.playlist.last_ruler = (!double).then_some(now);
        if double {
            s.playlist.range = None;
        }
        s.session.song_pos = snap_down(s, &g, g.tick_at(x), alt);
        // Moving the song position switches to SONG mode; a time selection does not (§7). The initial values follow
        // (spec: ui/settings-choices.md "Advanced: Initialize controls automatically").
        s.set_song_mode(true);
        crate::init::apply(&mut s.session);
        app.drag = Some(Drag::Pl(PlDrag::SongPos));
    }
    app.invalidate();
}

/// The marker under x in the marker lane.
pub fn marker_at(s: &State, g: &PGeom, x: f32) -> Option<usize> {
    markers(&s.session).iter().enumerate().rev().find(|(_, m)| {
        let mx = g.x_of(m.position as f32);
        x >= mx - marker_icon(m.kind).1.max(2.0) && x <= mx + marker_w(s, m)
    }).map(|(i, _)| i)
}

/// Width of a marker tab: its action's icon and its label.
pub fn marker_w(s: &State, m: &TimeMarker) -> f32 {
    let n = crate::perform_ui::pad_name(s, m).map_or_else(|| m.name.chars().count(), |p| p.chars().count());
    (n as f32 * 7.0 + 18.0 + marker_icon(m.kind).0).max(24.0)
}

/// How far a marker's name sits right of where it would without an action icon, and how far the icon reaches left of
/// the marker's tick, in pixels (§7a "Look"): the Start bracket moves the name 8 px; the Loop arrow's tip and the
/// Marker loop arrow stand on the tick, half of them left of it.
pub fn marker_icon(kind: u8) -> (f32, f32) {
    match kind {
        TimeMarker::START => (8.0, 0.0),
        TimeMarker::LOOP => (3.0, 5.0),
        TimeMarker::MARKER_LOOP => (4.0, 5.0),
        TimeMarker::SKIP => (9.0, 0.0),
        TimeMarker::PAUSE => (8.0, 0.0),
        TimeMarker::PUNCH_IN | TimeMarker::PUNCH_OUT => (14.0, 0.0),
        TimeMarker::SIGNATURE => (14.0, 0.0),
        TimeMarker::KEY => (10.0, 0.0),
        _ => (0.0, 0.0),
    }
}

/// Marker row press (§7a): left on a marker moves the song position to it and drags it; right opens its menu, or
/// away from the markers the row's menu, whose items act at the clicked tick (snapped).
pub fn press_markers(app: &mut App, grid: Rect, right: bool) {
    let (x, y) = app.mouse;
    let alt = app.alt;
    let s = &mut app.state;
    s.playlist.popup = None;
    let g = PGeom::new(s, grid);
    let hit = marker_at(s, &g, x);
    if right {
        let tick = snap_round(s, &g, g.tick_at(x), alt);
        s.playlist.popup = Some(match hit {
            Some(i) => marker_menu(&s.session, i, tick, x, y),
            None => lane_menu(tick, x, y),
        });
    } else if let Some(i) = hit {
        // The drag's step is made at the release (`drag_end`), none for a click.
        arr_begin(s, ARRANGER_EDIT);
        let t0 = markers(&s.session)[i].position;
        // As a click on the ruler: SONG mode, the initial values follow (§7).
        s.session.song_pos = t0;
        s.set_song_mode(true);
        crate::init::apply(&mut s.session);
        app.drag = Some(Drag::Pl(PlDrag::Marker { i, dt: 0, t0 }));
    }
    app.invalidate();
}

/// Track header press (§6): name area selects (double-click renames); right-click opens the track menu.
pub fn press_header(app: &mut App, t: u16, right: bool, at: (f32, f32)) {
    let s = &mut app.state;
    s.playlist.popup = None;
    if right {
        s.playlist.popup = Some(track_menu(s, t, app.mouse.0, app.mouse.1));
        return app.invalidate();
    }
    // Performance mode: a click on a playing track's header stops it at the next sync point, with Alt at once (spec:
    // ui/performance-mode.md §3).
    if crate::perform_ui::zone(s).is_some() && s.session.perform.live.contains_key(&t) {
        let playing = app.state.session.transport.playing().then(|| app.state.session.transport.tick().max(0.0) as u32);
        crate::perform_ui::stop(&mut app.state, t, playing, app.alt);
    }
    let s = &mut app.state;
    let now = crate::anim::now();
    let double = s.playlist.last_header.is_some_and(|(lt, when)| lt == t && now.duration_since(when).as_millis() < 450);
    s.playlist.track = t;
    s.playlist.last_header = Some((t, now));
    if double {
        start_edit(s, EditTarget::TrackName(t), at);
    }
    app.invalidate();
}

/// Track LED: click mutes, Ctrl+click or right-click solos (§6).
pub fn press_led(app: &mut App, t: u16, right: bool) {
    // Alt: the whole group the track is in (its group track and the tracks grouped under it).
    let group = if app.alt { group_span(&app.state, t) } else { None };
    match group {
        Some(g) if right || app.ctrl => toggle_group_solo(&mut app.state, g),
        Some(g) => {
            let on = !track_on(&app.state.session, t);
            set_tracks_on(&mut app.state, g, on);
        }
        None if right || app.ctrl => toggle_solo(&mut app.state, t),
        None => toggle_track(&mut app.state, t),
    }
    app.invalidate();
}

/// The tracks of the group track `t` is in or leads (§6a): its group track to its last grouped track.
pub fn group_span(s: &State, t: u16) -> Option<(u16, u16)> {
    let lead = group_track(&s.session, t).or_else(|| is_group_track(&s.session, t).then_some(t))?;
    let mut last = lead;
    while track_info(&s.session, last + 1).is_some_and(|x| x.grouped) {
        last += 1;
    }
    Some((lead, last))
}

/// Alt+click on a group's LED: every track of the group on or off.
fn set_tracks_on(s: &mut State, (a, b): (u16, u16), on: bool) {
    s.playlist.solo = None;
    let mut v = tracks_on(s);
    for x in v.iter_mut().take(usize::from(b) + 1).skip(usize::from(a)) {
        *x = on;
    }
    put_tracks_on(s, v);
}

/// Alt+right-click on a group's LED: solo the group (its tracks on, the others muted); again ends the solo, as
/// [`toggle_solo`] does for one track.
fn toggle_group_solo(s: &mut State, (a, b): (u16, u16)) {
    let mut states = tracks_on(s);
    if let Some((was, _)) = s.playlist.solo {
        states = end_solo(s);
        if was == a {
            return put_tracks_on(s, states);
        }
    }
    let on = (0..states.len()).map(|k| (usize::from(a)..=usize::from(b)).contains(&k)).collect();
    s.playlist.solo = Some((a, states));
    put_tracks_on(s, on);
}

pub fn start_edit(s: &mut State, target: EditTarget, at: (f32, f32)) {
    let text = match target {
        EditTarget::TrackName(t) => track_name(&s.session, t),
        EditTarget::TrackHeight(t) => track_info(&s.session, t).and_then(|track| track.height)
            .unwrap_or(s.playlist.row_h.round() as u16).to_string(),
        EditTarget::ArrangementName => arrangement_name(&s.session),
        EditTarget::MarkerName(i) => markers(&s.session).get(i).map(|m| m.name.clone()).unwrap_or_default(),
        EditTarget::NewMarker(_) | EditTarget::MarkerBase(_) | EditTarget::MarkerTwo(..) => String::new(),
        EditTarget::InternalMapping(target) => crate::automation_ui::mapping_text(s, target),
        EditTarget::AutomationTempoRange(owner) => crate::automation_ui::tempo_range_text(s, owner),
        EditTarget::PointValue(point) => point.text(),
        EditTarget::PatternName(n) => source_name(&s.session, ClipSource::Pattern(n)),
        EditTarget::MixerName(n) => crate::edit::mixer::name(&s.session, n),
        EditTarget::SlotName(t, k) => crate::edit::mixer::slot_name(&s.session, t, k).unwrap_or_default(),
        EditTarget::MemberName(t, k, id) => crate::edit::container::member(&s.session, t, k, id).map(|m| m.shown().to_string()).unwrap_or_default(),
        EditTarget::MacroName(owner, id) => crate::container_ui::macro_control(s, owner, id).map(|m| m.name).unwrap_or_default(),
        EditTarget::MacroRange(owner, id, member, item) => crate::container_ui::macro_control(s, owner, id)
            .and_then(|m| m.links.into_iter().find(|l| (l.member, l.item) == (member, item)))
            .map(|l| format!("{}..{}", l.low * 100.0, l.high * 100.0)).unwrap_or_default(),
        EditTarget::SurfaceControl(owner, output, field) => crate::control_surface_ui::edit_text(s, owner, output, field),
        EditTarget::MidiController(owner, field) => crate::midi_controller_ui::edit_text(s, owner, field),
        EditTarget::MixerInsert(_) => "2".into(),
        EditTarget::MixerGroup(_) => String::new(),
        EditTarget::Chords => crate::chord_tool::last(),
        EditTarget::ClipHandleValue(id, h) => clips(&s.session).iter().find(|c| c.id.0 == id)
            .map(|c| format!("{:.2}", handle_value(c, h))).unwrap_or_default(),
        EditTarget::TypeIn(t, norm) => crate::typein_ui::text(s, t, norm),
        EditTarget::NoteProperty(field) => crate::note_properties::field_text(s, field),
        EditTarget::ScriptNumber(field) => crate::piano_script::number(s, field),
        EditTarget::Suno(field) => crate::suno_mcp::edit_text(&s.suno, field),
    };
    s.playlist.edit = Some(TextEdit { target, text, at, sel: false });
}

fn set_track_height(s: &mut State, track: u16, pixels: u16) -> Option<String> {
    let mut command = Command::set_playlist_track(track + 1);
    if let Command::SetPlaylistTrack { height, .. } = &mut command {
        *height = Some(pixels);
    }
    arr_apply(s, "Playlist track height", vec![command])
}

/// Accept a text edit from the interface and capture a typed control move during recording.
pub fn commit_edit_app(app: &mut App) {
    let value = app.state.playlist.edit.as_ref().and_then(|edit| match edit.target {
        EditTarget::TypeIn(t, _) => Some((t, crate::typein_ui::get(&app.state, t))),
        _ => None,
    });
    commit_edit(&mut app.state);
    if let Some((t, before)) = value {
        app.record_value_change(t, before);
    }
}

/// Enter in the text box.
pub fn commit_edit(s: &mut State) {
    let Some(e) = s.playlist.edit.take() else { return };
    if let EditTarget::Suno(field) = e.target {
        crate::suno_mcp::set_text(&mut s.suno, field, e.text.trim().to_string());
        return;
    }
    // The name of an arrangement just added or cloned joins that step (`PlaylistState::arr_added`).
    let added = s.playlist.arr_added.take();
    if e.target == EditTarget::ArrangementName {
        let h = &s.session.history;
        if added.is_some() && added == h.newest_id() && h.done() == h.steps.len() {
            // Inside the add's step: its undo takes the arrangement away whatever its name.
            let text = e.text.trim().to_string();
            if let (false, Some(arrangement)) = (text.is_empty(), s.session.project.arrangement().map(|a| a.id.0)) {
                if let Err(err) = crate::control_ui::run(s, vec![Command::SetArrangement { arrangement, name: text }]) {
                    s.message = Some(err);
                }
                s.session.dirty = true;
            }
            return;
        }
    }
    if !matches!(e.target, EditTarget::NoteProperty(_) | EditTarget::ScriptNumber(_) | EditTarget::InternalMapping(_) | EditTarget::PointValue(_) | EditTarget::AutomationTempoRange(_) | EditTarget::MidiController(..)) {
        snapshot(&mut s.session);
    }
    let text = e.text.trim().to_string();
    match e.target {
        // Names aren't in the playlist's step (`capture`): their own steps, which drop the empty one above.
        EditTarget::ArrangementName => {
            if let (false, Some(arrangement)) = (text.trim().is_empty(), s.session.project.arrangement().map(|a| a.id.0)) {
                if let Err(err) = crate::control_ui::command(s, "Arrangement name", None, vec![Command::SetArrangement { arrangement, name: text.trim().to_string() }]) {
                    s.message = Some(err);
                }
            }
        }
        EditTarget::TrackHeight(t) => {
            s.message = match text.parse() {
                Ok(pixels) => set_track_height(s, t, pixels),
                Err(_) => Some("Enter the row height in pixels".into()),
            };
        }
        EditTarget::TrackName(t) => {
            let def = format!("Track {}", t + 1);
            let mut c = track_cmd(t);
            if let Command::SetPlaylistTrack { name, .. } = &mut c {
                *name = Some(if text == def { String::new() } else { text });
            }
            if let Some(e) = arr_apply(s, ARRANGER_EDIT, vec![c]) {
                s.message = Some(e);
            }
        }
        EditTarget::MarkerName(i) => {
            if let Some(mut c) = marker_cmd(s, i) {
                if let Command::SetMarker { name, .. } = &mut c {
                    *name = Some(text);
                }
                if let Some(e) = arr_apply(s, ARRANGER_EDIT, vec![c]) {
                    s.message = Some(e);
                }
            }
        }
        EditTarget::NewMarker(pos) => {
            let name = if text.is_empty() { format!("Marker {}", markers(&s.session).len() + 1) } else { text };
            add_markers(s, vec![TimeMarker::new(pos, &name)]);
        }
        EditTarget::MarkerBase(n) => {
            let base = if text.is_empty() { "Marker".to_string() } else { text };
            add_every(s, n, &base);
        }
        EditTarget::MarkerTwo(a, b) => {
            // FL's names, two spaces included: "Sec -  start", "Sec -  end" (measured).
            let base = if text.is_empty() { "Marker".to_string() } else { text };
            add_markers(s, vec![TimeMarker::new(a, &format!("{base} -  start")), TimeMarker::new(b, &format!("{base} -  end"))]);
        }
        EditTarget::InternalMapping(target) => {
            s.message = crate::automation_ui::set_mapping(s, target, Some(e.text), None);
        }
        EditTarget::AutomationTempoRange(owner) => {
            s.message = crate::automation_ui::set_tempo_range(s, owner, &text).err();
        }
        EditTarget::PointValue(point) => {
            if let Err(error) = point.accept(s, &text) {
                s.message = Some(error.into());
            }
        }
        EditTarget::MixerName(n) => {
            let def = if n == 0 { "Master".to_string() } else { format!("Bus {n}") };
            crate::mixer::track_ids(s);
            if let Some(m) = s.session.project.mixer.iter().find(|m| m.index == n) {
                let mut c = crate::control::command::Command::set_track(m.id.0);
                if let crate::control::command::Command::SetTrack { name, .. } = &mut c {
                    *name = Some(if text == def { String::new() } else { text });
                }
                let _ = crate::control_ui::command(s, "Mixer track name", None, vec![c]);
            }
        }
        EditTarget::SlotName(t, k) => {
            crate::mixer::track_ids(s);
            if let Some(m) = s.session.project.mixer.iter().find(|m| m.index == t) {
                let c = crate::control::command::Command::SetSlot { track: m.id.0, slot: k, enabled: None, mix: None, name: Some(text), color: None, sidechain: None, auto_bypass: None, threaded: None };
                let _ = crate::control_ui::command(s, "Slot name", None, vec![c]);
            }
        }
        EditTarget::MemberName(t, k, id) => crate::container_ui::rename(s, t, k, id, &text),
        EditTarget::MacroName(owner, id) => {
            s.message = crate::container_ui::apply_macro(s, owner, crate::container::MacroEdit::Rename { id, name: text });
        }
        EditTarget::MacroRange(owner, id, member, item) => {
            s.message = crate::container_ui::set_macro_range(s, owner, id, member, item, &text);
        }
        EditTarget::SurfaceControl(owner, output, field) => {
            s.message = crate::control_surface_ui::accept(s, owner, output, field, &text).err();
        }
        EditTarget::MidiController(owner, field) => {
            s.message = crate::midi_controller_ui::accept(s, owner, field, &text).err();
        }
        EditTarget::ClipHandleValue(id, h) => {
            s.message = match text.trim_end_matches("ms").trim_end_matches("dB").trim().parse::<f32>() {
                Ok(value) => set_handle(s, id, h, value),
                Err(_) => Some("Enter a number".into()),
            };
        }
        EditTarget::TypeIn(t, norm) => crate::typein_ui::accept(s, t, norm, &text),
        EditTarget::NoteProperty(field) => return crate::note_properties::field_edit(s, field, &text),
        EditTarget::ScriptNumber(field) => {
            s.message = Some(crate::piano_script::edit_number(s, field, &text));
            return;
        }
        // Their own steps too. Settled first: they renumber mixer tracks, which moves channels' mixer tracks, part of
        // the playlist's step since audio tracks (`capture`), so the step above would no longer be empty.
        EditTarget::MixerInsert(n) => {
            crate::history::settle(&mut s.session);
            s.message = crate::mixer::insert_many(s, n, &text);
        }
        EditTarget::MixerGroup(n) => {
            crate::history::settle(&mut s.session);
            crate::mixer::create_group(s, n, &text);
        }
        EditTarget::Chords => s.message = Some(crate::chord_tool::write(s, &text)),
        EditTarget::Suno(_) => unreachable!("Suno fields are handled before project text fields"),
        // A pattern number the project holds no pattern for gets one, named.
        EditTarget::PatternName(n) => {
            if s.session.project.patterns.iter().any(|p| p.id.is_none()) {
                crate::control_ui::settle_ids(s);
            }
            let c = match s.session.project.pattern(n).map(|p| p.id.0) {
                Some(pattern) => Some(Command::SetPattern { pattern, name: Some(text), color: None, length: None }),
                None => (!text.is_empty()).then(|| Command::AddPattern { name: Some(text), color: None, number: Some(n) }),
            };
            if let Some(Err(e)) = c.map(|c| crate::control_ui::command(s, "Pattern name", None, vec![c])) {
                s.message = Some(e);
            }
        }
    }
    s.session.dirty = true;
}

// ---------------------------------------------------------------------------------------------------------
// Commands

/// Run a menu / shortcut command. Returns a status message, if any.
pub fn run(app: &mut App, cmd: Cmd) -> Option<String> {
    let grid = app.pl_grid();
    let was = app.state.playlist.popup.take();
    // Commands that need the whole app.
    match cmd {
        Cmd::RecoverSlicex(owner) => {
            crate::missing_ui::pick_slicex_loop(app, owner);
            return None;
        }
        Cmd::Browser(b) => return app.browser_cmd(b),
        Cmd::Plugin(c) => return crate::plugin_menu::run(app, c),
        Cmd::Project(c) => return crate::project_picker::run(app, c),
        Cmd::Rack(c) => return crate::rack::run(app, c),
        Cmd::Tempo(c) => return crate::tempo_menu::run(app, c),
        Cmd::Mixer(c) => return crate::mixer::run(app, c),
        Cmd::TrackMode(t, crate::track_links::Mode::NewInstrument(i)) => return crate::track_links_ui::new_instrument(app, t, i),
        Cmd::SlotWin(t, c) => {
            let was = std::mem::replace(&mut app.state.selected_mixer, t);
            let m = run(app, *c);
            app.state.selected_mixer = was;
            return m;
        }
        Cmd::Param(c) => return app.params_cmd(c),
        Cmd::MidiOutReset(owner, option) => return app.midi_out_reset(owner, option),
        Cmd::MidiOutSendNow(owner) => return app.midi_out_send_now(owner),
        Cmd::MidiController(pick) => return app.midi_controller_pick(pick),
        Cmd::OpenAutomationMenu(target, name, value) => {
            let (x, y) = app.mouse;
            app.state.playlist.popup = Some(knob_menu(&app.state, Some((target, name, value)), None, x, y));
            app.invalidate();
            return None;
        }
        Cmd::EditEvents(tgt, name, v, range) => return app.edit_events(tgt, &name, v, range),
        Cmd::EditEventsWindow(tgt, name, v, range) => return app.edit_events_window(tgt, &name, v, range),
        Cmd::Events(c) => return app.events_cmd(c),
        Cmd::PickerFilter(filter) => {
            app.state.pat_ui.group_filter = filter;
            app.state.playlist.pick_scroll = 0.0;
            app.invalidate();
            return None;
        }
        Cmd::RenamePickerGroup => {
            let at = crate::patterns::box_at_mouse(app.mouse);
            crate::patterns::open_name_box(&mut app.state, crate::patterns::BoxTarget::GroupName, at);
            app.invalidate();
            return None;
        }
        Cmd::RemovePickerGroup => {
            crate::patterns::edit_picker_group(&mut app.state, None);
            app.invalidate();
            return None;
        }
        Cmd::Pattern(c) => {
            let m = app.pattern_cmd(c);
            app.invalidate();
            return m;
        }
        Cmd::ClockMode(m) => {
            app.state.clock.mode = m;
            app.state.clock.save();
            app.invalidate();
            return None;
        }
        Cmd::Toolbar(sw) => {
            app.toolbar_switch(sw);
            return None;
        }
        Cmd::Arrange(l) => {
            app.arrange(l);
            return None;
        }
        Cmd::Wallpaper => {
            app.wallpaper_dialog();
            return None;
        }
        Cmd::ToolbarPreset(id) => {
            app.toolbar_preset(id);
            return None;
        }
        Cmd::ToolbarSave => {
            app.toolbar_save_as();
            return None;
        }
        Cmd::ToolbarDelete => {
            app.toolbar_delete();
            return None;
        }
        Cmd::ClockBeat(on) => {
            app.state.clock.beat = on;
            app.state.clock.save();
            app.invalidate();
            return None;
        }
        Cmd::TimeSig(den, v) => {
            app.sig_pick(den, v);
            return None;
        }
        // Prepare for performance mode asks first (spec: ui/performance-mode.md §1).
        Cmd::PerfPrepare => {
            app.ask_prepare();
            return None;
        }
        Cmd::PerfMarkerPick(spacing, v) => {
            app.marker_pick(spacing, v);
            return None;
        }
        // Time signature markers ask for their signature (§7a).
        Cmd::AddSignature | Cmd::MarkerSigAt(_) => {
            let pos = if let Cmd::MarkerSigAt(t) = cmd { t } else { app.state.session.song_pos };
            app.open_song_signature(crate::timesig::SongSig::At(pos));
            return None;
        }
        Cmd::MarkerAction(i, TimeMarker::SIGNATURE) => {
            app.open_song_signature(crate::timesig::SongSig::Marker(i));
            return None;
        }
        Cmd::MarkerEveryMenu => {
            let (x, y) = app.mouse;
            app.state.playlist.popup = Some(Popup { x, y, items: every_items(), sub: None, scroll: [0; 2] });
            app.invalidate();
            return None;
        }
        // The key marker list opens as a menu of its own; a root note keeps it open where it was, as in FL.
        Cmd::KeyMarkerMenu | Cmd::KeyRoot(_) => {
            if let Cmd::KeyRoot(r) = cmd {
                app.state.playlist.key_root = r % 12;
            }
            let (x, y) = match (&was, cmd) {
                (Some(p), Cmd::KeyRoot(_)) if p.sub.is_none() => (p.x, p.y),
                _ => app.mouse,
            };
            app.state.playlist.popup = Some(Popup { x, y, items: key_items(&app.state), sub: None, scroll: [0; 2] });
            app.invalidate();
            return None;
        }
        Cmd::Remote(c) => {
            app.remote_cmd(c);
            return None;
        }
        Cmd::MidiExt(d) => return app.set_ext_sync(d),
        Cmd::Reset(c) => {
            app.reset_control(c);
            return None;
        }
        Cmd::TypeIn(t) => {
            let at = app.mouse;
            crate::typein_ui::open(&mut app.state, t, at);
            app.invalidate();
            return None;
        }
        Cmd::Preset(c) => return crate::presets_ui::run(app, c),
        Cmd::Piano(c) => {
            let m = crate::piano_tools::run(app, c);
            app.invalidate();
            return m;
        }
        Cmd::Arp(c) => {
            app.arp_command(c);
            return None;
        }
        Cmd::OpenRecent(n) => {
            app.open_recent(n);
            return None;
        }
        Cmd::Web(url) => {
            app.open_web(url);
            return None;
        }
        Cmd::MidiImport(piano) => {
            app.import_midi_dialog(piano);
            return None;
        }
        Cmd::MidiExport(piano) => {
            app.export_midi_dialog(piano);
            return None;
        }
        Cmd::FlamPreset(p) => {
            app.flam_preset(p);
            return None;
        }
        Cmd::Limit(c) => {
            crate::piano_dlg::limit_cmd(&mut app.state, c);
            app.invalidate();
            return None;
        }
        Cmd::Claw(c) => {
            crate::piano_dlg::claw_cmd(&mut app.state, c);
            app.invalidate();
            return None;
        }
        Cmd::LfoShape(w) => {
            crate::piano_dlg::lfo_shape(&mut app.state, w);
            app.invalidate();
            return None;
        }
        Cmd::Quant(c) => {
            app.quant_command(c);
            return None;
        }
        Cmd::ChopPattern(p) => {
            app.chop_command(p);
            return None;
        }
        Cmd::Misc(row, m, v) => {
            crate::misc_ui::set(app, row, m, v);
            return None;
        }
        Cmd::PluginMenu(key, id, pick) => {
            app.plugin_menu_pick(key, id, pick);
            return None;
        }
        Cmd::Audio(a) => {
            app.set_audio(a);
            return None;
        }
        Cmd::Cpu(c) => return app.cpu_cmd(c),
        Cmd::Pref(c, i) => return app.pref_choose(c, i),
        Cmd::Genre(g) => return app.set_genre(g),
        Cmd::Theme(c) => return app.theme_cmd(c),
        Cmd::Template(t) => return app.set_template(&t),
        Cmd::NewTemplate(t) => {
            app.pick_new_template(&t);
            return None;
        }
        Cmd::Messages(p) => {
            app.invalidate();
            return Some(crate::messages::pick(p));
        }
        Cmd::DataFolder(c) => return app.data_folder_cmd(c),
        Cmd::Record(o) => {
            o.toggle(&app.state.session.settings);
            app.invalidate();
            return None;
        }
        Cmd::OneClick(input, editor) => {
            app.one_click_start(input, editor);
            return None;
        }
        Cmd::OneClickEditor => {
            app.one_click_editor_prompt();
            return None;
        }
        Cmd::Rec(c) => return app.rec_cmd(c),
        Cmd::RecPrecountBars(bars) => {
            crate::record::set_precount_bars(&app.state.session.settings, bars);
            app.invalidate();
            return None;
        }
        Cmd::MetronomeSound(sound) => {
            crate::metronome::set_sound(sound);
            app.invalidate();
            return Some(format!("Metronome sound: {}", sound.label()));
        }
        Cmd::MetronomeVolume(db) => {
            crate::metronome::set_volume(db);
            app.invalidate();
            return Some(format!("Metronome volume: {}", os_engine::metronome::volume_label(db)));
        }
        Cmd::Bar(beats, steps) => return app.set_bar(beats, steps),
        Cmd::TimeMode(signature) => return app.set_time_mode(signature),
        Cmd::Timebase(ppq) => return app.set_timebase(ppq),
        Cmd::PanningLaw(law) => return app.set_panning_law(law),
        Cmd::ContinuousScrolling => {
            let on = crate::autoscroll::toggle_continuous();
            app.invalidate();
            return Some(if on { "Continuous scrolling on" } else { "Continuous scrolling off" }.into());
        }
        Cmd::Detach(w, on) => {
            app.set_detached(w, on);
            return None;
        }
        #[cfg(plugin_windows)]
        Cmd::PluginDetach(row, on) => {
            app.state.editor_host.set_detached(&mut app.state.session.plugins, row, on);
            app.state.raise(crate::app::Win::Hosted(row));
            app.invalidate();
            return None;
        }
        Cmd::SetIcon(key, icon) => {
            set_icon(&mut app.state, key, icon);
            app.invalidate();
            return None;
        }
        Cmd::ChannelState(c) => {
            let m = crate::channel_states::run(app, c);
            app.invalidate();
            return m;
        }
        Cmd::PluginCpu(key, smart) => {
            flip_plugin_cpu(&mut app.state, key, smart);
            app.invalidate();
            return None;
        }
        Cmd::ChopClips(clip) => {
            let message = chop_clips(&mut app.state, clip);
            app.invalidate();
            return Some(message);
        }
        Cmd::MergeClips => {
            let message = merge_clips(app);
            app.invalidate();
            return Some(message);
        }
        Cmd::ClipProperties(i) => {
            clip_ids(&mut app.state);
            if let Some((id, playback)) = clip_playback(&app.state, i) {
                app.show_form(crate::dialog::Body::Project(crate::project_forms::Form::Clip(crate::project_forms::ClipProperties::new(id, playback))));
            }
            return None;
        }
        Cmd::Consolidate => {
            let m = consolidate(app);
            app.invalidate();
            return Some(m);
        }
        Cmd::ExportTracks => {
            let m = export_tracks(app);
            app.invalidate();
            return Some(m);
        }
        Cmd::QuantizeStarts => {
            let m = quantize_starts(&mut app.state);
            app.invalidate();
            return Some(m);
        }
        Cmd::PointValue(ch, i) => {
            if let Some(point) = PointValueEdit::open(&mut app.state, ch, i) {
                start_edit(&mut app.state, EditTarget::PointValue(point), app.mouse);
                if let Some(edit) = &mut app.state.playlist.edit {
                    edit.sel = true;
                }
                app.invalidate();
            }
            return None;
        }
        Cmd::ClipPreview(i) => {
            if let Some(c) = clips(&app.state.session).get(i).copied() {
                app.preview_clip(&c);
            }
            return None;
        }
        Cmd::Pick(c, ch) => {
            let m = pick(app, c, ch);
            app.invalidate();
            return m;
        }
        _ => {}
    }
    let s = &mut app.state;
    let grid_w = grid.map_or(1400.0, |g| g.w);
    let grid_wh = grid.map_or((1400.0, 800.0), |g| (g.w, g.h));
    let msg = match cmd {
        Cmd::Nothing | Cmd::Pick(..) | Cmd::Browser(_) | Cmd::Plugin(_) | Cmd::Project(_) | Cmd::Rack(_) | Cmd::Tempo(_) | Cmd::Mixer(_) | Cmd::SlotWin(..) | Cmd::Param(_) | Cmd::EditEvents(..) | Cmd::EditEventsWindow(..) | Cmd::Events(_) | Cmd::Preset(_) | Cmd::Misc(..) | Cmd::PluginMenu(..) | Cmd::PluginDetach(..) | Cmd::Detach(..) | Cmd::PluginCpu(..) | Cmd::ChannelState(_) | Cmd::SetIcon(..) | Cmd::Piano(_) | Cmd::Audio(_) | Cmd::Cpu(_) | Cmd::MetronomeSound(_) | Cmd::MetronomeVolume(_) | Cmd::Record(_) | Cmd::RecPrecountBars(_) | Cmd::OneClick(..) | Cmd::OneClickEditor | Cmd::Rec(_) | Cmd::ContinuousScrolling | Cmd::Pattern(_) | Cmd::PickerFilter(_) | Cmd::RenamePickerGroup | Cmd::RemovePickerGroup | Cmd::ClockMode(_) | Cmd::ClockBeat(_) | Cmd::Toolbar(_) | Cmd::ToolbarPreset(_) | Cmd::ToolbarSave | Cmd::ToolbarDelete | Cmd::Arrange(_) | Cmd::Wallpaper | Cmd::TimeSig(..) | Cmd::AddSignature | Cmd::MarkerSigAt(_) | Cmd::MarkerEveryMenu | Cmd::Bar(..) | Cmd::PanningLaw(_) | Cmd::TimeMode(_) | Cmd::Timebase(_) | Cmd::KeyMarkerMenu | Cmd::KeyRoot(_) | Cmd::PerfPrepare | Cmd::PerfMarkerPick(..) => None,
        Cmd::NotYet(name) => Some(format!("{name}: not available yet")),
        Cmd::Tool(t) => {
            s.playlist.tool = t;
            None
        }
        Cmd::Snap(p) => {
            s.playlist.snap = p;
            crate::snap::save(s);
            Some(format!("Snap: {}", p.label()))
        }
        Cmd::GlobalSnap(sn) => Some(crate::snap::set(s, sn)),
        Cmd::Undo => crate::history_ui::ctrl_z(s),
        Cmd::Copy => {
            copy(s);
            None
        }
        Cmd::Cut => {
            copy(s);
            let sel = s.playlist.sel.clone();
            arr_edit(s, ARRANGER_EDIT, |s| delete(s, sel));
            None
        }
        Cmd::Paste => {
            arr_edit(s, ARRANGER_EDIT, paste);
            None
        }
        Cmd::Duplicate => {
            arr_edit(s, ARRANGER_EDIT, duplicate);
            None
        }
        Cmd::Delete => {
            let sel = s.playlist.sel.clone();
            arr_edit(s, ARRANGER_EDIT, |s| delete(s, sel));
            None
        }
        Cmd::ShiftTime(d) => {
            let u = grid.map_or(ppq(&s.session), |g| snap_unit(s, PGeom::new(s, g).bar_w)) as i64;
            arr_edit(s, ARRANGER_EDIT, |s| {
                let idx = targets(s);
                let arr = arr_mut(&mut s.session);
                let min = idx.iter().filter_map(|&i| arr.clips.get(i)).map(|c| i64::from(c.position)).min().unwrap_or(0);
                let dt = (i64::from(d) * u).max(-min);
                for &i in &idx {
                    if let Some(c) = arr.clips.get_mut(i) {
                        c.position = (i64::from(c.position) + dt) as u32;
                    }
                }
            });
            None
        }
        Cmd::ShiftTracks(d) => {
            shift_tracks(s, d);
            None
        }
        Cmd::Mute(on) => {
            arr_edit(s, ARRANGER_EDIT, |s| {
                let idx = targets(s);
                let arr = arr_mut(&mut s.session);
                for i in idx {
                    if let Some(c) = arr.clips.get_mut(i) {
                        c.muted = on;
                    }
                }
            });
            None
        }
        Cmd::MakeUnique => {
            let sel = s.playlist.sel.clone();
            match make_unique(s, &sel) {
                Ok(Some(_)) => None,
                Ok(None) => Some("Make unique: select a pattern or automation clip".into()),
                Err(error) => Some(error),
            }
        }
        Cmd::InsertSpace => {
            arr_edit(s, ARRANGER_EDIT, |s| insert_space(s, false));
            None
        }
        Cmd::SliceInsertSpace => {
            if s.playlist.range.is_none_or(|(a, b)| a >= b) {
                Some("Slice and insert space needs a time selection in the Playlist ruler".into())
            } else {
                arr_edit(s, ARRANGER_EDIT, |s| insert_space(s, true));
                None
            }
        }
        // Nothing to group: no step.
        Cmd::GroupClips => match arr_edit(s, ARRANGER_EDIT, group_clips) {
            0 => {
                crate::history::unrecord(&mut s.session);
                Some("Group: select two or more clips first".into())
            }
            n => Some(format!("Grouped {n} clips")),
        },
        Cmd::UngroupClips => match arr_edit(s, ARRANGER_EDIT, ungroup_clips) {
            0 => {
                crate::history::unrecord(&mut s.session);
                Some("Ungroup: no grouped clip is selected".into())
            }
            n => Some(format!("Ungrouped {n} clips")),
        },
        Cmd::CycleSnap => {
            s.playlist.snap = next_snap(s.playlist.snap);
            crate::snap::save(s);
            Some(format!("Snap: {}", s.playlist.snap.label()))
        }
        Cmd::DeleteSpace => (!arr_edit(s, ARRANGER_EDIT, delete_space)).then(|| "Delete space: make a time selection first (right-drag the ruler)".into()),
        Cmd::ChopClips(_) | Cmd::MergeClips | Cmd::ClipProperties(_) | Cmd::Consolidate | Cmd::ExportTracks | Cmd::QuantizeStarts | Cmd::PointValue(..) | Cmd::ClipPreview(_) | Cmd::TypeIn(_) | Cmd::Reset(_) | Cmd::Remote(_) | Cmd::MidiExt(_) => None,
        Cmd::StretchMode => {
            s.playlist.stretch = !s.playlist.stretch;
            Some(if s.playlist.stretch { "Stretch mode on: resizing an audio clip stretches it".into() } else { "Stretch mode off".into() })
        }
        Cmd::SelectAll => {
            s.playlist.sel = (0..clips(&s.session).len()).collect();
            None
        }
        Cmd::Deselect => {
            s.playlist.sel.clear();
            s.playlist.range = None;
            None
        }
        Cmd::InvertSelection => {
            let sel = s.playlist.sel.clone();
            s.playlist.sel = (0..clips(&s.session).len()).filter(|i| !sel.contains(i)).collect();
            None
        }
        Cmd::SelectMuted => {
            s.playlist.sel = clips(&s.session).iter().enumerate().filter(|(_, c)| c.muted).map(|(i, _)| i).collect();
            None
        }
        Cmd::SelectSource => {
            let src = source(s);
            s.playlist.sel = clips(&s.session).iter().enumerate().filter(|(_, c)| c.source == src).map(|(i, _)| i).collect();
            None
        }
        Cmd::SelectTime => {
            let idx = targets(s);
            let a = idx.iter().filter_map(|&i| clips(&s.session).get(i)).map(|c| c.position).min();
            let b = idx.iter().filter_map(|&i| clips(&s.session).get(i)).map(Clip::end).max();
            s.playlist.range = a.zip(b);
            None
        }
        Cmd::ZoomIn | Cmd::ZoomOut => {
            let k = if cmd == Cmd::ZoomIn { 1.25 } else { 0.8 };
            let center = (s.playlist_scroll.0 + grid_w / 2.0) / s.playlist_bar_w;
            s.playlist_bar_w = (s.playlist_bar_w * k).clamp(4.0, 600.0);
            s.playlist_scroll.0 = (center * s.playlist_bar_w - grid_w / 2.0).max(0.0);
            None
        }
        Cmd::ZoomAll => {
            let idx: Vec<usize> = (0..clips(&s.session).len()).collect();
            zoom_on(s, grid_wh, &idx);
            None
        }
        Cmd::ZoomSelection => {
            let idx = targets(s);
            zoom_on(s, grid_wh, &idx);
            None
        }
        Cmd::AddMarker | Cmd::MarkerAddAt(_) => {
            let pos = if let Cmd::MarkerAddAt(t) = cmd { t } else { s.session.song_pos };
            let at = grid.map_or((600.0, 200.0), |g| (PGeom::new(s, g).x_of(pos as f32), g.y));
            start_edit(s, EditTarget::NewMarker(pos), at);
            None
        }
        Cmd::AddAutoMarker => {
            let pos = s.session.song_pos;
            add_markers(s, vec![TimeMarker::new(pos, "Auto")]);
            None
        }
        Cmd::AddJumpMarker => {
            // A Marker skip at the song position and its goal one bar later, both named with one space (§7a).
            let (pos, bar) = (s.session.song_pos, bar(&s.session));
            add_markers(s, vec![TimeMarker { kind: TimeMarker::SKIP, ..TimeMarker::new(pos, " ") }, TimeMarker::new(pos + bar, " ")]);
            None
        }
        Cmd::MarkerEvery(n) => {
            let at = grid.map_or((600.0, 200.0), |g| (g.x + 40.0, g.y));
            start_edit(s, EditTarget::MarkerBase(n), at);
            None
        }
        Cmd::AddTwoMarkers => {
            let (a, b) = s.playlist.range?;
            let at = grid.map_or((600.0, 200.0), |g| (PGeom::new(s, g).x_of(a as f32), g.y));
            start_edit(s, EditTarget::MarkerTwo(a, b), at);
            None
        }
        Cmd::AddKeyMarker(k) => {
            // At the song position (measured: with it at bar 5, and at a time selection's start, which the song
            // position follows), named after the root and scale; one undo step.
            s.playlist.key_scale = k;
            let pos = s.session.song_pos;
            add_markers(s, vec![TimeMarker::key(pos, s.playlist.key_root, k)]);
            None
        }
        Cmd::PlaceLoop | Cmd::PlaceLoopAt(_) => {
            let pos = if let Cmd::PlaceLoopAt(t) = cmd { t } else { s.playlist.range.map_or(0, |(a, _)| a) };
            // A loop marker there goes; else one comes (`place_loop`).
            match markers(&s.session).iter().position(|m| m.kind == TimeMarker::LOOP && m.position == pos) {
                Some(i) => {
                    let c = marker_id(s, i).map(|marker| Command::DeleteMarker { marker });
                    arr_apply(s, ARRANGER_EDIT, c.into_iter().collect())
                }
                None => {
                    add_markers(s, vec![TimeMarker { kind: TimeMarker::LOOP, ..TimeMarker::new(pos, " ") }]);
                    None
                }
            }
        }
        Cmd::DeleteMarkers | Cmd::ToMarkerLoop => {
            // The markers in the time selection (its start included, its end not); all of them without one.
            let range = s.playlist.range;
            let inside = |m: &TimeMarker| range.is_none_or(|(a, b)| m.position >= a && m.position < b);
            if !markers(&s.session).iter().any(inside) {
                return None;
            }
            let rows: Vec<usize> = markers(&s.session).iter().enumerate().filter(|(_, m)| inside(m)).map(|(i, _)| i).collect();
            let commands = rows
                .into_iter()
                .filter_map(|i| {
                    let marker = marker_id(s, i)?;
                    Some(if cmd == Cmd::DeleteMarkers {
                        Command::DeleteMarker { marker }
                    } else {
                        Command::SetMarker { marker, position: None, name: None, kind: Some(TimeMarker::MARKER_LOOP), numerator: None, denominator: None }
                    })
                })
                .collect();
            arr_apply(s, ARRANGER_EDIT, commands)
        }
        // Nothing to trade places with: no step.
        Cmd::MoveContent(i, right) => {
            let c = marker_id(s, i).map(|marker| Command::MoveContent { marker, right });
            let _ = arr_apply(s, ARRANGER_EDIT, c.into_iter().collect());
            None
        }
        Cmd::MarkerAction(i, kind) if markers(&s.session).get(i).is_some_and(|m| m.kind != kind) => {
            let c = marker_cmd(s, i).map(|mut c| {
                if let Command::SetMarker { kind: k, .. } = &mut c {
                    *k = Some(kind);
                }
                c
            });
            arr_apply(s, ARRANGER_EDIT, c.into_iter().collect())
        }
        Cmd::MarkerAction(..) => None,
        Cmd::DeleteMarker(i) => {
            let c = marker_id(s, i).map(|marker| Command::DeleteMarker { marker });
            arr_apply(s, ARRANGER_EDIT, c.into_iter().collect())
        }
        Cmd::RenameMarker(i) => {
            let at = grid.zip(markers(&s.session).get(i)).map_or((600.0, 200.0), |(g, m)| (PGeom::new(s, g).x_of(m.position as f32), g.y - MARKER_H));
            start_edit(s, EditTarget::MarkerName(i), at);
            None
        }
        Cmd::ClipHandleValue(i, h) => {
            clip_ids(s);
            if let Some(id) = clips(&s.session).get(i).map(|c| c.id.0) {
                start_edit(s, EditTarget::ClipHandleValue(id, h), app.mouse);
                if let Some(edit) = &mut s.playlist.edit {
                    edit.sel = true;
                }
            }
            None
        }
        Cmd::SetClipHandle(i, h, value) => {
            clip_ids(s);
            clips(&s.session).get(i).map(|c| c.id.0).and_then(|id| set_handle(s, id, h, value))
        }
        Cmd::ClipMute(i) => {
            if let Some(clip) = clips(&s.session).get(i).filter(|c| c.muted && c.recording.is_some()) {
                let span = (clip.position, clip.end());
                return comp_recording_take(s, i, span);
            }
            arr_edit(s, ARRANGER_EDIT, |s| {
                if let Some(c) = arr_mut(&mut s.session).clips.get_mut(i) {
                    c.muted = !c.muted;
                }
            });
            None
        }
        Cmd::ClipRecordingTake(take) => match crate::follow::around(s, |s| crate::track_rec::activate_take(&mut s.session, take)) {
            Ok(true) => Some(format!("Active recording take {}", take.lane)),
            Ok(false) => None,
            Err(message) => Some(message.into()),
        },
        Cmd::ClipCompTake(i) => {
            let Some(range) = s.playlist.range else { return Some("Select a time range on the Playlist ruler first".into()) };
            comp_recording_take(s, i, range)
        }
        Cmd::ClipDelete(i) => {
            arr_edit(s, ARRANGER_EDIT, |s| delete(s, vec![i]));
            None
        }
        Cmd::ClipUnique(i) if clips(&s.session).get(i).is_some_and(|c| source_kind(&s.session, c.source) == PickKind::Audio) => make_unique_audio(s, i),
        Cmd::ClipUnique(i) => {
            match make_unique(s, &[i]) {
                Ok(Some(ClipSource::Pattern(n))) => Some(format!("Made unique: pattern {n}")),
                Ok(Some(ClipSource::Channel(ch))) => s.session.project.channel(ch).map(|c| format!("Made unique: {}", c.name.as_deref().unwrap_or_default())),
                Ok(None) => None,
                Err(error) => Some(error),
            }
        }
        Cmd::ClipUniqueSample(i) => Some(make_unique_sample(s, i)),
        Cmd::OpenExternalAudioEditor(channel) => {
            let path = channel_sample(&s.session, channel)?;
            let file = crate::plugins::resolve_sample(&s.session.settings, path);
            Some(crate::external_editor::open(&s.session.settings, std::path::Path::new(&file)))
        }
        Cmd::ClipEditSource(i) => {
            if let Some(ClipSource::Pattern(n)) = clips(&s.session).get(i).map(|c| c.source) {
                s.set_pattern(n);
                // The piano roll shows the pattern's first channel with notes in it (in the rack's order), not the one
                // shown last.
                let notes = crate::piano::notes(&s.session);
                let first = s.session.project.channels.iter().position(|c| notes.iter().any(|nt| nt.channel == c.index));
                if let Some(row) = first {
                    crate::piano_tools::target(s, row);
                }
                s.raise(crate::app::Win::PianoRoll);
            }
            None
        }
        Cmd::ClipSelectSimilar(i) => {
            if let Some(src) = clips(&s.session).get(i).map(|c| c.source) {
                s.playlist.sel = clips(&s.session).iter().enumerate().filter(|(_, c)| c.source == src).map(|(i, _)| i).collect();
            }
            None
        }
        Cmd::ClipRename(i) => {
            let src = clips(&s.session).get(i).map(|c| c.source);
            let at = grid.zip(clips(&s.session).get(i)).map_or((600.0, 200.0), |(g, c)| {
                let r = PGeom::new(s, g).clip_rect(c);
                (r.x, r.y)
            });
            match src {
                Some(ClipSource::Pattern(n)) => start_edit(s, EditTarget::PatternName(n), at),
                // An audio or automation clip is named after its channel: the rack's Rename, color and icon... box
                // (spec: ui/playlist.md §10a, the picker's clip entries open their channel's menu).
                Some(ClipSource::Channel(ch)) => match s.session.project.channels.iter().position(|c| c.index == ch) {
                    Some(r) => crate::rack::open_box(s, crate::rack::RBox::Channel(r), at),
                    None => return Some("Rename: the clip's channel is not in the rack".into()),
                },
                None => {}
            }
            None
        }
        Cmd::ClipRandomColor(i) => {
            let Some(src) = clips(&s.session).get(i).map(|c| c.source) else { return None };
            let seed = (clips(&s.session).len() as u32).wrapping_mul(2654435761).wrapping_add(i as u32 * 40503);
            let rgb = hsl_rgb((seed % 360) as f32, 0.45, 0.45);
            let color = crate::control::command::color_text(Some(rgb));
            crate::mixer::track_ids(s);
            if s.session.project.patterns.iter().any(|p| p.id.is_none()) {
                crate::control_ui::settle_ids(s);
            }
            let r = match src {
                // A pattern number the project holds no pattern for gets one.
                ClipSource::Pattern(n) => match s.session.project.pattern(n).map(|p| p.id.0) {
                    Some(pattern) => crate::control_ui::command(s, "Clip color", None, vec![Command::SetPattern { pattern, name: None, color, length: None }]),
                    None => crate::control_ui::command(s, "Clip color", None, vec![Command::AddPattern { name: None, color, number: Some(n) }]),
                },
                ClipSource::Channel(ch) => match s.session.project.channels.iter().find(|c| c.index == ch).map(|c| c.id.0) {
                    Some(channel) => {
                        let mut c = Command::set_channel(channel);
                        if let Command::SetChannel { color: col, .. } = &mut c {
                            *col = color;
                        }
                        crate::control_ui::command(s, "Clip color", None, vec![c])
                    }
                    None => Ok(Vec::new()),
                },
            };
            r.err()
        }
        Cmd::PointDelete(ch, i) => {
            auto_edit(s, ch, |s| delete_point(&mut s.session, ch, i));
            None
        }
        Cmd::PointCopy(ch, i) => {
            s.value_clip = s.session.project.automation(ch).and_then(|a| a.points.get(i)).map(|p| p.value);
            None
        }
        Cmd::PointPaste(ch, i) => {
            let Some(v) = s.value_clip else { return None };
            auto_edit(s, ch, |s| set_point_value(&mut s.session, ch, i, v));
            None
        }
        Cmd::PointMode(ch, i, m) => {
            auto_edit(s, ch, |s| crate::edit::playlist::set_point_mode(&mut s.session, ch, i, m));
            None
        }
        Cmd::TrackHeight(t, pixels) => set_track_height(s, t, pixels),
        Cmd::TrackHeightValue(t) => {
            start_edit(s, EditTarget::TrackHeight(t), app.mouse);
            if let Some(edit) = &mut s.playlist.edit {
                edit.sel = true;
            }
            None
        }
        Cmd::TrackRename(t) => {
            let at = grid.map_or((380.0, 160.0), |g| (g.x - 108.0, PGeom::new(s, g).y_of(t)));
            start_edit(s, EditTarget::TrackName(t), at);
            None
        }
        Cmd::TrackMute(t) => {
            toggle_track(s, t);
            None
        }
        Cmd::TrackSolo(t) => {
            toggle_solo(s, t);
            None
        }
        Cmd::TrackGroup(t) if t > 0 => {
            let on = !track_info(&s.session, t).is_some_and(|x| x.grouped);
            let mut c = track_cmd(t);
            if let Command::SetPlaylistTrack { grouped, .. } = &mut c {
                *grouped = Some(on);
            }
            arr_apply(s, ARRANGER_EDIT, vec![c])
        }
        Cmd::TrackGroup(_) => None,
        Cmd::TrackMode(t, m) => crate::track_links_ui::set_mode(s, t, m),
        Cmd::GroupCollapse(t) => {
            toggle_collapse(&mut s.session, t);
            None
        }
        Cmd::ArrSelect(n) => {
            show_arrangement(s, n);
            None
        }
        Cmd::ArrAdd | Cmd::ArrClone => {
            let copy = if cmd_is_clone(&cmd) {
                if s.session.project.arrangement().is_some_and(|a| a.id.is_none()) {
                    crate::control_ui::settle_ids(s);
                }
                s.session.project.arrangement().map(|a| a.id.0)
            } else {
                None
            };
            let name = cmd_is_clone(&cmd).then(|| format!("{} #2", arrangement_name(&s.session)));
            match crate::control_ui::command(s, "Add arrangement", None, vec![Command::AddArrangement { name, copy }]) {
                Ok(_) => {
                    // Shown (no step of its own: an undo of the add shows the one before), then FL's "Add one..." /
                    // "Clone..." ask for the name.
                    if let Some(n) = s.session.project.arrangements.last().map(|a| a.number) {
                        show_arrangement(s, n);
                    }
                    start_edit(s, EditTarget::ArrangementName, s.playlist.arr_anchor);
                    s.playlist.arr_added = s.session.history.newest_id();
                    None
                }
                Err(e) => Some(e),
            }
        }
        Cmd::ArrRename => {
            s.playlist.arr_added = None;
            start_edit(s, EditTarget::ArrangementName, s.playlist.arr_anchor);
            None
        }
        Cmd::ArrDelete if s.session.project.arrangements.len() > 1 => {
            if s.session.project.arrangement().is_some_and(|a| a.id.is_none()) {
                crate::control_ui::settle_ids(s);
            }
            let arrangement = s.session.project.arrangement()?.id.0;
            let r = crate::control_ui::command(s, "Delete arrangement", None, vec![Command::DeleteArrangement { arrangement }]).err();
            if let Some(n) = s.session.project.arrangement().map(|a| a.number) {
                show_arrangement(s, n);
            }
            r
        }
        Cmd::ArrDelete => Some("The only arrangement cannot be deleted".into()),
        Cmd::ArrMerge(n) => {
            let Some(other) = s.session.project.arrangements.iter().find(|a| a.number == n).cloned() else { return None };
            arr_edit(s, ARRANGER_EDIT, |s| {
                let a = arr_mut(&mut s.session);
                let first = a.clips.len();
                a.clips.extend(other.clips.iter().map(|&clip| Clip { id: os_model::Id::NONE, ..clip }));
                regroup_take_copies(&mut s.session, first, true);
                arr_mut(&mut s.session).clips.sort_by_key(|clip| clip.position);
            });
            Some(format!("Merged the clips of {}", other.name.unwrap_or_else(|| "Arrangement".into())))
        }
        Cmd::TrackUp(t) if t > 0 => {
            s.playlist.track = t - 1;
            arr_apply(s, ARRANGER_EDIT, vec![Command::SwapPlaylistTracks { track: t + 1, with: t }])
        }
        Cmd::TrackDown(t) if t + 1 < TRACKS => {
            s.playlist.track = t + 1;
            arr_apply(s, ARRANGER_EDIT, vec![Command::SwapPlaylistTracks { track: t + 1, with: t + 2 }])
        }
        Cmd::TrackUp(_) | Cmd::TrackDown(_) => None,
        Cmd::TrackInsert(t) => arr_apply(s, ARRANGER_EDIT, vec![Command::InsertPlaylistTrack { at: t + 1 }]),
        Cmd::TrackDelete(t) => {
            s.playlist.hover_clip = None;
            arr_apply(s, ARRANGER_EDIT, vec![Command::DeletePlaylistTrack { track: t + 1 }])
        }
        Cmd::TrackColor(t, c) => {
            let mut cmd = track_cmd(t);
            if let Command::SetPlaylistTrack { color, name, .. } = &mut cmd {
                *color = Some(crate::control::command::color_text(c).unwrap_or_default());
                // FL writes the default name when a track is recoloured (flp playlist.md).
                if c.is_some() && track_info(&s.session, t).is_some_and(|x| x.name.is_none()) {
                    *name = Some(format!("Track {}", t + 1));
                }
            }
            arr_apply(s, ARRANGER_EDIT, vec![cmd])
        }
        Cmd::TrackMuteClips(t, on) => {
            clip_ids(s);
            let commands = clips(&s.session).iter().filter(|c| c.track == t && c.muted != on).map(|c| Command::SetClip { clip: c.id.0, position: None, track: None, length: None, muted: Some(on) }).collect();
            arr_apply(s, ARRANGER_EDIT, commands)
        }
        Cmd::CreateAutomation(tgt, name, v) => {
            create_automation(s, tgt, &name, v);
            s.raise(crate::app::Win::Playlist);
            Some(format!("Created automation clip \"{name}\""))
        }
        Cmd::Automation(c) => crate::automation_ui::run(s, c, app.mouse),
        Cmd::OpenAutomationMenu(..) => None,
        // "Set as song start value": one undo step; "Remove start value": none (FL makes none). Nothing for a control
        // whose stored units aren't known (a plugin parameter).
        Cmd::InitControl(tgt, v) if os_model::InitControl::from_unit(tgt, v).is_some() => {
            let c = Command::SetStartValue { target: tgt, value: Some(v.clamp(0.0, 1.0)) };
            crate::control_ui::command(s, crate::init::INITIALIZED, None, vec![c]).err()
        }
        Cmd::InitControl(..) => None,
        Cmd::DeleteInit(tgt) => crate::control_ui::run(s, vec![Command::SetStartValue { target: tgt, value: None }]).err(),
        Cmd::JumpQuantize(q) => {
            s.playlist.jump_quantize = q;
            None
        }
        Cmd::PerfClipProgress | Cmd::PerfTrackProgress | Cmd::PerfPlusScene | Cmd::PerfVelocitySubclips => {
            let (flag, name) = match cmd {
                Cmd::PerfClipProgress => (&mut s.playlist.perf_clip_progress, "Performance clip progress"),
                Cmd::PerfTrackProgress => (&mut s.playlist.perf_track_progress, "Performance track progress"),
                Cmd::PerfVelocitySubclips => (&mut s.playlist.perf_velocity_subclips, "Velocity picks sub-clips"),
                _ => (&mut s.playlist.perf_plus_scene, "Ctrl+click triggers +Scene"),
            };
            *flag = !*flag;
            Some(format!("{name}: {}", if *flag { "on" } else { "off" }))
        }
        // No undo step, as in FL (spec: ui/undo-steps.md).
        Cmd::PerfToggle => Some(crate::perform_ui::toggle(s)),
        Cmd::PerfSet(t, which, v) => {
            let mut c = track_cmd(t);
            if let Command::SetPlaylistTrack { press, motion, trigger_sync, position_sync, queue, tolerant, .. } = &mut c {
                match which {
                    0 => *press = Some(v),
                    1 => *motion = Some(v),
                    2 => *trigger_sync = Some(v),
                    3 => *position_sync = Some(v),
                    4 => *queue = Some(v != 0),
                    _ => *tolerant = Some(v != 0),
                }
            }
            arr_apply(s, "Performance settings", vec![c])
        }
        Cmd::ResetEmptyTracks => {
            let used: Vec<u16> = clips(&s.session).iter().map(|c| c.track).collect();
            let n = s.session.project.arrangement().map_or(0, |a| a.tracks.len()) as u16;
            let commands = (0..n).filter(|t| !used.contains(t)).filter(|&t| track_info(&s.session, t).is_some_and(|x| *x != PlaylistTrack::new(x.number))).map(|t| Command::ResetPlaylistTrack { track: t + 1 }).collect();
            arr_apply(s, ARRANGER_EDIT, commands)
        }
        Cmd::LockClips(on) => {
            // What the locks become, worked out on the tracks as they are, applied by `set_playlist_track`.
            let now: Vec<Option<ClipSource>> = s.session.project.arrangement().map(|a| a.tracks.iter().map(|t| t.clip_lock).collect()).unwrap_or_default();
            let (want, m) = if on {
                let mut one: std::collections::BTreeMap<u16, Option<ClipSource>> = std::collections::BTreeMap::new();
                for c in clips(&s.session) {
                    one.entry(c.track).and_modify(|e| if *e != Some(c.source) { *e = None }).or_insert(Some(c.source));
                }
                let mut want = now.clone();
                let (mut n, mut k) = (0, 0);
                for (t, src) in one {
                    match (src, want.get_mut(usize::from(t))) {
                        (Some(src), Some(w)) => {
                            *w = Some(src);
                            n += 1;
                        }
                        (None, Some(_)) => k += 1,
                        _ => {}
                    }
                }
                let m = match (n, k) {
                    (0, 0) => "No track has clips to lock to".to_string(),
                    (n, 0) => format!("Locked {n} track(s) to their clips"),
                    (n, k) => format!("Locked {n} track(s) to their clips; {k} with clips of several sources left unlocked"),
                };
                (want, m)
            } else {
                let n = now.iter().filter(|l| l.is_some()).count();
                (vec![None; now.len()], if n == 0 { "No track is locked to a clip".to_string() } else { format!("Unlocked {n} track(s)") })
            };
            let p = &s.session.project;
            let commands = want
                .iter()
                .enumerate()
                .filter(|&(t, w)| now.get(t) != Some(w))
                .map(|(t, w)| {
                    let mut c = track_cmd(t as u16);
                    if let Command::SetPlaylistTrack { clip_lock, .. } = &mut c {
                        *clip_lock = Some(match w {
                            Some(ClipSource::Pattern(n)) => crate::control::command::LockIn { pattern: Some(*n), channel: None },
                            Some(ClipSource::Channel(i)) => crate::control::command::LockIn { pattern: None, channel: p.channels.iter().find(|c| c.index == *i).map(|c| c.id.0) },
                            None => crate::control::command::LockIn { pattern: None, channel: None },
                        });
                    }
                    c
                })
                .collect();
            if let Some(e) = arr_apply(s, if on { "Lock tracks to clips" } else { "Unlock tracks from clips" }, commands) {
                return Some(e);
            }
            Some(m)
        }
        // Run above.
        Cmd::Pref(..) => None,
        Cmd::RecoverSlicex(_) => None,
        Cmd::Genre(_) => None,
        Cmd::Theme(_) => None,
        Cmd::Template(_) | Cmd::NewTemplate(_) => None,
        Cmd::Arp(_) | Cmd::MidiImport(_) | Cmd::MidiExport(_) | Cmd::OpenRecent(_) | Cmd::Web(_) => None,
        Cmd::FlamPreset(_) => None,
        Cmd::Limit(_) => None,
        Cmd::Claw(_) => None,
        Cmd::LfoShape(_) => None,
        Cmd::Quant(_) => None,
        Cmd::ChopPattern(_) => None,
        Cmd::Messages(_) => None,
        Cmd::DataFolder(_) => None,
        Cmd::MidiOutReset(..) | Cmd::MidiOutSendNow(_) | Cmd::MidiController(_) => None,
    };
    app.invalidate();
    msg
}

/// An RGB colour from hue (degrees), saturation and lightness (0..1).
pub fn hsl_rgb(h: f32, s: f32, l: f32) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let k = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgb::new(k(r), k(g), k(b))
}

/// Split a clip at the active grid, taking each piece's offsets from the original window.
fn chop_clips(s: &mut State, clicked: Option<usize>) -> String {
    use crate::control::command::ClipIn;
    clip_ids(s);
    let indices = clicked.filter(|i| !s.playlist.sel.contains(i)).map_or_else(|| s.playlist.sel.clone(), |i| vec![i]);
    if indices.is_empty() {
        return "Chop: select clips first".into();
    }
    let bars = Bars::new(&s.session);
    let snap = grid_snap(s);
    let unit = match snap_unit(s, s.playlist_bar_w) {
        0 | 1 => ppq(&s.session),
        step => step,
    };
    let mut total = 0;
    let mut selection = Vec::new();
    let mut result = Vec::new();
    for (i, clip) in clips(&s.session).iter().enumerate() {
        let end = clip.end();
        if !indices.contains(&i) || end <= clip.position + 1 {
            result.push(ClipIn::of(clip, &s.session.project));
            continue;
        }
        let mut at = clip.position;
        let mut points = vec![at];
        while let Some(tick) = bars.next_grid(at, (snap != Snap::Bar).then_some(unit)).filter(|&t| t < end) {
            if points.len() >= 10_000 {
                return "Chop: choose a coarser grid for this clip".into();
            }
            points.push(tick);
            at = tick;
        }
        if points.len() == 1 {
            selection.push(result.len());
            result.push(ClipIn::of(clip, &s.session.project));
            continue;
        }
        total += points.len() - 1;
        points.push(end);
        for part in slice_pieces(&s.session, *clip, &points) {
            selection.push(result.len());
            let mut input = ClipIn::of(&part, &s.session.project);
            input.copy_timeline_length(&part);
            result.push(input);
        }
    }
    if total == 0 {
        return "Chop: no grid lines cross the selected clips".into();
    }
    match crate::control_ui::command(s, "Chop clips", None, vec![Command::SetClips { clips: result }]) {
        Ok(_) => {
            s.playlist.sel = selection;
            format!("Chopped at {total} grid lines")
        }
        Err(e) => format!("Chop: {e}"),
    }
}

/// Join contiguous slices of one source, or flatten non-overlapping pattern clips into a new pattern. Audio clips
/// of different sources use the hosted render path, so different pitch, fades and routing are audible.
fn merge_clips(app: &mut App) -> String {
    use crate::control::command::ClipIn;
    let s = &mut app.state;
    clip_ids(s);
    let mut parts: Vec<Clip> = s.playlist.sel.iter().filter_map(|&i| clips(&s.session).get(i).copied()).collect();
    parts.sort_by_key(|c| (c.position, c.track));
    parts.dedup_by_key(|c| c.id.0);
    let Some(first) = parts.first().copied().filter(|_| parts.len() >= 2) else { return "Merge: select two or more clips".into() };
    let last = parts[parts.len() - 1];
    let uniform = parts.iter().all(|c| c.track == first.track && c.muted == first.muted);
    let contiguous = uniform && parts.windows(2).all(|p| {
        p[0].source == p[1].source && p[0].end() == p[1].position && p[0].group() == p[1].group()
            && p[0].gain() == p[1].gain() && p[0].stored_fade_out().is_none() && p[1].stored_fade_in().is_none()
            && (window(&s.session, &p[0]).1 - window(&s.session, &p[1]).0).abs() < 0.001
    });
    // A merged clip can follow only one take choice. Otherwise a later lane switch could mute
    // an independent slice or bring the wrong recording back into the mix.
    if contiguous && parts.iter().any(|clip| clip.recording != first.recording) {
        return "Merge: keep different recording takes and independent clips separate".into();
    }
    let kind = source_kind(&s.session, first.source);
    if !contiguous && kind == PickKind::Audio && parts.iter().all(|c| source_kind(&s.session, c.source) == kind) {
        let range = app.state.playlist.range.take();
        let message = consolidate(app);
        app.state.playlist.range = range;
        return message;
    }
    let pattern_merge = !contiguous && uniform && kind == PickKind::Pattern
        && parts.iter().all(|c| matches!(c.source, ClipSource::Pattern(_)))
        && parts.windows(2).all(|p| p[0].end() <= p[1].position);
    if !contiguous && !pattern_merge {
        return "Merge: select contiguous slices or non-overlapping pattern clips on one track".into();
    }

    let mut merged = first;
    merged.length = last.end() - first.position;
    merged.timeline_length = (kind == PickKind::Audio
        && parts.iter().all(|clip| clip.timeline_length == Some(clip.length))).then_some(merged.length);
    merged.window = Some((window(&s.session, &first).0, window(&s.session, &last).1));
    if kind == PickKind::Audio {
        merged.set_fade_out(last.fade_out());
        if let Some((length, tension)) = last.stored_fade_out() {
            merged.set_fade_out_length(length);
            merged.set_fade_out_tension(tension);
        }
    }
    let list = clips(&s.session).iter().filter_map(|c| {
        if c.id.0 == first.id.0 {
            let mut input = ClipIn::of(&merged, &s.session.project);
            input.copy_timeline_length(&merged);
            Some(input)
        } else if parts.iter().any(|p| p.id.0 == c.id.0) {
            None
        } else {
            Some(ClipIn::of(c, &s.session.project))
        }
    }).collect::<Vec<_>>();
    let result = if pattern_merge {
        merge_pattern_clips(s, &parts, &merged, list)
    } else {
        crate::control_ui::command(s, "Merge clips", None, vec![Command::SetClips { clips: list }]).map(|_| ())
    };
    match result {
        Ok(()) => {
            s.playlist.sel = clips(&s.session).iter().position(|c| c.id.0 == first.id.0).into_iter().collect();
            format!("Merged {} clips", parts.len())
        }
        Err(e) => format!("Merge: {e}"),
    }
}

fn merge_pattern_clips(s: &mut State, parts: &[Clip], merged: &Clip, mut list: Vec<crate::control::command::ClipIn>) -> Result<(), String> {
    use crate::control::command::{ControlIn, NoteIn};
    let p = crate::rack::play_project(s);
    let number = (1..=crate::edit::patterns::MAX).find(|&n| p.pattern(n).is_none()
        && !p.arrangements.iter().any(|a| a.clips.iter().any(|c| c.source == ClipSource::Pattern(n))))
        .ok_or("no available pattern number")?;
    let mut notes = Vec::new();
    let mut controls = Vec::new();
    for c in parts {
        let ClipSource::Pattern(source) = c.source else { continue };
        let Some(pattern) = p.pattern(source) else { continue };
        let (a, b) = c.window.filter(|&(a, b)| a >= 0.0 && b > a)
            .map_or((0, p.pattern_length(source)), |(a, b)| (a as u32, b as u32));
        let place = c.position - merged.position;
        for note in &pattern.notes {
            let start = note.position.max(a);
            let end = note.position.saturating_add(note.length);
            if start >= b || (note.position < a && (!p.play_truncated || end <= a)) {
                continue;
            }
            let Some(channel) = p.channel(note.channel) else { continue };
            let mut n = NoteIn::of(note, channel.id.0);
            n.id = None;
            n.position = place + start - a;
            n.length = if p.play_truncated { end.min(b).saturating_sub(start) } else { note.length };
            notes.push(n);
        }
        controls.extend(pattern.controls.iter().filter(|pt| (a..b).contains(&pt.position)).map(|pt| ControlIn {
            position: place + pt.position - a,
            value: pt.value,
            channel: None,
            param: None,
            kind: Some(pt.kind),
            id: None,
        }));
    }
    notes.sort_by_key(|n| n.position);
    controls.sort_by_key(|c| c.position);
    let item = list.iter_mut().find(|c| c.id == Some(merged.id.0)).ok_or("the merged clip disappeared")?;
    item.pattern = Some(number);
    item.window = Some(vec![0.0, f64::from(merged.length)]);
    let first = Command::AddPattern { name: Some("Merged pattern".into()), color: None, number: Some(number) };
    crate::control_ui::command_then(s, "Merge clips", vec![first], |_, results| {
        let pattern = results[0]["pattern"].as_u64().unwrap_or_default() as u32;
        vec![
            Command::SetPattern { pattern, name: None, color: None, length: Some(merged.length) },
            Command::SetNotes { pattern, channel: None, notes },
            Command::SetControls { pattern, controls },
            Command::SetClips { clips: list },
        ]
    })?;
    Ok(())
}

/// Tools > Quick quantize start times (§10, OS): every selected clip (every clip when none is selected) starts on the
/// nearest snap step (on the nearest beat when snapping is off); lengths stay. One undo step.
pub fn quantize_starts(s: &mut State) -> String {
    let bars = Bars::new(&s.session);
    let snap = grid_snap(s);
    let unit = match snap_unit(s, s.playlist_bar_w) {
        0 | 1 => ppq(&s.session),
        unit => unit,
    };
    let indices: Vec<usize> = if s.playlist.sel.is_empty() { (0..clips(&s.session).len()).collect() } else { s.playlist.sel.clone() };
    let changes: Vec<(usize, u32)> = indices.into_iter().filter_map(|i| {
        let c = clips(&s.session).get(i)?;
        let position = if snap == Snap::Bar {
            bars.nearest(c.position as f32)
        } else {
            let origin = bars.floor(c.position);
            origin + (c.position - origin + unit / 2) / unit * unit
        };
        (c.position != position).then_some((i, position))
    }).collect();
    let moved = changes.len();
    if moved == 0 {
        return "Quick quantize: every clip already starts on the grid".into();
    }
    arr_edit(s, ARRANGER_EDIT, |s| {
        let a = arr_mut(&mut s.session);
        for (i, position) in changes {
            a.clips[i].position = position;
        }
    });
    format!("Quick quantize: moved {moved} clip start{}", if moved == 1 { "" } else { "s" })
}

/// Pending placement or the rest of a batch; both use the regular export's hosted mixer.
#[derive(Debug)]
pub enum Render {
    Consolidate { a: u32, b: u32, used: Vec<u32>, before: Box<os_model::Project>, path: Option<PathBuf> },
    Tracks {
        todo: Vec<(u16, String)>,
        project: Box<os_model::Project>,
        before: Box<os_model::Project>,
        path: Option<PathBuf>,
        end: u32,
        stems: crate::export::PlaylistStems,
        cancelled: bool,
    },
}

/// A float WAV over an absolute song span. Each stem starts at tick zero and shares the same endpoint.
fn render_job(s: &State, dir: &Path, name: &str, a: u32, b: u32, master_fx: bool) -> crate::export::Job {
    let mut j = crate::pattern_render_ui::job(s, dir, name);
    j.options.tail = crate::export::Tail::Cut;
    j.options.master_fx = master_fx;
    j.options.create_new = true;
    j.span = Some((u64::from(a), u64::from(b)));
    j.tempo = (s.session.project.tick_tempo(s.tempo()), f64::from(b - a) / f64::from(s.session.project.ppq.max(1)));
    j
}

fn render_dir(s: &State) -> PathBuf {
    s.session.path.as_ref().and_then(|p| p.parent()).map(|d| d.join("Rendered")).unwrap_or_else(|| std::env::temp_dir().join("Lemon Studio").join("Rendered"))
}

fn automation_source(project: &os_model::Project, source: ClipSource) -> bool {
    matches!(source, ClipSource::Channel(ch) if project.automation(ch).is_some())
}

/// Tools > Export all playlist tracks. Keep the arrangement and track names from the start of the batch.
pub fn export_tracks(app: &mut App) -> String {
    if app.state.session.export.is_some() {
        return "Export tracks: another render is running".into();
    }
    let s = &app.state;
    let mut project = crate::rack::play_project(s);
    let Some(arr) = project.arrangement_mut() else { return "Export tracks: the arranger has no clips to play".into() };
    arr.clips = clips(&s.session).iter().copied().filter(|c| !c.muted && track_on(&s.session, c.track)).collect();
    let Some(end) = arr.clips.iter().map(Clip::end).max().filter(|&end| end > 0) else {
        return "Export tracks: the arranger has no clips to play".into();
    };
    let mut tracks: Vec<u16> = arr.clips.iter().map(|c| c.track).collect();
    tracks.sort_unstable();
    tracks.dedup();
    let todo = tracks.into_iter().rev().map(|t| (t, track_name(&s.session, t))).collect();
    if let Some(problem) = unavailable_source(s, &project, project.arrangement().into_iter().flat_map(|a| &a.clips)) {
        return format!("Export tracks: {problem}");
    }
    let stem = s.session.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| "Untitled".to_string(), |n| n.to_string_lossy().into_owned());
    let stems = match crate::export::PlaylistStems::new(&render_dir(s), &stem) {
        Ok(stems) => stems,
        Err(e) => return format!("Export tracks: {e}"),
    };
    let before = Box::new((*s.session.project).clone());
    let path = s.session.path.clone();
    app.playlist_render = Some(Render::Tracks { todo, project: Box::new(project), before, path, end, stems, cancelled: false });
    next_track(app)
}

/// Starts the next track. Automation lanes control the whole mix, including individual stems.
fn next_track(app: &mut App) -> String {
    let Some(Render::Tracks { todo, project, before, path, end, stems, .. }) = &mut app.playlist_render else {
        return String::new();
    };
    // The engine uses the session's loaded instruments and effects. If the project changed between files, those
    // hosts may now belong to other rows even though the batch still has the starting arrangement.
    if *app.state.session.project != **before || app.state.session.path != *path {
        app.playlist_render = None;
        return "Project changed during export. Stem files were discarded.".into();
    }
    let Some((t, name)) = todo.pop() else {
        let Some(Render::Tracks { stems, .. }) = app.playlist_render.take() else { unreachable!() };
        return match stems.publish() {
            Ok((count, dir)) => format!("Exported {count} track{} to {}", if count == 1 { "" } else { "s" }, dir.display()),
            Err(e) => format!("Export tracks: {e}"),
        };
    };
    let mut p = (**project).clone();
    render_context::isolate(&mut p, |c| c.track == t);
    let dir = stems.staging_dir();
    let stem = crate::pattern_render::file_stem(dir, &format!("{:02} {name}", t + 1));
    let job = render_job(&app.state, dir, &stem, 0, *end, true);
    app.start_export_of(job, p, true);
    format!("Exporting track {}...", t + 1)
}

/// Neutralize the master in a render whose result will return to the project's master input.
fn master_input(p: &mut os_model::Project) {
    use target::Target::*;
    if let Some(master) = p.mixer.iter_mut().find(|t| t.index == 0) {
        let dry = os_model::MixerTrack::new(0);
        master.enabled = true;
        master.slots = dry.slots;
        master.slots_enabled = false;
        master.volume = dry.volume;
        master.pan = dry.pan;
        master.stereo_separation = dry.stereo_separation;
        master.polarity = false;
        master.swap = false;
        master.eq = dry.eq;
        master.latency_in = 0.0;
        master.latency_out = 0.0;
    }
    let keep = |t| !matches!(target::decode(t), MixerVolume(0) | MixerPan(0) | MixerSeparation(0) | MixerEq(0, ..) | SlotOn(0, _) | SlotMix(0, _) | SlotParam(0, ..));
    for pattern in &mut p.patterns {
        pattern.controls.retain(|c| keep(c.kind));
    }
    for automation in &mut p.automations {
        automation.targets.retain(|&t| keep(t));
    }
    p.init_controls.retain(|c| keep(c.target));
    p.controller_links.retain(|c| keep(c.target()));
}

fn consolidate_track(s: &State, a: u32, b: u32) -> Option<u16> {
    let start = track_after_used(s);
    let rows = Rows::new(s);
    (start..TRACKS).chain(0..start).find(|&t| {
        track_on(&s.session, t)
            && !rows.strip(t)
            && track_info(&s.session, t).is_none_or(|track| !track.locked && track.clip_lock.is_none() && track.link.is_none())
            && !clips(&s.session).iter().any(|c| c.track == t && c.position < b && c.end() > a)
    })
}

fn unavailable_source<'a>(s: &State, project: &os_model::Project, selected: impl IntoIterator<Item = &'a Clip>) -> Option<String> {
    let mut channels = std::collections::BTreeSet::new();
    for clip in selected {
        match clip.source {
            ClipSource::Channel(ch) => { channels.insert(ch); }
            ClipSource::Pattern(n) => {
                let (start, end) = clip.window.unwrap_or((0.0, f64::from(project.pattern_length(n))));
                channels.extend(project.pattern(n).into_iter().flat_map(|p| p.notes.iter())
                    .filter(|n| !n.muted() && f64::from(n.position) < end
                        && (f64::from(n.position) >= start || (project.play_truncated && f64::from(n.position.saturating_add(n.length)) > start)))
                    .map(|n| n.channel));
            }
        }
    }

    let mut remaining: Vec<u16> = channels.iter().copied().collect();
    let instruments = s.session.plugins.instruments();
    while let Some(index) = remaining.pop() {
        let Some((row, ch)) = project.channels.iter().enumerate().find(|(_, ch)| ch.index == index && ch.enabled) else { continue };
        for &child in &ch.layer_children {
            if channels.insert(child) {
                remaining.push(child);
            }
        }
        let name = || source_name(&s.session, ClipSource::Channel(index));
        if ch.kind == ChannelKind::Plugin && !instruments.iter().any(|(r, _)| *r == row) {
            return Some(format!("the instrument for {} is unavailable", name()));
        }
        if ch.kind.is_sampler() {
            if let Some(path) = &ch.sample_path {
                let path = crate::plugins::resolve_sample(&s.session.settings, path);
                let path = Path::new(&path);
                if lemon_sampler::stream::length(path).is_none() && os_engine::sample::load_shared(path).is_err() {
                    return Some(format!("the sample for {} could not be read", name()));
                }
            }
        }
    }
    None
}

/// Tools > Consolidate. A time selection chooses overlapping clips; render them in full so replacing them preserves
/// their sound on either side of the selection.
pub fn consolidate(app: &mut App) -> String {
    if app.state.session.export.is_some() {
        return "Consolidate: another render is running".into();
    }
    let s = &mut app.state;
    clip_ids(s);
    let range = s.playlist.range.filter(|(a, b)| b > a);
    if range.is_none() && s.playlist.sel.is_empty() {
        return "Consolidate: select clips or a time range first".into();
    }
    let mut used = Vec::new();
    let (mut a, mut b) = range.unwrap_or((u32::MAX, 0));
    for (i, c) in clips(&s.session).iter().enumerate() {
        if c.muted || !track_on(&s.session, c.track) || c.length == 0 || automation_source(&s.session.project, c.source) {
            continue;
        }
        if (!s.playlist.sel.is_empty() && !s.playlist.sel.contains(&i)) || range.is_some_and(|(a, b)| c.position >= b || c.end() <= a) {
            continue;
        }
        a = a.min(c.position);
        b = b.max(c.end());
        used.push(c.id.0);
    }
    if used.is_empty() {
        return "Consolidate: no audible clips in the selection".into();
    }
    if consolidate_track(s, a, b).is_none() {
        return "Consolidate: no available playlist track".into();
    }
    let before = Box::new((*s.session.project).clone());
    let path = s.session.path.clone();
    let mut p = crate::rack::play_project(s);
    if let Some(arr) = p.arrangement_mut() {
        arr.clips = clips(&s.session).to_vec();
    }
    master_input(&mut p);
    render_context::isolate(&mut p, |c| used.contains(&c.id.0));
    let inputs = p.arrangement().into_iter().flat_map(|a| &a.clips);
    if let Some(problem) = unavailable_source(s, &p, inputs) {
        return format!("Consolidate: {problem}");
    }
    let dir = render_dir(s);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return format!("Consolidate: {e}");
    }
    let stem = crate::pattern_render::file_stem(&dir, "Consolidated");
    let job = render_job(s, &dir, &stem, a, b, false);
    app.playlist_render = Some(Render::Consolidate { a, b, used, before, path });
    app.start_export_of(job, p, true);
    "Consolidating...".into()
}

/// Place the decoded WAV and mute its sources in the same undo step.
fn consolidate_place(s: &mut State, a: u32, b: u32, used: &[u32], file: &Path) -> String {
    let Some(path) = file.to_str().map(str::to_owned) else {
        return format!("Consolidate: kept the WAV at {} because its path cannot be stored as a project sample", file.display());
    };
    if s.session.samples.wave(&s.session.settings, &path).is_none() {
        return format!("Consolidate: could not read back {}", file.display());
    }
    let Some(track) = consolidate_track(s, a, b) else { return "Consolidate: no available playlist track".into() };
    crate::mixer::track_ids(s);
    let p = &s.session.project;
    let master = p.mixer.iter().find(|t| t.index == 0).map(|t| t.id.0);
    let mut muted: Vec<_> = clips(&s.session).iter().map(|x| {
        let mut c = crate::control::command::ClipIn::of(x, p);
        if used.contains(&x.id.0) {
            c.muted = Some(true);
        }
        c
    }).collect();
    let add = Command::AddAudioClip { path, track: track + 1, position: a, mixer: master };
    let then = move |s: &State, r: &[serde_json::Value]| -> Vec<Command> {
        let clip = r[0]["clip"].as_u64().unwrap_or_default() as u32;
        let channel = r[0]["channel"].as_u64().unwrap_or_default() as u32;
        let p = &s.session.project;
        if let Some(x) = clips(&s.session).iter().find(|x| x.id.0 == clip) {
            let mut c = crate::control::command::ClipIn::of(x, p);
            c.preserve_timeline_length(b - a);
            muted.push(c);
        }
        let values = std::collections::BTreeMap::from([("main_pitch".to_string(), 0.0)]);
        vec![Command::SetMisc { channel, values }, Command::SetClips { clips: muted }]
    };
    match crate::control_ui::command_then(s, "Consolidate", vec![add], then) {
        Ok(_) => format!("Consolidated to {}", file.display()),
        Err(e) => format!("Consolidate: {e}"),
    }
}

impl App {
    pub(crate) fn playlist_render_done(&mut self, r: Render, result: Result<(f64, Vec<PathBuf>), String>) {
        let msg = match (r, result) {
            (Render::Consolidate { .. }, Err(e)) => format!("Consolidate: {e}"),
            (Render::Tracks { cancelled: true, .. }, _) => crate::export::CANCELLED.into(),
            (Render::Tracks { .. }, Err(e)) if e == crate::export::CANCELLED => e,
            (Render::Tracks { .. }, Err(e)) => format!("Export tracks: {e}"),
            (Render::Consolidate { a, b, used, before, path }, Ok((_, files))) => match files.first() {
                Some(f) if *self.state.session.project == *before && self.state.session.path == path
                    && used.iter().all(|id| clips(&self.state.session).iter().any(|c| c.id.0 == *id)) =>
                    consolidate_place(&mut self.state, a, b, &used, f),
                Some(f) => format!("Project changed during consolidation. Kept the render at {}", f.display()),
                None => "Consolidate: no file was written".into(),
            },
            (Render::Tracks { todo, project, before, path, end, mut stems, cancelled }, Ok((_, files))) => {
                match stems.track_done(files) {
                    Ok(()) => {
                        self.playlist_render = Some(Render::Tracks { todo, project, before, path, end, stems, cancelled });
                        next_track(self)
                    }
                    Err(e) => format!("Export tracks: {e}"),
                }
            }
        };
        self.state.message = Some(msg);
        self.invalidate();
    }
}

/// Keys while the playlist is focused. Returns true when handled.
pub fn key(app: &mut App, key: &crate::keys::Key, ctrl: bool, alt: bool) -> bool {
    use crate::keys::{Key, NamedKey};
    if matches!(key, Key::Named(NamedKey::Escape))
        && matches!(app.drag, Some(Drag::Pl(PlDrag::Point { .. })))
        && let Some(edit) = app.state.playlist.auto_before.take()
    {
        put_points(&mut app.state.session, edit.channel, edit.points);
        app.drag = None;
        app.invalidate();
        return true;
    }
    let shift = app.shift;
    // Inline text box first.
    if app.state.playlist.edit.is_some() {
        let e = app.state.playlist.edit.as_mut().expect("checked");
        match key {
            Key::Named(NamedKey::Enter) => commit_edit_app(app),
            Key::Named(NamedKey::Escape) => app.state.playlist.edit = None,
            // A selected text goes as a whole (the value box, spec: ui/type-in-value.md §1, §8).
            Key::Named(NamedKey::Backspace) => {
                if std::mem::take(&mut e.sel) {
                    e.text.clear();
                } else {
                    e.text.pop();
                }
            }
            Key::Named(NamedKey::Space) | Key::Character(_) if !ctrl => {
                if std::mem::take(&mut e.sel) {
                    e.text.clear();
                }
                e.text.push_str(if let Key::Character(c) = key { c } else { " " });
            }
            Key::Character(c) if ctrl && c.eq_ignore_ascii_case("v") && matches!(e.target, EditTarget::Suno(_)) => {
                match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                    Ok(text) if text.len() <= 64 * 1024 => {
                        if std::mem::take(&mut e.sel) { e.text.clear(); }
                        if e.text.len() + text.len() <= 64 * 1024 { e.text.push_str(&text); }
                    }
                    Ok(_) => app.state.suno.status = "The clipboard text is too long".into(),
                    Err(_) => app.state.suno.status = "Could not read text from the clipboard".into(),
                }
            }
            Key::Character(c) if c.eq_ignore_ascii_case("a") && matches!(e.target, EditTarget::TypeIn(..) | EditTarget::InternalMapping(_) | EditTarget::PointValue(_) | EditTarget::AutomationTempoRange(_) | EditTarget::Suno(_)) => e.sel = !e.text.is_empty(),
            _ => {}
        }
        app.invalidate();
        return true;
    }
    if app.state.playlist.popup.is_some() && matches!(key, Key::Named(NamedKey::Escape)) {
        app.state.playlist.popup = None;
        app.invalidate();
        return true;
    }
    let ctrl_only = ctrl && !alt && !shift;
    let shift_only = shift && !ctrl && !alt;
    let cmd = match key {
        // Shift+4 and Shift+5 by the key, whatever the layout types with it (a Turkish Shift+4 is "+").
        _ if shift && !ctrl && !alt && app.shift_digit(key, 4) => Cmd::ZoomAll,
        _ if shift && !ctrl && !alt && app.shift_digit(key, 5) => Cmd::ZoomSelection,
        Key::Character(c) if ctrl && alt && !shift && c.eq_ignore_ascii_case("c") => Cmd::Consolidate,
        Key::Character(c) if ctrl && shift && !alt && c.eq_ignore_ascii_case("c") => Cmd::MakeUnique,
        // Performance mode, also with Shift (spec: ui/playlist.md, ui/performance-mode.md §1).
        Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("p") => Cmd::PerfToggle,
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("a") => Cmd::SelectAll,
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("d") => Cmd::Deselect,
        Key::Character(c) if ctrl_only && c.eq_ignore_ascii_case("c") => Cmd::Copy,
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("x") => Cmd::Cut,
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("v") => Cmd::Paste,
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("b") => Cmd::Duplicate,
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("z") => Cmd::Undo,
        Key::Character(c) if alt && !ctrl && c.eq_ignore_ascii_case("m") => Cmd::Mute(!shift),
        Key::Character(c) if alt && !ctrl && shift && c.eq_ignore_ascii_case("t") => Cmd::AddSignature,
        Key::Character(c) if alt && !ctrl && c.eq_ignore_ascii_case("t") => Cmd::AddMarker,
        Key::Character(c) if shift && !ctrl && !alt && c.eq_ignore_ascii_case("t") => Cmd::PlaceLoop,
        Key::Character(c) if shift && !ctrl && !alt && c.eq_ignore_ascii_case("z") => Cmd::ZoomSelection,
        Key::Character(c) if shift && !ctrl && !alt && c.eq_ignore_ascii_case("m") => Cmd::StretchMode,
        Key::Named(NamedKey::Enter) if ctrl && !alt && !shift => Cmd::SelectTime,
        Key::Character(c) if shift_only && c.eq_ignore_ascii_case("c") => Cmd::SelectSource,
        Key::Character(c) if shift && !ctrl && !alt && c.eq_ignore_ascii_case("i") => Cmd::InvertSelection,
        Key::Character(c) if shift && !ctrl && !alt && c.eq_ignore_ascii_case("g") => Cmd::GroupClips,
        Key::Character(c) if alt && !ctrl && (c.eq_ignore_ascii_case("g") || c.eq_ignore_ascii_case("u")) => Cmd::UngroupClips,
        Key::Named(NamedKey::End) if !ctrl && !alt => Cmd::ZoomSelection,
        Key::Named(NamedKey::Tab) if shift && !ctrl && !alt => Cmd::CycleSnap,
        // The global snap on / off (spec: ui/global-snap.md §1).
        Key::Named(NamedKey::Backspace) if !ctrl && !alt => {
            app.state.message = Some(crate::snap::toggle(&mut app.state));
            app.invalidate();
            return true;
        }
        // Tool letters; with Shift too, which the typing keyboard leaves alone (it takes the plain letters as notes).
        // Shift+T and Shift+Z were taken above (as in the piano roll, spec: ui/piano-keys.md §4 rule 16).
        Key::Character(c) if !ctrl && !alt && (shift || !app.typing_on()) && PlTool::from_letter(c).is_some() => {
            Cmd::Tool(PlTool::from_letter(c).expect("checked"))
        }
        Key::Named(NamedKey::Delete) if ctrl_only => Cmd::DeleteSpace,
        Key::Named(NamedKey::Insert) if ctrl_only => Cmd::InsertSpace,
        Key::Named(NamedKey::Insert) if ctrl && alt && !shift => Cmd::SliceInsertSpace,
        Key::Named(NamedKey::Delete) if !ctrl && !alt && !shift => Cmd::Delete,
        Key::Named(NamedKey::PageUp) => Cmd::ZoomIn,
        Key::Named(NamedKey::PageDown) => Cmd::ZoomOut,
        Key::Named(NamedKey::ArrowLeft) if shift_only => Cmd::ShiftTime(-1),
        Key::Named(NamedKey::ArrowRight) if shift_only => Cmd::ShiftTime(1),
        Key::Named(NamedKey::ArrowUp) if shift_only => Cmd::ShiftTracks(-1),
        Key::Named(NamedKey::ArrowDown) if shift_only => Cmd::ShiftTracks(1),
        Key::Named(NamedKey::ArrowUp) if ctrl_only => {
            let s = &mut app.state;
            s.playlist.track = s.playlist.track.saturating_sub(1);
            app.invalidate();
            return true;
        }
        Key::Named(NamedKey::ArrowDown) if ctrl_only => {
            let s = &mut app.state;
            s.playlist.track = (s.playlist.track + 1).min(TRACKS - 1);
            app.invalidate();
            return true;
        }
        Key::Named(NamedKey::Enter) if ctrl => {
            // Play from the song start.
            app.state.set_song_mode(true);
            app.state.session.song_pos = 0;
            app.play_song_from(0);
            return true;
        }
        Key::Named(NamedKey::Escape) => {
            // Also closes menus and the picker (the global Escape).
            run(app, Cmd::Deselect);
            return false;
        }
        _ => return false,
    };
    if let Some(m) = run(app, cmd) {
        app.state.message = Some(m);
    }
    true
}

/// The timebase changed from `from` to `to` ticks per quarter (`Project::set_ppq` rescaled the project): the song
/// position, time selection, clipboard, clip brush and undo steps follow, so nothing of the old timebase comes
/// back (automation data stays, as in the project).
pub fn rescale(s: &mut State, from: u16, to: u16) {
    use os_model::rescale_tick;
    s.session.song_pos = rescale_tick(s.session.song_pos, from, to);
    let pl = &mut s.playlist;
    pl.range = pl.range.map(|(a, b)| (rescale_tick(a, from, to), rescale_tick(b, from, to)));
    pl.clipboard.iter_mut().for_each(|c| c.rescale(from, to));
    if let Some(c) = &mut pl.brush {
        c.rescale(from, to);
    }
}

/// The plugin window's ▸ menu (spec: ui/plugin-window.md "Docking and the window menu"): FL's entries; Detached and
/// Browse parameters work here, `fill_plugin_window_menu` and `presets::fill_window_menu` enable more. An effect slot's
/// window (`row` an `fx_key`) has no Piano roll and no Channel column, as in the original.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn plugin_window_menu(row: usize, detached: bool, x: f32, y: f32) -> Popup {
    // A container's effect has a slot effect's entries (Lemon Studio's design: spec plugins/patcher/README.md §4.3).
    let slot = crate::plugins::fx_of(row).is_some() || row >= crate::plugins::MEMBER_KEY;
    let mut items = vec![
        PItem::not_yet("Piano roll"),
        PItem::not_yet("Replace"),
        PItem::not_yet("Delete..."),
        PItem::head("Presets"),
        PItem::not_yet("Presets"),
        PItem::not_yet("Browse presets"),
        PItem::not_yet("Save preset as..."),
        PItem::not_yet("Add to favourites"),
        PItem::not_yet("Display preset name in preset selector").mark(Mark::Check(true)),
        PItem::head("A/B compare"),
        PItem::not_yet("Copy to B"),
        PItem::not_yet("Swap A / B"),
        PItem::head("Parameters"),
        PItem::new("Link all parameters...", Cmd::Remote(crate::remote::RCmd::LinkAll(row))),
        PItem::new("Show all parameters", Cmd::Param(crate::params::PCmd::Browse(row))),
        PItem::head("CPU"),
        PItem::not_yet("Allow threaded processing").mark(Mark::Check(true)),
        PItem::not_yet("Auto-bypass when silent").mark(Mark::Check(false)),
        PItem::sep(),
        PItem::not_yet("Rename, color and icon...").key("F2"),
        PItem::not_yet("Change color..."),
        PItem::not_yet("Random color"),
        PItem::not_yet("Change icon..."),
        // Named for what it does, not checked as in FL: Detach while docked, Attach while detached (owner, 2026-10-18).
        PItem::new(if detached { "Attach" } else { "Detach" }, Cmd::PluginDetach(row, !detached)),
        PItem::col(),
        PItem::head("Channel"),
        PItem::new("Save channel state as...", Cmd::ChannelState(crate::channel_states::CsCmd::Save(row))),
        PItem::new("Browse channel states", Cmd::ChannelState(crate::channel_states::CsCmd::Browse)),
        PItem::sep(),
        PItem::new("Route to free mixer track", Cmd::Rack(crate::rack::RCmd::AssignFree(row))).key("Ctrl+L"),
    ];
    if slot {
        items.remove(0);
        if let Some(c) = items.iter().position(|i| i.col) {
            items.truncate(c);
        }
    }
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// Plugin window menu > CPU (spec: ui/plugin-window.md "CPU"): flips Smart disable (`smart`) or Allow threaded processing
/// of the plugin in window `key`, one undo step. Saved with the plugin (event 212's flags); the engine renders the same.
pub fn flip_plugin_cpu(s: &mut State, key: usize, smart: bool) {
    if plugin_cpu(&s.session, key).is_none() {
        return;
    }
    let flip = |c: &mut os_model::PluginCpu| {
        let b = if smart { &mut c.smart_disable } else { &mut c.threaded };
        *b = !*b;
    };
    let name = if smart { "Auto-bypass when silent" } else { "Threaded processing" };
    if let Some((t, k, id)) = crate::edit::container::of_key(&s.session, key) {
        crate::container_ui::edit_own(s, t, k, id, name, |m| flip(&mut m.cpu));
        return;
    }
    crate::mixer::track_ids(s);
    let c = match crate::plugins::fx_of(key) {
        Some((t, k)) => crate::mixer::track(&s.session, t).map(|m| {
            let mut cpu = m.slot_cpu[usize::from(k)];
            flip(&mut cpu);
            Command::SetSlot { track: m.id.0, slot: k, enabled: None, mix: None, name: None, color: None, sidechain: None, auto_bypass: Some(cpu.smart_disable), threaded: Some(cpu.threaded) }
        }),
        None => s.session.project.channels.get(key).map(|ch| {
            let mut cpu = ch.misc.cpu;
            flip(&mut cpu);
            let mut c = Command::set_channel(ch.id.0);
            if let Command::SetChannel { auto_bypass, threaded, .. } = &mut c {
                (*auto_bypass, *threaded) = (Some(cpu.smart_disable), Some(cpu.threaded));
            }
            c
        }),
    };
    if let Some(Err(e)) = c.map(|c| crate::control_ui::command(s, name, None, vec![c])) {
        s.message = Some(e);
    }
}

/// Enables the window menu's entries that act on the window's channel or slot (`key`, a rack row or a `fx_key`; spec:
/// ui/plugin-window.md "Lemon Studio: the channel and slot entries"). A channel's window: Piano roll, Delete...,
/// Rename, color and icon..., Change color... and Random color are the rack's channel menu entries of those names
/// (ui/channel-rack.md §18), the boxes opening at the mouse as the picker's do. An effect slot's window: Replace ▸,
/// Delete... and Rename, color and icon... are the mixer slot menu's (ui/mixer.md §7.2), on that slot whichever track
/// is selected, and so are Change color... ▸ and Random color (the slot's colour). Both: the CPU entries (`fill_cpu`).
pub fn fill_plugin_window_menu(s: &State, key: usize, menu: &mut Popup) {
    use crate::mixer::MCmd;
    use crate::rack::RCmd;
    let set = |it: &mut PItem, cmd: Cmd| {
        it.cmd = cmd;
        it.enabled = true;
    };
    // Every command of a slot's entries runs with its track selected.
    fn on_track(t: u16, items: &mut [PItem]) {
        for it in items.iter_mut() {
            if it.cmd != Cmd::Nothing {
                it.cmd = Cmd::SlotWin(t, Box::new(std::mem::replace(&mut it.cmd, Cmd::Nothing)));
            }
            on_track(t, &mut it.children);
        }
    }
    // A container's effect: Replace ▸ puts another effect in its place (an instrument, another instrument), Delete...
    // removes it from the container. Its own name, colour, icon and CPU switches are a slot's entries on the member
    // (Lemon Studio's design, spec: plugins/patcher/README.md §4.5), each one undo step, saved with the container.
    if let Some(&(t, k, id)) = s.session.plugin_members.get(&key) {
        let Some(list) = crate::edit::container::members(&s.session, t, k) else { return };
        let Some(i) = list.iter().position(|m| m.id == id) else { return };
        let target = if list[i].instrument { crate::plugin_menu::Target::MemberInst(k, i) } else { crate::plugin_menu::Target::Member(k, i) };
        for it in menu.items.iter_mut() {
            match &*it.label {
                "Replace" => {
                    let mut replace = crate::plugin_menu::items(s, target, true);
                    on_track(t, &mut replace);
                    *it = PItem::sub("Replace", replace);
                }
                "Delete..." => set(it, Cmd::SlotWin(t, Box::new(Cmd::Mixer(MCmd::Member(k, i, crate::container::Op::Remove))))),
                "Rename, color and icon..." => set(it, Cmd::SlotWin(t, Box::new(Cmd::Mixer(MCmd::MemberRename(k, i))))),
                "Change color..." => {
                    let mut colors = crate::mixer::color_items(|c| Cmd::Mixer(MCmd::MemberColor(k, i, c)));
                    on_track(t, &mut colors);
                    *it = PItem::sub("Change color...", colors);
                }
                "Random color" => set(it, Cmd::SlotWin(t, Box::new(Cmd::Mixer(MCmd::MemberRandomColor(k, i))))),
                "Change icon..." => *it = PItem::sub("Change icon...", icon_items(&s.session, key)),
                _ => {}
            }
        }
        fill_cpu(&s.session, key, menu);
        return;
    }
    if let Some((t, k)) = crate::plugins::fx_of(key) {
        for it in menu.items.iter_mut() {
            match &*it.label {
                "Replace" => {
                    let mut replace = crate::plugin_menu::items(s, crate::plugin_menu::Target::Fx(Some(k)), true);
                    on_track(t, &mut replace);
                    *it = PItem::sub("Replace", replace);
                }
                "Delete..." => set(it, Cmd::SlotWin(t, Box::new(Cmd::Mixer(MCmd::SlotDelete(k))))),
                "Rename, color and icon..." => set(it, Cmd::SlotWin(t, Box::new(Cmd::Mixer(MCmd::SlotRename(k))))),
                "Change color..." => {
                    let mut colors = crate::mixer::color_items(|c| Cmd::Mixer(MCmd::SlotColor(k, c)));
                    on_track(t, &mut colors);
                    *it = PItem::sub("Change color...", colors);
                }
                "Random color" => set(it, Cmd::SlotWin(t, Box::new(Cmd::Mixer(MCmd::SlotRandomColor(k))))),
                "Change icon..." => *it = PItem::sub("Change icon...", icon_items(&s.session, key)),
                _ => {}
            }
        }
        fill_cpu(&s.session, key, menu);
        return;
    }
    let Some(ch) = s.session.project.channels.get(key).map(|c| c.index) else { return };
    for it in menu.items.iter_mut() {
        match &*it.label {
            "Piano roll" => set(it, Cmd::Rack(RCmd::PianoRoll(key))),
            "Delete..." => set(it, Cmd::Rack(RCmd::Delete(key))),
            "Rename, color and icon..." => set(it, Cmd::Pick(PickCmd::Rename, ch)),
            "Change color..." => set(it, Cmd::Pick(PickCmd::ChangeColor, ch)),
            "Random color" => set(it, Cmd::Rack(RCmd::RandomColor(key))),
            "Change icon..." => *it = PItem::sub("Change icon...", icon_items(&s.session, key)),
            _ => {}
        }
    }
    fill_cpu(&s.session, key, menu);
    let session = &s.session;
    if os_session::project_plugins::channel_accepts_midi_port(&session.project, &session.plugins, key) {
        let port = session.project.channels[key].misc.midi_input.map_or_else(|| "Off".to_owned(), |p| p.to_string());
        menu.items.push(PItem::new(format!("MIDI input port ({port})..."), Cmd::TypeIn(crate::typein::Target::MidiInput(key))));
    }
}

/// Change icon... ▸: None, then [`ICONS`], the current one ticked; each sets the icon of `key` (a rack row, a mixer
/// track's `TRACK_ICON_KEY + track` or an `fx_key`).
pub fn icon_items(s: &crate::session::Session, key: usize) -> Vec<PItem> {
    // A container's member: its own icon, saved with the container (`crate::container::Member::icon`).
    let cur = match crate::edit::container::of_key(s, key) {
        Some((t, k, id)) => crate::edit::container::member(s, t, k, id).and_then(|m| m.icon),
        None => window_icon(&s.project, key),
    };
    let mut v = vec![PItem::new("None", Cmd::SetIcon(key, None)).mark(Mark::Check(cur.is_none()))];
    v.extend(ICONS.iter().enumerate().map(|(i, &(name, icon))| PItem::new(name, Cmd::SetIcon(key, Some(i))).mark(Mark::Check(cur == Some(icon)))));
    v
}

/// Topmost clip under (x, y): the last one in the list (drawn on top).
pub fn clip_at(s: &crate::session::Session, g: &PGeom, x: f32, y: f32) -> Option<usize> {
    clips(s).iter().enumerate().rev().find(|(_, c)| g.clip_rect(c).contains(x, y)).map(|(i, _)| i)
}

/// `c` as drawn with its edges `left` and `right` px from where they are, for a resize on its way
/// (spec: ui/animations.md §4.10). The window goes with the edges, as in [`resize_left`] and [`resize_right`], so that
/// the content stays put.
pub fn with_edges(s: &crate::session::Session, g: &PGeom, c: &Clip, left: f32, right: f32) -> Clip {
    let dl = f64::from(left / g.ppt).round() as i64;
    let dr = f64::from(right / g.ppt).round() as i64;
    let end = (i64::from(c.end()) + dr).max(1);
    let pos = (i64::from(c.position) + dl).clamp(0, end - 1);
    let mut drawn = *c;
    drawn.position = pos as u32;
    drawn.length = (end - pos) as u32;
    if c.window.is_some() || dl != 0 || (dr != 0 && c.timeline_length.is_some()) {
        let (w0, w1) = window(s, c);
        let from = (w0 + clip_to_src(s, c, (pos - i64::from(c.position)) as f64)).max(0.0);
        drawn.window = Some((from, w1 + clip_to_src(s, c, dr as f64)));
        drawn.timeline_length = None;
    }
    drawn
}

/// Screen x of an automation point of clip `c`.
pub fn point_x(s: &crate::session::Session, g: &PGeom, c: &Clip, beat: f64) -> f32 {
    let (w0, _) = window(s, c);
    g.x_of(c.position as f32 + ((beat - w0) * f64::from(g.ppq)) as f32)
}

/// Beat in the automation under screen x for clip `c`.
pub fn beat_at(s: &crate::session::Session, g: &PGeom, c: &Clip, x: f32) -> f64 {
    let (w0, _) = window(s, c);
    w0 + f64::from(g.tick_at(x) - c.position as f32) / f64::from(g.ppq)
}

/// The point of an automation clip near (x, y) (8 px).
pub fn point_near(s: &crate::session::Session, g: &PGeom, ci: usize, x: f32, y: f32) -> Option<usize> {
    let c = clips(s).get(ci)?;
    let ClipSource::Channel(ch) = c.source else { return None };
    let a = s.project.automation(ch)?;
    let body = g.body(c);
    a.points
        .iter()
        .enumerate()
        .map(|(i, p)| (i, (point_x(s, g, c, p.beat) - x).hypot(value_y(body, p.value) - y)))
        .filter(|&(_, d)| d <= 8.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// The visible handle for the segment ending at point `i`, including segments cut by a clip's trim.
pub fn tension_handle(s: &crate::session::Session, g: &PGeom, c: &Clip, a: &os_model::Automation, i: usize) -> Option<(f32, f32)> {
    let p = a.points.get(i.checked_sub(1)?)?;
    let q = a.points.get(i)?;
    if !q.mode.has_tension() || point_x(s, g, c, q.beat) - point_x(s, g, c, p.beat) <= 16.0 {
        return None;
    }
    let body = g.body(c);
    let mid = (p.beat + q.beat) / 2.0;
    let x = point_x(s, g, c, mid);
    if x < body.x || x >= body.right() {
        return None;
    }
    let y = value_y(body, a.value_at(mid)?);
    body.contains(x, y).then_some((x, y))
}

/// The visible tension handle near (x, y), by index of the segment's end point.
pub fn handle_near(s: &crate::session::Session, g: &PGeom, ci: usize, x: f32, y: f32) -> Option<usize> {
    let c = clips(s).get(ci)?;
    let ClipSource::Channel(ch) = c.source else { return None };
    let a = s.project.automation(ch)?;
    (1..a.points.len()).find(|&i| tension_handle(s, g, c, a, i).is_some_and(|(hx, hy)| (hx - x).hypot(hy - y) <= 6.0))
}

/// Distance from (x, y) to the curve at x.
pub fn curve_dist(s: &crate::session::Session, g: &PGeom, ci: usize, x: f32, y: f32) -> Option<f32> {
    let c = clips(s).get(ci)?;
    let ClipSource::Channel(ch) = c.source else { return None };
    let a = s.project.automation(ch)?;
    let v = a.value_at(beat_at(s, g, c, x))?;
    Some((value_y(g.body(c), v) - y).abs())
}

fn channel_sample(s: &crate::session::Session, index: u16) -> Option<&str> {
    s.project.channel(index)?.sample_path.as_deref().filter(|path| !path.is_empty())
}

fn comp_recording_take(s: &mut State, i: usize, range: (u32, u32)) -> Option<String> {
    clip_ids(s);
    match crate::track_rec::comp_take(&s.session, i, range) {
        Ok(Some(clips)) => {
            let clips = clips.iter().map(|clip| {
                let mut input = crate::control::command::ClipIn::of(clip, &s.session.project);
                input.copy_timeline_length(clip);
                input
            }).collect();
            arr_apply(s, "Comp recording take", vec![Command::SetClips { clips }])
                .or_else(|| Some("Recording take promoted".into()))
        }
        Ok(None) => None,
        Err(message) => Some(message.into()),
    }
}

pub fn clip_menu(state: &State, i: usize, x: f32, y: f32) -> Popup {
    let s = &state.session;
    let c = clips(s)[i];
    let head = match source_kind(s, c.source) {
        PickKind::Pattern => "Pattern clip",
        PickKind::Audio => "Audio clip",
        PickKind::Automation => "Automation clip",
    };
    let mut items = vec![
        PItem::head(head),
        PItem::new("Preview", Cmd::ClipPreview(i)),
        PItem::sep(),
        PItem::new("Muted", Cmd::ClipMute(i)).mark(Mark::Check(c.muted)),
        PItem::sep(),
        PItem::new("Rename...", Cmd::ClipRename(i)),
        PItem::new("Random color", Cmd::ClipRandomColor(i)),
        PItem::sep(),
    ];
    match source_kind(s, c.source) {
        PickKind::Pattern => {
            items.push(PItem::new("Edit pattern", Cmd::ClipEditSource(i)));
            items.push(PItem::new("Make unique", Cmd::ClipUnique(i)));
        }
        PickKind::Audio => {
            if let Some(recording) = c.recording {
                let mut lanes = std::collections::BTreeMap::new();
                for clip in clips(s) {
                    if let Some(take) = clip.recording.filter(|take| take.group == recording.group) {
                        let (active, available) = lanes.entry(take.lane).or_insert((false, true));
                        *active |= !clip.muted;
                        *available &= track_on(s, clip.track);
                    }
                }
                let comped = lanes.values().filter(|&&(active, _)| active).count() > 1;
                let choices = lanes.into_iter().map(|(lane, (active, available))| {
                    let take = os_model::RecordingTake { group: recording.group, lane };
                    let mark = if comped { Mark::Check(active) } else { Mark::Radio(active) };
                    let choice = PItem::new(format!("Take {lane}"), Cmd::ClipRecordingTake(take)).mark(mark);
                    if available { choice } else { choice.off() }
                }).collect();
                items.push(PItem::sub("Recording takes", choices));
                let promote = PItem::new("Use take in time selection", Cmd::ClipCompTake(i));
                let intersects = state.playlist.range.and_then(|range| crate::track_rec::take_comp_span(s, i, range)).is_some();
                items.push(if intersects { promote } else { promote.off() });
            }
            items.push(PItem::new("Properties...", Cmd::ClipProperties(i)));
            items.push(PItem::sub("Fades and gain", [
                ("Fade in (ms)...", Handle::FadeIn),
                ("Fade out (ms)...", Handle::FadeOut),
                ("Clip gain (dB)...", Handle::Gain),
            ].into_iter().map(|(label, handle)| PItem::new(label, Cmd::ClipHandleValue(i, handle))).collect()));
            items.push(PItem::new("Make unique", Cmd::ClipUnique(i)));
            items.push(PItem::new("Make unique as sample", Cmd::ClipUniqueSample(i)));
            if let ClipSource::Channel(ch) = c.source
                && channel_sample(s, ch).is_some()
            {
                items.push(PItem::new(crate::external_editor::OPEN, Cmd::OpenExternalAudioEditor(ch)));
            }
        }
        PickKind::Automation => items.push(PItem::new("Make unique", Cmd::ClipUnique(i))),
    }
    items.push(PItem::new("Chop at grid", Cmd::ChopClips(Some(i))));
    items.push(PItem::new("Select all similar clips", Cmd::ClipSelectSimilar(i)));
    items.push(PItem::new("Delete", Cmd::ClipDelete(i)));
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// Right-click on an audio or automation clip in the picker (§10a): its channel's menu, as FL shows it there.
pub fn pick_menu(s: &crate::session::Session, ch: u16, x: f32, y: f32) -> Popup {
    let audio = source_kind(s, ClipSource::Channel(ch)) == PickKind::Audio;
    let it = |label: &'static str, c: PickCmd| PItem::new(label, Cmd::Pick(c, ch));
    let mut items = Vec::new();
    if audio {
        items.push(it("Preview", PickCmd::Preview));
    }
    items.extend([
        it("Select in arranger", PickCmd::SelectInPlaylist),
        it("Group selected...", PickCmd::Group),
        PItem::sep(),
        it("Rename, color and icon...", PickCmd::Rename),
        it("Change color...", PickCmd::ChangeColor),
        it("Random color", PickCmd::RandomColor),
        match s.project.channels.iter().position(|c| c.index == ch) {
            Some(row) => PItem::sub("Change icon...", icon_items(s, row)),
            None => PItem::not_yet("Change icon..."),
        },
        PItem::sep(),
    ]);
    if audio {
        // Greyed while the channel has no sample to open.
        let edit = it("Edit sample...", PickCmd::EditSample);
        let has = channel_sample(s, ch).is_some();
        items.extend([it("Load sample...", PickCmd::LoadSample), if has { edit } else { edit.off() }]);
        if has && crate::external_editor::configured(&s.settings).is_some() {
            items.push(PItem::new(crate::external_editor::OPEN, Cmd::OpenExternalAudioEditor(ch)));
        }
    }
    // Ticked while the channel's cut and cut by are one group, as on the rack's channel menu (ui/channel-rack.md §18).
    let cuts = s.project.channel(ch).is_some_and(|c| crate::rack::cuts_itself(&c.misc));
    items.extend([it("Chokes itself", PickCmd::CutItself).mark(Mark::Check(cuts)), PItem::sep(), it("Clone", PickCmd::Clone)]);
    if !audio {
        items.push(it("Clone with links", PickCmd::Clone));
    }
    items.push(it("Delete...", PickCmd::Delete));
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// A track's Performance settings ▸ (spec: ui/performance-mode.md §4): Press, Motion, Trigger sync with Queue and
/// Tolerant, Position sync, a column each.
pub fn perf_items(s: &crate::session::Session, t: u16) -> Vec<PItem> {
    use os_model::PerfSettings as P;
    let p = track_info(s, t).map(|x| x.perf).unwrap_or_default();
    let list = |head: &'static str, which: u8, labels: &[&'static str], on: u8, col: bool| {
        let mut v = vec![PItem { col, ..PItem::head(head) }];
        v.extend(labels.iter().enumerate().map(|(k, l)| PItem::new(*l, Cmd::PerfSet(t, which, k as u8)).mark(Mark::Radio(on == k as u8))));
        v
    };
    let mut items = list("Press", 0, &P::PRESSES, p.press, false);
    items.extend(list("Motion", 1, &P::MOTIONS, p.motion, true));
    items.extend(list("Trigger sync", 2, &P::SYNCS, p.trigger_sync, true));
    items.push(PItem::new("Queue", Cmd::PerfSet(t, 4, u8::from(!p.queue))).mark(Mark::Check(p.queue)));
    items.push(PItem::new("Tolerant", Cmd::PerfSet(t, 5, u8::from(!p.tolerant))).mark(Mark::Check(p.tolerant)));
    items.extend(list("Position sync", 3, &P::SYNCS, p.position_sync, true));
    items
}

/// Marker `i`'s menu (§7a): the row's items at `tick`, a header "<name> at <bar>:<step>:<tick>", Delete, Rename...,
/// Move content left / right, then its action.
pub fn marker_menu(s: &crate::session::Session, i: usize, tick: u32, x: f32, y: f32) -> Popup {
    let Some(m) = markers(s).get(i) else { return lane_menu(tick, x, y) };
    let (b, st, t) = crate::views::toolbar::bst_ticks(f64::from(m.position) * 96.0 / f64::from(ppq(s)));
    let mut items = lane_items(tick);
    items.extend([
        PItem { head: true, ..PItem::new(format!("{} at {b}:{st:02}:{t:02}", m.name), Cmd::Nothing) },
        PItem::new("Delete", Cmd::DeleteMarker(i)),
        PItem::new("Rename...", Cmd::RenameMarker(i)),
        PItem::sep(),
        PItem::new("Move content left", Cmd::MoveContent(i, false)),
        PItem::new("Move content right", Cmd::MoveContent(i, true)),
        PItem::head("Action"),
    ]);
    items.extend(MARKER_ACTIONS.iter().map(|&(l, k)| PItem::new(l, Cmd::MarkerAction(i, k)).mark(Mark::Radio(m.kind == k))));
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// An audio clip (not a collapsed group's strip): the clips with fades and gain.
pub fn is_audio_clip(s: &crate::session::Session, g: &PGeom, c: &Clip) -> bool {
    source_kind(s, c.source) == PickKind::Audio && matches!(c.source, ClipSource::Channel(_)) && !g.rows.strip(c.track)
}

/// Pixels of `ms` milliseconds of an audio clip's fades: the song's time at the tempo, as the engine plays them
/// (spec: audio/audio-clips.md "Fades and clip gain"), whatever the channel's pitch or stretch.
pub fn ms_px(s: &crate::session::Session, g: &PGeom, ms: f32) -> f32 {
    (f64::from(ms) / fade_ms_per_tick(s)) as f32 * g.ppt
}

/// Where an audio clip's fades end on screen: (fade-in end x, fade-out start x). The fades the record holds, bits or
/// not: automatic crossfades keep them in step with the clips (`follow_crossfades`), and with the switch off every
/// stored fade plays.
pub fn fade_xs(s: &crate::session::Session, g: &PGeom, c: &Clip) -> (f32, f32) {
    let body = g.body(c);
    let fin = c.stored_fade_in().map_or(0.0, |f| ms_px(s, g, f.0)).min(body.w);
    let fout = c.stored_fade_out().map_or(0.0, |f| ms_px(s, g, f.0)).min(body.w);
    (snap(f64::from(body.x) + f64::from(fin)), snap(f64::from(body.right()) - f64::from(fout)))
}

/// The crossfade audio clip `b` makes with an earlier clip, when there is one to draw: the switch is on, both edges
/// belong to it and each is the other's longest overlap (`os_model::crossfade::partner_before`), neither clip is muted.
pub fn crossfade(s: &crate::session::Session, g: &PGeom, b: usize) -> Option<Xfade> {
    let all = clips(s);
    let c = all.get(b).filter(|c| !c.muted && is_audio_clip(s, g, c))?;
    let a = os_model::crossfade::partner_before(&s.project, all, b).filter(|&a| !all[a].muted)?;
    let (_, t_in) = c.stored_fade_in()?;
    let t_out = all[a].fade_out_tension();
    Some(Xfade { a, b, x0: g.body(c).x, x1: fade_xs(s, g, c).0, t_in, t_out })
}

/// The window menu's CPU entries, ticked from the plugin's switches; greyed (with the defaults' ticks) for a channel
/// hosting no plugin, as in the original.
pub fn fill_cpu(s: &crate::session::Session, key: usize, menu: &mut Popup) {
    let Some(c) = plugin_cpu(s, key) else { return };
    for it in menu.items.iter_mut() {
        let (on, smart) = match &*it.label {
            "Allow threaded processing" => (c.threaded, false),
            "Auto-bypass when silent" => (c.smart_disable, true),
            _ => continue,
        };
        it.cmd = Cmd::PluginCpu(key, smart);
        it.enabled = true;
        it.mark = Mark::Check(on);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        app
    }

    #[test]
    fn automatic_crossfades_follow_the_active_recording_take() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-take-crossfade-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(true);
        for (i, (name, position, level)) in [("Earlier", 0, 0.2), ("Alternate", 96, 0.6), ("Active", 192, 0.8)].into_iter().enumerate() {
            let path = dir.join(format!("{name}.wav"));
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &vec![level; 2 * RATE as usize]).unwrap();
            let index = add_audio_clip(&mut app.state, path.to_str().unwrap(), 0, position).unwrap();
            let clip = &mut arr_mut(&mut app.state.session).clips[index];
            assert_eq!(clip.length, 192);
            if i > 0 {
                clip.recording = Some(os_model::RecordingTake { group: 11, lane: (3 - i) as u32 });
                clip.muted = i == 1;
            }
        }
        crate::control_ui::settle_ids(&mut app.state);
        follow_audio(&mut app.state.session);
        let play = |project: &os_model::Project| {
            let mut engine = os_engine::Engine::new(project, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 384);
            engine.render_all(512)
        };
        let render = |app: &App| play(&crate::rack::play_project(&app.state));
        let assert_level = |samples: &[f32], tick: usize, expected: f32| {
            let left = samples[2 * 250 * tick];
            assert!((left - expected).abs() < 1e-5, "tick {tick}: heard {left}, expected {expected}");
        };
        let before = render(&app);
        assert_level(&before, 48, 0.2);
        assert_level(&before, 144, 0.2);
        assert_level(&before, 240, 0.8);
        let before_clips = clips(&app.state.session).to_vec();
        assert!(before_clips[0].stored_fade_out().is_none() && before_clips[2].stored_fade_in().is_none());

        let mut ordinary = crate::rack::play_project(&app.state);
        ordinary.arrangement_mut().unwrap().clips[1].recording = None;
        assert_level(&play(&ordinary), 144, 0.1);
        let mut manual = crate::rack::play_project(&app.state);
        manual.arrangement_mut().unwrap().clips[0].set_fade_out(Some((500.0, 0.0)));
        assert_level(&play(&manual), 144, 0.1);

        let steps = app.state.session.history.done();
        let menu = clip_menu(&app.state, 1, 0.0, 0.0);
        let takes = menu.items.iter().find(|item| item.label == "Recording takes").unwrap();
        run(&mut app, takes.children.iter().find(|item| item.label == "Take 2").unwrap().cmd.clone());
        follow_audio(&mut app.state.session);
        let switched = render(&app);
        assert_level(&switched, 48, 0.2);
        assert_level(&switched, 96, 0.2);
        assert_level(&switched, 144, 0.4);
        assert_level(&switched, 192, 0.6);
        assert_level(&switched, 240, 0.6);
        let current = clips(&app.state.session);
        assert_eq!(current[0].stored_fade_out(), Some((500.0, 0.0)));
        assert_eq!(current[1].stored_fade_in(), Some((500.0, 0.0)));
        assert!(current[1].stored_fade_out().is_none());
        let grid = PGeom::new(&app.state, Rect::new(0.0, 0.0, 800.0, 400.0));
        let cross = crossfade(&app.state.session, &grid, 1).unwrap();
        assert_eq!((cross.a, cross.b), (0, 1));
        assert!(crossfade(&app.state.session, &grid, 2).is_none());
        assert_eq!(app.state.session.history.done(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Choose recording take"));
        follow_audio(&mut app.state.session);
        assert_eq!(clips(&app.state.session), before_clips);
        assert_eq!(render(&app), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Choose recording take"));

        let file = dir.join("Crossfading takes.lemon");
        crate::project_io::save(&mut app.state.session, &file).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &file).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(render(&reopened), switched);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn choosing_a_recording_take_keeps_the_active_audio_when_its_row_is_muted() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-muted-choose-take-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        for (row, pcm) in [(0, 0.2), (1, 0.6)] {
            let path = dir.join(format!("Take {row}.wav"));
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &vec![pcm; 2 * RATE as usize]).unwrap();
            let index = add_audio_clip(&mut app.state, path.to_str().unwrap(), row, 0).unwrap();
            let clip = &mut arr_mut(&mut app.state.session).clips[index];
            clip.recording = Some(os_model::RecordingTake { group: 1, lane: u32::from(row) + 1 });
            clip.muted = row == 1;
        }
        crate::control_ui::settle_ids(&mut app.state);
        let play = |app: &App| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state),
                &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 96);
            engine.render_all(512)
        };
        let item = |app: &App| {
            let menu = clip_menu(&app.state, 0, 0.0, 0.0);
            menu.items.into_iter().find(|item| item.label == "Recording takes").unwrap().children
                .into_iter().find(|item| item.label == "Take 2").unwrap()
        };

        run(&mut app, Cmd::TrackMute(1));
        let before = play(&app);
        assert!((before[24_000] - 0.2).abs() < 1e-5);
        let before_steps = app.state.session.history.done();
        let disabled = item(&app);
        run(&mut app, disabled.cmd);
        let after = play(&app);
        assert!((after[24_000] - 0.2).abs() < 1e-5, "unavailable alternate replaced audio with {}", after[24_000]);
        assert_eq!(app.state.session.history.done(), before_steps);
        assert!(!disabled.enabled);

        run(&mut app, Cmd::TrackMute(1));
        let available = item(&app);
        assert!(available.enabled);
        run(&mut app, available.cmd);
        let alternate = play(&app);
        assert!((alternate[24_000] - 0.6).abs() < 1e-5);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Choose recording take"));
        assert_eq!(play(&app), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Choose recording take"));
        let project = dir.join("Takes.lemon");
        crate::project_io::save(&mut app.state.session, &project).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &project).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(play(&reopened), alternate);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn choosing_a_missing_recording_take_keeps_playback_until_it_is_relinked() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-take-relink-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Takes.lemon");
        let source = dir.join("Alternate recording.wav");
        let recovered = dir.join("Recovered audio.wav");
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        let take = os_model::RecordingTake { group: 1, lane: 2 };
        for (row, file, pcm) in [(0, dir.join("Active recording.wav"), 0.2), (1, source.clone(), 0.6)] {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&file).unwrap(), RATE, &vec![pcm; RATE as usize]).unwrap();
            let i = add_audio_clip(&mut app.state, file.to_str().unwrap(), row, 0).unwrap();
            let clip = &mut arr_mut(&mut app.state.session).clips[i];
            clip.recording = Some(os_model::RecordingTake { group: 1, lane: u32::from(row) + 1 });
            clip.muted = row != 0;
        }
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        std::fs::rename(&source, &recovered).unwrap();
        let reopen = || {
            let mut app = self::app();
            crate::project_io::open_headless(&mut app.state.session, &path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while app.state.session.loading.is_some() && std::time::Instant::now() < deadline {
                crate::project_io::host_tick(&mut app.state.session);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(app.state.session.loading.is_none());
            app
        };
        let mut app = reopen();
        let play = |app: &App| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state),
                &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 96);
            engine.render_all(512)
        };
        let choice = |app: &App| {
            clip_menu(&app.state, 0, 0.0, 0.0).items.into_iter()
                .find(|item| item.label == "Recording takes").unwrap().children.into_iter()
                .find(|item| item.cmd == Cmd::ClipRecordingTake(take)).unwrap().cmd
        };
        let before = play(&app);
        assert!((before[24_000] - 0.2).abs() < 1e-5);
        let history = app.state.session.history.done();
        let pick = choice(&app);
        let message = run(&mut app, pick);
        let after = play(&app);
        assert!((after[24_000] - 0.2).abs() < 1e-5, "the missing lane changed the active audio to {}", after[24_000]);
        assert_eq!(after, before);
        assert!(message.is_some_and(|message| message.contains("recording sample is unavailable")));
        assert_eq!(app.state.session.history.done(), history);

        let missing = crate::missing_ui::missing_samples(&app.state);
        assert_eq!(missing.len(), 1);
        let channel = app.state.session.project.channels[missing[0].0].id.0;
        crate::control_ui::command(&mut app.state, "Relink missing samples", None,
            vec![Command::RelinkSample { channel, path: recovered.to_str().unwrap().to_string() }]).unwrap();
        app.host(crate::control::host::sample_loads);
        let pick = choice(&app);
        assert_eq!(run(&mut app, pick).as_deref(), Some("Active recording take 2"));
        let recovered_audio = play(&app);
        assert!((recovered_audio[24_000] - 0.6).abs() < 1e-5);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Choose recording take"));
        assert_eq!(play(&app), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Choose recording take"));
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        assert_eq!(play(&reopen()), recovered_audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mute_tool_promotes_recording_take_fragments_as_one_edit() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-mute-tool-take-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.playlist_bar_w = 384.0;
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        for (n, (row, position, length, pcm)) in [(0, 0, 192, 0.2), (1, 48, 48, 0.6), (1, 120, 24, 0.4)].into_iter().enumerate() {
            let path = dir.join(format!("Take {n}.wav"));
            let frames = length as usize * 250;
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &vec![pcm; 2 * frames]).unwrap();
            let i = add_audio_clip(&mut app.state, path.to_str().unwrap(), row, position).unwrap();
            assert!(preserve_timeline_length(&mut app.state.session, i, length));
            let clip = &mut arr_mut(&mut app.state.session).clips[i];
            clip.recording = Some(os_model::RecordingTake { group: 1, lane: u32::from(row) + 1 });
            clip.muted = row == 1;
        }
        crate::control_ui::settle_ids(&mut app.state);
        let play = |app: &App| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state),
                &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 192);
            engine.render_all(512)
        };
        let before_audio = play(&app);
        let before = clips(&app.state.session).to_vec();
        let undo_steps = app.state.session.history.done();
        run(&mut app, Cmd::Tool(PlTool::Mute));
        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let geom = PGeom::new(&app.state, grid);
        let center = |clip| {
            let r = geom.clip_rect(clip);
            (r.x + r.w * 0.5, r.y + r.h * 0.68)
        };
        let (first, second) = (center(&before[1]), center(&before[2]));
        app.mouse = first;
        press_grid(&mut app, grid, false);
        let Drag::Pl(drag @ PlDrag::Mute { on: false }) = app.drag.take().unwrap() else { panic!("an unmute gesture") };
        app.mouse = second;
        drag_move(&mut app, drag.clone(), grid);
        drag_end(&mut app, drag, grid);

        let promoted = play(&app);
        for (tick, expected) in [(24, 0.2), (72, 0.6), (108, 0.2), (132, 0.4), (168, 0.2)] {
            let actual = promoted[2 * 250 * tick];
            assert!((actual - expected).abs() < 1e-5, "tick {tick}: expected {expected}, heard {actual}");
        }
        assert_eq!(app.state.session.history.done(), undo_steps + 1);
        let comp = clips(&app.state.session).to_vec();
        assert!(comp.iter().all(|clip| clip.timeline_length == Some(clip.length)));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(play(&app), before_audio);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session), comp);
        let project = dir.join("Promoted takes.lemon");
        crate::project_io::save(&mut app.state.session, &project).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &project).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(play(&reopened), promoted);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn merge_keeps_an_independent_slice_outside_the_recording_take() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-merge-independent-take-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.playlist_bar_w = 384.0;
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let mut sources = Vec::new();
        for (row, length, pcm) in [(0, 192, 0.2), (1, 96, 0.6)] {
            let path = dir.join(format!("Take {row}.wav"));
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &vec![pcm; 2 * length as usize * 250]).unwrap();
            let i = add_audio_clip(&mut app.state, path.to_str().unwrap(), row, 0).unwrap();
            assert!(preserve_timeline_length(&mut app.state.session, i, length));
            let clip = &mut arr_mut(&mut app.state.session).clips[i];
            clip.recording = Some(os_model::RecordingTake { group: 1, lane: u32::from(row) + 1 });
            clip.muted = row == 1;
            sources.push(clip.source);
        }
        crate::control_ui::settle_ids(&mut app.state);
        app.state.playlist.snap = EditorSnap::Grid(Snap::Beat);
        app.state.playlist.sel = vec![0];
        assert_eq!(run(&mut app, Cmd::ChopClips(Some(0))).as_deref(), Some("Chopped at 1 grid lines"));
        let find = |app: &App, tick, source| clips(&app.state.session).iter()
            .position(|clip| clip.source == source && clip.position == tick).unwrap();
        let original_right = find(&app, 96, sources[0]);
        app.state.playlist.sel = vec![original_right];
        app.state.playlist.range = Some((96, 192));
        run(&mut app, Cmd::Duplicate);
        app.state.playlist.range = None;
        run(&mut app, Cmd::ClipDelete(original_right));
        let copy = find(&app, 192, sources[0]);
        assert!(clips(&app.state.session)[copy].recording.is_none(), "the copied single lane is independent");

        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let geom = PGeom::new(&app.state, grid);
        let body = geom.clip_rect(&clips(&app.state.session)[copy]);
        app.alt = true;
        app.mouse = (body.x + body.w * 0.5, body.y + body.h * 0.68);
        press_grid(&mut app, grid, false);
        let Drag::Pl(drag @ PlDrag::Move { .. }) = app.drag.take().unwrap() else { panic!("move independent clip") };
        app.mouse.0 -= geom.x_of(96.0) - geom.x_of(0.0);
        drag_move(&mut app, drag.clone(), grid);
        drag_end(&mut app, drag, grid);
        app.alt = false;
        let copy = find(&app, 96, sources[0]);
        let take = find(&app, 0, sources[0]);
        let before = clips(&app.state.session).to_vec();
        assert_eq!(before[take].window.unwrap().1, before[copy].window.unwrap().0);
        let play = |app: &App| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state),
                &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 192);
            engine.render_all(512)
        };
        let baseline = play(&app);
        let steps = app.state.session.history.done();
        app.state.playlist.sel = vec![take, copy];
        let merge = run(&mut app, Cmd::MergeClips);
        let lane = os_model::RecordingTake { group: 1, lane: 2 };
        assert_eq!(run(&mut app, Cmd::ClipRecordingTake(lane)).as_deref(), Some("Active recording take 2"));
        let alternate = play(&app);
        assert!((alternate[24_000] - 0.6).abs() < 1e-5);
        assert!((alternate[72_000] - 0.2).abs() < 1e-5, "the independent slice changed to {} after choosing a take", alternate[72_000]);
        assert!(merge.unwrap().contains("different recording takes"));
        assert_eq!(app.state.session.history.done(), steps + 1, "only the take choice edited the project");
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Choose recording take"));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(play(&app), baseline);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Choose recording take"));
        let project = dir.join("Independent clip.lemon");
        crate::project_io::save(&mut app.state.session, &project).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &project).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(play(&reopened), alternate);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicated_recording_takes_switch_independently_and_reopen() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-duplicate-takes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        for (i, level) in [0.1f32, 0.5].into_iter().enumerate() {
            let path = dir.join(format!("Take {}.wav", i + 1));
            let wav = (0..RATE / 2).flat_map(|frame| [level + frame as f32 / 1_000_000.0; 2]).collect::<Vec<_>>();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &wav).unwrap();
            let index = add_audio_clip(&mut app.state, path.to_str().unwrap(), i as u16, 0).unwrap();
            assert!(preserve_timeline_length(&mut app.state.session, index, 96));
            let clip = &mut arr_mut(&mut app.state.session).clips[index];
            clip.recording = Some(os_model::RecordingTake { group: 12, lane: i as u32 + 1 });
            clip.muted = i == 1;
        }
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session).to_vec();
        let first_step = app.state.session.history.done();
        app.state.playlist.sel = vec![0, 1];
        assert!(key(&mut app, &crate::keys::Key::Character("b".into()), true, false));
        let duplicated = clips(&app.state.session).to_vec();
        assert_eq!(duplicated.len(), 4);
        assert_eq!(app.state.session.history.done(), first_step + 1);
        assert_eq!(&duplicated[..2], before.as_slice());
        assert_eq!(app.state.playlist.sel, [2, 3]);
        let relocated = &duplicated[2..];
        assert!(relocated.iter().all(|clip| clip.position == 384 && clip.timeline_length == Some(96)));

        let render = |app: &App| {
            let project = crate::rack::play_project(&app.state);
            let mut engine = os_engine::Engine::new(&project, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 864);
            engine.render_all(512)
        };
        let sample = |audio: &[f32], tick: usize| audio[tick * 250 * 2];
        let before_switch = render(&app);
        assert!((sample(&before_switch, 48) - 0.112).abs() < 1e-5);
        assert_eq!(sample(&before_switch, 48), sample(&before_switch, 432));
        let popup = clip_menu(&app.state, 3, 0.0, 0.0);
        run(&mut app, popup.items.iter().find(|item| item.cmd == Cmd::ClipMute(3)).unwrap().cmd.clone());
        let promoted = sample(&render(&app), 432);
        assert!((promoted - 0.512).abs() < 1e-5, "unmuting the copied alternate must replace the active take, heard {promoted}");
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Comp recording take"));
        assert_eq!(clips(&app.state.session), duplicated);

        let popup = clip_menu(&app.state, 3, 0.0, 0.0);
        let takes = popup.items.iter().find(|item| item.label == "Recording takes").expect("duplicated lanes retain their take chooser");
        let choice = takes.children.iter().find(|item| item.label == "Take 2").unwrap().cmd.clone();
        let group = relocated[0].recording.unwrap().group;
        assert_ne!(group, before[0].recording.unwrap().group);
        assert_eq!(relocated[1].recording, Some(os_model::RecordingTake { group, lane: 2 }));
        run(&mut app, choice);
        let switched = render(&app);
        assert_eq!(sample(&switched, 48), sample(&before_switch, 48));
        assert!((sample(&switched, 432) - 0.512).abs() < 1e-5);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Choose recording take"));
        assert_eq!(render(&app), before_switch);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session), duplicated);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Choose recording take"));
        assert_eq!(render(&app), switched);

        app.state.playlist.sel = vec![1];
        run(&mut app, Cmd::Copy);
        app.state.session.song_pos = 768;
        run(&mut app, Cmd::Paste);
        let pasted = clips(&app.state.session);
        assert_eq!(pasted.len(), 5);
        assert_eq!((pasted[4].position, pasted[4].recording, pasted[4].timeline_length), (768, None, Some(96)));
        assert!(pasted[4].muted, "an isolated copy keeps its mute state");
        assert_eq!(sample(&render(&app), 816), 0.0);
        run(&mut app, Cmd::ClipMute(4));
        let expected = clips(&app.state.session).to_vec();
        let audio = render(&app);
        assert_eq!(sample(&audio, 816), sample(&switched, 432));
        assert_eq!(sample(&audio, 48), sample(&switched, 48));
        assert_eq!(sample(&audio, 432), sample(&switched, 432));

        let path = dir.join("Repeated takes.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        let shape = |c: &Clip| (c.id.0, c.position, c.length, c.source, c.muted, c.window, c.recording, c.timeline_length);
        let saved = clips(&reopened.state.session);
        assert_eq!(saved.len(), expected.len());
        for clip in &expected {
            assert!(saved.iter().any(|other| shape(other) == shape(clip)));
        }
        assert_eq!(render(&reopened), audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn merged_arrangement_keeps_its_alternate_takes_independent() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-arrangement-take-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        for (i, level) in [0.1f32, 0.5].into_iter().enumerate() {
            let path = dir.join(format!("Take {}.wav", i + 1));
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            let waveform = (0..RATE / 2).flat_map(|frame| [level + frame as f32 / 1_000_000.0; 2]).collect::<Vec<_>>();
            os_engine::wav::write_f32_stereo(&mut file, RATE, &waveform).unwrap();
            std::io::Write::flush(&mut file).unwrap();
            let index = add_audio_clip(&mut app.state, &path.to_string_lossy(), i as u16, 0).unwrap();
            assert!(preserve_timeline_length(&mut app.state.session, index, 96));
            let clip = &mut arr_mut(&mut app.state.session).clips[index];
            clip.recording = Some(os_model::RecordingTake { group: 12, lane: i as u32 + 1 });
            clip.muted = i != 0;
        }
        crate::control_ui::settle_ids(&mut app.state);
        let original_number = app.state.session.project.arrangement().unwrap().number;
        let menu = arrangement_menu(&app.state, 0.0, 0.0);
        run(&mut app, menu.items.iter().find(|item| item.label == "Clone...").unwrap().cmd.clone());
        commit_edit(&mut app.state);
        let alternate_number = app.state.session.project.arrangement().unwrap().number;
        assert_ne!(alternate_number, original_number);
        run(&mut app, Cmd::ShiftTime(2));
        let alternate = app.state.session.project.arrangement().unwrap().clone();
        assert!(alternate.clips.iter().all(|clip| clip.position == 192));

        let menu = arrangement_menu(&app.state, 0.0, 0.0);
        run(&mut app, menu.items.iter().find(|item| item.cmd == Cmd::ArrSelect(original_number)).unwrap().cmd.clone());
        let before = app.state.session.project.arrangement().unwrap().clone();
        let steps = app.state.session.history.done();
        let menu = arrangement_menu(&app.state, 0.0, 0.0);
        let merge = menu.items.iter().find(|item| item.label == "Merge with...").unwrap();
        run(&mut app, merge.children.iter().find(|item| item.cmd == Cmd::ArrMerge(alternate_number)).unwrap().cmd.clone());
        let merged = clips(&app.state.session).to_vec();
        assert_eq!(merged.len(), 4);
        assert_eq!(app.state.session.history.done(), steps + 1);
        let second = merged.iter().position(|c| c.position == 192 && c.recording.unwrap().lane == 2).unwrap();
        let popup = clip_menu(&app.state, second, 0.0, 0.0);
        let takes = popup.items.iter().find(|item| item.label == "Recording takes").unwrap();
        run(&mut app, takes.children.iter().find(|item| item.label == "Take 2").unwrap().cmd.clone());
        assert_eq!(app.state.session.history.done(), steps + 2);

        let play = |state: &State| {
            let p = crate::rack::play_project(state);
            let mut engine = os_engine::Engine::new(&p, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 288);
            engine.render_all(512)
        };
        let after_audio = play(&app.state);
        let old = 48 * 250 * 2;
        let new = 240 * 250 * 2;
        assert!((after_audio[old] - 0.112).abs() < 1e-5, "the original arrangement section still plays Take 1: {}", after_audio[old]);
        assert!((after_audio[new] - 0.512).abs() < 1e-5);
        let after = clips(&app.state.session).to_vec();
        assert_ne!(after[second].recording.unwrap().group, before.clips[0].recording.unwrap().group);
        assert_eq!(app.state.session.project.arrangements.iter().find(|a| a.number == alternate_number), Some(&alternate));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Choose recording take"));
        assert_eq!(clips(&app.state.session), merged);
        assert!((play(&app.state)[new] - 0.112).abs() < 1e-5);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session), before.clips);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Choose recording take"));
        assert_eq!(clips(&app.state.session), after);

        let path = dir.join("Merged arrangements.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(reopened.state.session.project.arrangement().unwrap().number, original_number);
        let fields = |c: &Clip| (c.position, c.track, c.source, c.muted, c.timeline_length, c.recording, c.id.0);
        let saved = clips(&reopened.state.session);
        assert_eq!(saved.len(), after.len());
        for clip in &after {
            assert!(saved.iter().any(|other| fields(other) == fields(clip)));
        }
        assert_eq!(play(&reopened.state), after_audio);
        let menu = arrangement_menu(&reopened.state, 0.0, 0.0);
        run(&mut reopened, menu.items.iter().find(|item| item.cmd == Cmd::ArrSelect(alternate_number)).unwrap().cmd.clone());
        let source_audio = play(&reopened.state);
        assert_eq!(source_audio[old], 0.0);
        assert!((source_audio[new] - 0.112).abs() < 1e-5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recording_take_comps_only_the_covered_selection_and_reopens() {
        use os_model::RecordingTake;
        let mut studio = app();
        let dir = std::env::temp_dir().join(format!("lemon-take-comp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rate = 48_000;
        let wav = |name: &str, f: &dyn Fn(u32) -> f32| {
            let path = dir.join(name);
            let audio: Vec<_> = (0..rate).flat_map(|frame| [f(frame); 2]).collect();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), rate, &audio).unwrap();
            path
        };
        let first = wav("Take 1.wav", &|_| 0.2);
        let second = wav("Take 2.wav", &|frame| 0.4 + frame as f32 / 120_000.0);
        studio.state.set_tempo(120.0);
        studio.state.playlist_bar_w = 384.0;
        let old = add_audio_clip(&mut studio.state, &first.to_string_lossy(), 0, 0).unwrap();
        let take = add_audio_clip(&mut studio.state, &second.to_string_lossy(), 1, 24).unwrap();
        {
            let project = studio.state.session.project.get_mut();
            project.auto_crossfades = Some(false);
            let clips = &mut project.arrangement_mut().unwrap().clips;
            let active = &mut clips[old];
            active.recording = Some(RecordingTake { group: 1, lane: 1 });
            active.length = 192;
            active.timeline_length = Some(192);
            active.set_fade_in(Some((40.0, 0.5)));
            active.set_fade_out(Some((80.0, -0.75)));
            let alternate = &mut clips[take];
            alternate.recording = Some(RecordingTake { group: 1, lane: 2 });
            alternate.muted = true;
            alternate.length = 132;
            alternate.timeline_length = Some(132);
            alternate.window = Some((125.0, 812.5));
            alternate.set_fade_in(Some((20.0, 0.25)));
            alternate.set_fade_out(Some((20.0, -0.25)));
        }
        run(&mut studio, Cmd::SetClipHandle(take, Handle::Gain, -4.0));
        let render = |state: &State| {
            let mut engine = os_engine::Engine::with_instruments(
                &crate::rack::play_project(state),
                &mut os_engine::SampleLibrary::default(),
                rate,
                os_engine::PlayMode::Song,
                &[],
            );
            engine.render_all(512).into_iter().step_by(2).collect::<Vec<_>>()
        };
        let before = clips(&studio.state.session).to_vec();
        let old_audio = render(&studio.state);
        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let g = PGeom::new(&studio.state, grid);
        let (start, end) = (g.x_of(48.0), g.x_of(168.0));
        let title = g.clip_rect(&before[take]);
        studio.mouse = (title.x + 6.0, title.y + 4.0);
        press_grid(&mut studio, grid, false);
        let promote = |state: &State| {
            state.playlist.popup.as_ref().unwrap().items.iter()
                .find(|item| item.label == "Use take in time selection").unwrap().clone()
        };
        assert!(!promote(&studio.state).enabled);
        studio.alt = true;
        studio.mouse = (start, grid.y - 6.0);
        press_ruler(&mut studio, grid, true);
        let Drag::Pl(drag) = studio.drag.take().unwrap() else { panic!("ruler time selection") };
        studio.mouse.0 = end;
        drag_move(&mut studio, drag.clone(), grid);
        drag_end(&mut studio, drag, grid);
        assert_eq!(studio.state.playlist.range, Some((48, 168)));
        studio.alt = false;
        studio.mouse = (title.x + 6.0, title.y + 4.0);
        press_grid(&mut studio, grid, false);
        let promote = promote(&studio.state);
        assert!(promote.enabled);
        let choice = promote.cmd;
        assert!(run(&mut studio, choice.clone()).unwrap().contains("promoted"));
        let after = clips(&studio.state.session).to_vec();
        assert_eq!(after.len(), 5);
        assert_eq!((after[old].id.0, after[take].id.0), (before[old].id.0, before[take].id.0));
        let audible_at = |tick| after.iter().find(|c| !c.muted && c.position <= tick && tick < c.end()).unwrap();
        let (left, comp, right) = (audible_at(0), audible_at(48), audible_at(156));
        assert_eq!((left.position, comp.position, right.position), (0, 48, 156));
        assert_eq!((left.length, comp.length, right.length), (48, 108, 36));
        assert_eq!([left.window, comp.window, right.window], [Some((0.0, 250.0)), Some((250.0, 812.5)), Some((812.5, 1000.0))]);
        let comp_gain = comp.gain();
        assert_eq!(comp_gain, before[take].gain());
        assert_eq!(left.fade_in(), before[old].fade_in());
        assert_eq!(right.fade_out(), before[old].fade_out());
        assert_eq!(comp.fade_in(), None);
        assert_eq!(comp.fade_out(), before[take].fade_out());
        let s = &mut studio.state.session;
        s.set_tempo(60.0);
        let fits = audio_fits(s).unwrap();
        assert_eq!(fits.values().flatten().map(|fit| fit.ticks).collect::<Vec<_>>(), [96.0, 96.0]);
        s.set_tempo(120.0);
        let mut fitted = s.project.arrangements.clone();
        assert!(!fit_clips(&mut fitted, &fits), "measured pieces keep their musical span when audio fits are rebuilt");
        let comp_audio = render(&studio.state);
        assert!((comp_audio[12064] - (0.4 + 12064.0 / 120000.0) * comp_gain).abs() < 0.003);
        assert!((comp_audio[24000] - 0.6 * comp_gain).abs() < 0.003);
        for &frame in &[400, 11_000, 39_200, 46_000] {
            assert!((comp_audio[frame] - old_audio[frame]).abs() < 1e-4, "frame {frame}");
        }

        // Repeating the command on the original left fragment has no selected overlap and adds no undo step.
        assert!(run(&mut studio, choice).is_none());
        assert_eq!(crate::history_ui::undo(&mut studio.state).as_deref(), Some("Comp recording take"));
        assert_eq!(clips(&studio.state.session), before);
        assert_eq!(crate::history_ui::redo(&mut studio.state).as_deref(), Some("Comp recording take"));
        assert_eq!(clips(&studio.state.session), after);
        let path = dir.join("Comp.lemon");
        crate::project_io::save(&mut studio.state.session, &path).0.unwrap();
        let mut reopened = app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        let mut after_by_id = after;
        after_by_id.sort_by_key(|c| c.id.0);
        let mut reopened_by_id = clips(&reopened.state.session).to_vec();
        reopened_by_id.sort_by_key(|c| c.id.0);
        let fields = |c: &Clip| (c.id.0, c.position, c.length, c.muted, c.recording, c.timeline_length, c.window, c.fade_in(), c.fade_out(), c.gain());
        assert_eq!(after_by_id.iter().map(fields).collect::<Vec<_>>(), reopened_by_id.iter().map(fields).collect::<Vec<_>>());
        assert_eq!(render(&reopened.state), comp_audio);
        let muted_piece = clips(&reopened.state.session).iter().position(|c| c.id.0 == before[take].id.0).unwrap();
        run(&mut reopened, Cmd::ClipMute(muted_piece));
        let twice = render(&reopened.state);
        assert!((twice[9000] - (0.4 + 9000.0 / 120000.0) * comp_gain).abs() < 0.003);
        assert_eq!(twice[39064], comp_audio[39064], "unmuting a fragment preserves the rest of the comp");
        assert_eq!(crate::history_ui::undo(&mut reopened.state).as_deref(), Some("Comp recording take"));
        assert_eq!(render(&reopened.state), comp_audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unique_sample_keeps_the_live_mixer_and_bakes_main_pitch_once() {
        let mut app = app();
        let dir = std::env::temp_dir().join(format!("lemon-unique-sample-mix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Tone.wav");
        let rate = 44_100;
        let audio: Vec<f32> = (0..2 * rate).flat_map(|i| {
            let wave = (std::f64::consts::TAU * 440.0 * f64::from(i) / f64::from(rate)).sin() as f32;
            [0.35 * wave; 2]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&source).unwrap(), rate, &audio).unwrap();
        app.state.session.path = Some(dir.join("Song.lemon"));
        app.state.set_tempo(120.0);
        let project = app.state.session.project.get_mut();
        project.main_pitch = Some(1200);
        project.mixer[0].volume = Some(0.65);
        project.mixer[1].volume = Some(0.6);
        let i = add_audio_clip_in(&mut app.state, &source.to_string_lossy(), 0, 0, Some(1)).unwrap();
        clip_ids(&mut app.state);
        let original = clips(&app.state.session)[i];
        let play = |app: &App| {
            let project = crate::rack::play_project(&app.state);
            os_engine::Engine::new(&project, &mut os_engine::SampleLibrary::default(), rate, os_engine::PlayMode::Song).render_all(512)
        };
        let before = play(&app);
        assert!(before.iter().any(|v| v.abs() > 0.02));

        let message = run(&mut app, Cmd::ClipUniqueSample(i)).unwrap();
        assert!(message.starts_with("Made unique as sample"), "{message}");
        let changed = clips(&app.state.session)[i];
        assert_eq!((changed.id.0, changed.position, changed.length), (original.id.0, original.position, original.length));
        let ClipSource::Channel(channel) = changed.source else { panic!("new sample channel") };
        assert_eq!(app.state.session.project.channel(channel).unwrap().mixer_track, 1);
        let after = play(&app);
        assert_eq!(after.len(), before.len());
        let diff = after.iter().zip(&before).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(diff < 1e-4, "baking the source changed the live output by {diff}");

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Make unique as sample"));
        assert_eq!(clips(&app.state.session), [original]);
        assert_eq!(play(&app), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn make_unique_sample_preserves_a_take_through_tempo_automation() {
        const RATE: u32 = 44_100;
        const START: u32 = 96;
        const LENGTH: u32 = 192;
        let root = std::env::temp_dir().join(format!("lemon-unique-measured-take-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("Take.wav");
        let pcm: Vec<_> = (0..3 * RATE).flat_map(|frame| [0.05 + frame as f32 / 500_000.0; 2]).collect();
        let mut file = std::io::BufWriter::new(std::fs::File::create(&source).unwrap());
        os_engine::wav::write_f32_stereo(&mut file, RATE, &pcm).unwrap();
        std::io::Write::flush(&mut file).unwrap();
        let mut app = app();
        let project_file = root.join("Measured take.lemon");
        app.state.session.path = Some(project_file.clone());
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let index = add_audio_clip(&mut app.state, &source.to_string_lossy(), 0, START).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, index, LENGTH));
        let source_clip = &mut arr_mut(&mut app.state.session).clips[index];
        source_clip.recording = Some(os_model::RecordingTake { group: 9, lane: 2 });
        source_clip.window = Some((100.0, 2100.0));
        let tempo = tempo_value(60.0);
        let row = automation_channel(&mut app.state, target::TEMPO, "Slow section", vec![AutoPoint::new(0.0, tempo), AutoPoint::new(4.0, tempo)]);
        let ch = app.state.session.project.channels[row].index;
        arr_mut(&mut app.state.session).clips.push(Clip::new(0, 384, 1, ClipSource::Channel(ch)));
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session).to_vec();
        let steps = app.state.session.history.done();
        let play = |state: &State| {
            let p = crate::rack::play_project(state);
            let mut engine = os_engine::Engine::new(&p, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 384);
            engine.render_all(512)
        };
        let original = play(&app.state);
        let late = 2 * (3 * RATE - RATE / 4) as usize;
        assert!(original[late] > 0.15, "the original plays beyond one nominal second");
        let menu = clip_menu(&app.state, index, 0.0, 0.0);
        let cmd = menu.items.iter().find(|item| item.label == "Make unique as sample").unwrap().cmd.clone();
        assert!(run(&mut app, cmd).unwrap().starts_with("Made unique as sample"));
        let after = clips(&app.state.session).to_vec();
        let rendered = play(&app.state);
        assert!((rendered[late] - original[late]).abs() <= f32::EPSILON, "late sample must survive baking");
        assert_eq!(rendered.len(), original.len());
        let max_error = rendered.iter().zip(&original).map(|(baked, original)| (baked - original).abs()).fold(0.0f32, f32::max);
        assert!(max_error <= f32::EPSILON, "baked audio differs from the original by {max_error}");
        let baked = after[index];
        assert_eq!((baked.id.0, baked.position, baked.length, baked.timeline_length, baked.recording, baked.window),
            (before[index].id.0, START, LENGTH, Some(LENGTH), before[index].recording, None));
        assert_ne!(baked.source, before[index].source);
        assert_eq!(after[1], before[1]);
        assert_eq!(app.state.session.history.done(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Make unique as sample"));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(play(&app.state), original);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Make unique as sample"));
        assert_eq!(clips(&app.state.session), after);
        crate::project_io::save(&mut app.state.session, &project_file).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &project_file).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        let found = clips(&reopened.state.session).iter().find(|clip| clip.id.0 == baked.id.0).unwrap();
        assert_eq!((found.position, found.length, found.timeline_length, found.recording, found.window),
            (START, LENGTH, Some(LENGTH), baked.recording, None));
        assert_eq!(play(&reopened.state), rendered);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn playlist_space_and_track_keys_leave_pattern_shortcuts_available() {
        use crate::app::Win;
        use crate::keys::{Key, NamedKey};

        let mut app = app();
        app.state.z = vec![Win::Playlist];
        arr_mut(&mut app.state.session).clips.push(Clip::new(384, 384, 2, ClipSource::Pattern(1)));
        app.state.playlist.sel = vec![0];

        app.key_on(None, &Key::Named(NamedKey::Insert), true, false);
        assert_eq!(clips(&app.state.session)[0].position, 768);
        assert_eq!(clips(&app.state.session)[0].source, ClipSource::Pattern(1));
        app.shift = true;
        app.key_on(None, &Key::Named(NamedKey::ArrowDown), false, false);
        assert_eq!(clips(&app.state.session)[0].track, 3);

        // The same physical keys have separate, advertised Pattern commands with both modifiers held.
        for named in [NamedKey::Insert, NamedKey::Delete, NamedKey::ArrowUp, NamedKey::ArrowDown] {
            assert!(!key(&mut app, &Key::Named(named), true, false), "Ctrl+Shift+{named:?}");
        }
        assert!(!key(&mut app, &Key::Character("c".into()), true, true));
        app.key_on(None, &Key::Named(NamedKey::Insert), true, false);
        let after = clips(&app.state.session)[0];
        assert_eq!((after.position, after.track, after.source), (768, 3, ClipSource::Pattern(2)));
    }

    fn write_measured_take(path: &Path, rate: u32) {
        write_measured_take_span(path, rate, 192);
    }

    fn write_measured_take_span(path: &Path, rate: u32, ticks: u32) {
        // The first beat was captured at 120 BPM and the second at 240 BPM. The lmpt chunk records each boundary.
        let frames_at = |tick: u32| tick.min(96) * 250 + tick.saturating_sub(96) * 125;
        let frames = frames_at(ticks);
        let clock_bytes = 12 + 4 * (ticks + 1);
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo_header_with_trailing_bytes(&mut wav, rate, u64::from(frames), 8 + clock_bytes).unwrap();
        for frame in 0..frames {
            let level = 0.10 + frame as f32 / 100_000.0;
            for _ in 0..2 {
                wav.extend_from_slice(&level.to_le_bytes());
            }
        }
        wav.extend_from_slice(b"lmpt");
        for value in [clock_bytes, 1, rate, 96].into_iter().chain((0..=ticks).map(frames_at)) {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn comping_a_reversed_recording_uses_the_capture_clock_backwards() {
        use crate::dialog::DHit;
        use crate::project_forms::FHit;

        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-reversed-take-comp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let take_path = dir.join("Alternate.wav");
        write_measured_take(&take_path, RATE);
        let active_path = dir.join("Active.wav");
        let mut file = std::io::BufWriter::new(std::fs::File::create(&active_path).unwrap());
        os_engine::wav::write_f32_stereo(&mut file, RATE, &vec![0.15; RATE as usize * 2]).unwrap();
        std::io::Write::flush(&mut file).unwrap();
        let mut app = app();
        app.state.set_tempo(240.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let active = add_audio_clip(&mut app.state, &active_path.to_string_lossy(), 0, 0).unwrap();
        let donor = add_audio_clip(&mut app.state, &take_path.to_string_lossy(), 1, 0).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, active, 192));
        assert!(preserve_timeline_length(&mut app.state.session, donor, 144));
        let take = os_model::RecordingTake { group: 7, lane: 2 };
        let arrangement = arr_mut(&mut app.state.session);
        arrangement.clips[active].recording = Some(os_model::RecordingTake { group: take.group, lane: 1 });
        arrangement.clips[donor].recording = Some(take);
        arrangement.clips[donor].muted = true;
        arrangement.clips[donor].window = Some((250.0, 750.0));
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session).to_vec();
        let steps = app.state.session.history.done();
        run(&mut app, Cmd::ClipProperties(donor));
        app.dialog_click(DHit::Form(FHit::Check(0)));
        app.dialog_click(DHit::Form(FHit::Main));
        assert!(app.state.dialogs.is_empty());
        let reversed = clips(&app.state.session).to_vec();
        assert!(clip_playback(&app.state, donor).unwrap().1.reversed);
        assert_eq!((reversed[donor].id.0, reversed[donor].recording), (before[donor].id.0, Some(take)));
        assert_eq!((reversed[donor].window, reversed[donor].timeline_length), (Some((0.0, 500.0)), Some(144)));
        assert_eq!(app.state.session.history.done(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Clip properties"));
        assert_eq!(clips(&app.state.session), before);
        assert!(!clip_playback(&app.state, donor).unwrap().1.reversed);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Clip properties"));
        assert_eq!(clips(&app.state.session), reversed);

        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let geom = PGeom::new(&app.state, grid);
        app.alt = true;
        app.mouse = (geom.x_of(24.0), grid.y - 6.0);
        press_ruler(&mut app, grid, true);
        let Drag::Pl(drag) = app.drag.take().unwrap() else { panic!("ruler time selection") };
        app.mouse.0 = geom.x_of(72.0);
        drag_move(&mut app, drag.clone(), grid);
        drag_end(&mut app, drag, grid);
        app.alt = false;
        assert_eq!(app.state.playlist.range, Some((24, 72)));
        let title = geom.clip_rect(&reversed[donor]);
        app.mouse = (title.x + 6.0, title.y + 4.0);
        press_grid(&mut app, grid, false);
        let promote = app.state.playlist.popup.as_ref().unwrap().items.iter()
            .find(|item| item.label == "Use take in time selection").unwrap().clone();
        assert!(promote.enabled);
        assert!(run(&mut app, promote.cmd).unwrap().contains("promoted"));
        let after = clips(&app.state.session).to_vec();
        let part = after.iter().find(|clip| clip.recording == Some(take) && !clip.muted).unwrap();
        assert_eq!((part.position, part.length, part.window, part.timeline_length),
            (24, 48, Some((62.5, 187.5)), Some(48)));
        assert_eq!(app.state.session.history.done(), steps + 2);
        let play = |state: &State| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(state), &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 192);
            engine.render_all(512)
        };
        let rendered = play(&app.state);
        let sample = |tick: usize| rendered[tick * 125 * 2];
        assert!((sample(23) - 0.15).abs() < 1e-4);
        assert!((sample(24) - 0.42999).abs() < 1e-4, "the comp starts at reversed source frame 32,999");
        assert!((sample(71) - 0.37124).abs() < 1e-4);
        assert!((sample(72) - 0.15).abs() < 1e-4);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Comp recording take"));
        assert_eq!(clips(&app.state.session), reversed);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Comp recording take"));
        assert_eq!(clips(&app.state.session), after);

        let path = dir.join("Reversed comp.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        let fields = |c: &Clip| (c.position, c.length, c.track, c.source, c.muted, c.timeline_length, c.window, c.recording);
        let saved = clips(&reopened.state.session);
        assert_eq!(saved.len(), after.len());
        for clip in &after {
            let reopened_clip = saved.iter().find(|other| other.id.0 == clip.id.0).expect("saved clip ID");
            assert_eq!(fields(reopened_clip), fields(clip));
        }
        assert_eq!(play(&reopened.state), rendered);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn slipping_a_full_take_after_rounding_ppq_keeps_the_captured_audio() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-clocked-slip-retime-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("193 ticks.wav");
        write_measured_take_span(&source, RATE, 193);
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.playlist_bar_w = 384.0;
        let i = add_audio_clip(&mut app.state, source.to_str().unwrap(), 0, 0).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, i, 193));
        arr_mut(&mut app.state.session).clips[i].recording = Some(os_model::RecordingTake { group: 5, lane: 1 });
        crate::control_ui::settle_ids(&mut app.state);
        assert_eq!(run(&mut app, Cmd::Timebase(72)).as_deref(), Some("Timebase: 72 PPQ"));
        let before = clips(&app.state.session)[i];
        assert_eq!((before.length, before.timeline_length, before.window), (145, Some(145), None));
        let play = |app: &App| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state),
                &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 145);
            engine.render_all(512)
        };
        let audio = play(&app);
        let steps = app.state.session.history.done();
        run(&mut app, Cmd::Tool(PlTool::Slip));
        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let geom = PGeom::new(&app.state, grid);
        let r = geom.clip_rect(&before);
        app.alt = true;
        app.mouse = (r.x + r.w * 0.4, r.y + r.h * 0.6);
        press_grid(&mut app, grid, false);
        let Drag::Pl(drag @ PlDrag::Slip { .. }) = app.drag.take().unwrap() else { panic!("Slip tool drag") };
        app.mouse.0 -= geom.x_of(24.0) - geom.x_of(0.0);
        drag_move(&mut app, drag.clone(), grid);
        drag_end(&mut app, drag, grid);
        let heard = play(&app);
        assert!((audio[0] - heard[0]).abs() < 1e-5, "the full recording changed its first sample from {} to {}", audio[0], heard[0]);
        assert_eq!(heard, audio);
        assert_eq!(clips(&app.state.session)[i], before);
        assert_eq!(app.state.session.history.done(), steps, "there is no edit when the window cannot slip");

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Project settings"));
        assert_eq!(clips(&app.state.session)[i].timeline_length, Some(193));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Project settings"));
        assert_eq!(clips(&app.state.session)[i], before);
        let path = dir.join("Slipped take.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(clips(&reopened.state.session)[i].timeline_length, Some(145));
        assert_eq!(play(&reopened), audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn slipping_a_recording_moves_the_source_by_captured_ticks() {
        const RATE: u32 = 48_000;
        const START: u32 = 192;
        let dir = std::env::temp_dir().join(format!("lemon-clocked-slip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Take.wav");
        write_measured_take(&source, RATE);
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let i = add_audio_clip(&mut app.state, &source.to_string_lossy(), 0, START).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, i, 96));
        let clip = &mut arr_mut(&mut app.state.session).clips[i];
        clip.recording = Some(os_model::RecordingTake { group: 11, lane: 2 });
        clip.window = Some((250.0, 625.0));
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session)[i];
        let steps = app.state.session.history.done();

        run(&mut app, Cmd::Tool(PlTool::Slip));
        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let geom = PGeom::new(&app.state, grid);
        let rect = geom.clip_rect(&before);
        app.alt = true;
        let x = rect.x + rect.w * 0.4;
        app.mouse = (x, rect.y + rect.h * 0.6);
        press_grid(&mut app, grid, false);
        let Drag::Pl(drag @ PlDrag::Slip { .. }) = app.drag.take().unwrap() else { panic!("Slip tool drag") };
        let delta = geom.x_of(24.0) - geom.x_of(0.0);
        app.mouse.0 = x - 4.0 * delta;
        drag_move(&mut app, drag.clone(), grid);
        assert_eq!(clips(&app.state.session)[i].window, Some((500.0, 750.0)));
        app.mouse.0 = x + 4.0 * delta;
        drag_move(&mut app, drag.clone(), grid);
        assert_eq!(clips(&app.state.session)[i].window, Some((0.0, 500.0)));
        app.mouse.0 = x - delta;
        drag_move(&mut app, drag.clone(), grid);
        drag_end(&mut app, drag, grid);
        let changed = clips(&app.state.session)[i];
        assert_eq!(changed.window, Some((375.0, 687.5)), "move from captured ticks 48–144 to 72–168");
        assert_eq!((changed.id.0, changed.position, changed.length, changed.timeline_length, changed.recording),
            (before.id.0, START, 96, Some(96), before.recording));
        assert_eq!(app.state.session.history.done(), steps + 1);

        let play = |state: &State| {
            let project = crate::rack::play_project(state);
            let mut engine = os_engine::Engine::new(&project, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 288);
            engine.render_all(512)
        };
        let onset = START as usize * 250 * 2;
        let slipped = play(&app.state);
        assert_eq!(slipped[onset - 2], 0.0);
        assert!((slipped[onset] - 0.28).abs() < 1e-5);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[i], before);
        assert!((play(&app.state)[onset] - 0.22).abs() < 1e-5);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[i], changed);
        let path = dir.join("Slipped take.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        let saved = clips(&reopened.state.session)[i];
        assert_eq!((saved.id.0, saved.position, saved.length, saved.timeline_length, saved.window, saved.recording),
            (changed.id.0, changed.position, changed.length, changed.timeline_length, changed.window, changed.recording));
        assert_eq!(play(&reopened.state), slipped);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restoring_trimmed_recording_edges_after_ppq_rounding_keeps_the_partial_ticks() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-take-trim-retime-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("193 ticks.wav");
        write_measured_take_span(&source, RATE, 193);
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.playlist_bar_w = 384.0;
        let index = add_audio_clip(&mut app.state, source.to_str().unwrap(), 0, 0).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, index, 193));
        arr_mut(&mut app.state.session).clips[index].recording = Some(os_model::RecordingTake { group: 1, lane: 1 });
        crate::control_ui::settle_ids(&mut app.state);

        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let trim = |app: &mut App, left: bool, tick: u32| {
            app.state.playlist.last_clip = None;
            app.alt = true;
            let geom = PGeom::new(&app.state, grid);
            let clip = clips(&app.state.session)[index];
            let rect = geom.clip_rect(&clip);
            let edge = if left { rect.x } else { rect.right() };
            let inset = if left { 1.0 } else { -1.0 };
            app.mouse = (edge + inset, rect.y + rect.h * 0.6);
            press_grid(app, grid, false);
            let Drag::Pl(drag) = app.drag.take().unwrap() else { panic!("take edge") };
            assert!(matches!(drag, PlDrag::ResizeL { .. } | PlDrag::ResizeR { .. }));
            app.mouse.0 = geom.x_of(tick as f32) + inset;
            drag_move(app, drag.clone(), grid);
            drag_end(app, drag, grid);
            app.alt = false;
        };
        trim(&mut app, true, 1);
        trim(&mut app, false, 192);
        let trimmed = clips(&app.state.session)[index];
        assert_eq!((trimmed.position, trimmed.end(), trimmed.window), (1, 192, Some((250.0 * 1000.0 / 48_000.0, 750.0))));
        assert_eq!(run(&mut app, Cmd::Timebase(72)).as_deref(), Some("Timebase: 72 PPQ"));
        let before = clips(&app.state.session)[index];
        assert_eq!((before.position, before.end(), before.timeline_length), (1, 144, Some(143)));

        let play = |app: &App| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state),
                &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 145);
            engine.render_all(512)
        };
        let prior = play(&app);
        assert_eq!(prior[0], 0.0);
        let steps = app.state.session.history.done();
        trim(&mut app, true, 0);
        let left = clips(&app.state.session)[index];
        let left_audio = play(&app);
        trim(&mut app, false, 145);
        let restored = clips(&app.state.session)[index];
        let audio = play(&app);
        assert!((audio[0] - 0.1).abs() < 1e-5 && (audio[2 * 36050] - 0.46050).abs() < 1e-5,
            "expected both recovered ends, heard first {} and tail {}", audio[0], audio[2 * 36050]);
        assert_eq!(audio[2 * 36125], 0.0);
        assert_eq!((restored.id, restored.position, restored.length, restored.timeline_length, restored.recording),
            (before.id, 0, 145, Some(145), before.recording));
        assert_eq!(restored.window, Some((0.0, 36125.0 * 1000.0 / 48000.0)));
        assert_eq!(app.state.session.history.done(), steps + 2);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[index], left);
        assert_eq!(play(&app), left_audio);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[index], before);
        assert_eq!(play(&app), prior);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(play(&app), audio);

        let path = dir.join("Restored take.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(play(&reopened), audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn trimming_a_recording_keeps_its_measured_source_and_playlist_span() {
        use crate::app::Win;

        const RATE: u32 = 48_000;
        const START: u32 = 192;
        let dir = std::env::temp_dir().join(format!("lemon-take-trim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Recorded take.wav");
        write_measured_take(&source, RATE);
        let mut app = app();
        app.state.z = vec![Win::Playlist];
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let index = add_audio_clip(&mut app.state, &source.to_string_lossy(), 0, START).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, index, 192));
        let take = os_model::RecordingTake { group: 7, lane: 1 };
        let clip = &mut arr_mut(&mut app.state.session).clips[index];
        clip.recording = Some(take);
        clip.set_fade_out(Some((10.0, 0.25)));
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session)[index];
        let steps = app.state.session.history.done();
        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let trim = |app: &mut App, left: bool, tick: u32| {
            let geom = PGeom::new(&app.state, grid);
            let current = clips(&app.state.session)[index];
            let rect = geom.clip_rect(&current);
            let overhang = if left { 1.0 } else { -1.0 };
            let edge = if left { rect.x } else { rect.right() };
            app.alt = true;
            app.mouse = (edge + overhang, rect.y + rect.h * 0.6);
            press_grid(app, grid, false);
            let Drag::Pl(drag) = app.drag.take().unwrap() else { panic!("take edge") };
            assert!(matches!(drag, PlDrag::ResizeL { .. } | PlDrag::ResizeR { .. }));
            app.mouse.0 = geom.x_of(tick as f32) + overhang;
            drag_move(app, drag.clone(), grid);
            drag_end(app, drag, grid);
            app.alt = false;
        };
        trim(&mut app, true, START + 120);
        let left = clips(&app.state.session)[index];
        assert_eq!(left.window, Some((562.5, 750.0)), "trim starts at captured frame 27,000");
        assert_eq!((left.position, left.length, left.timeline_length), (START + 120, 72, Some(72)));
        assert_eq!((left.id.0, left.recording, left.fade_out()), (before.id.0, Some(take), before.fade_out()));
        assert_eq!(app.state.session.history.done(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[index], before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[index], left);

        app.state.playlist.last_clip = None;
        trim(&mut app, false, START + 168);
        let after = clips(&app.state.session)[index];
        assert_eq!((after.position, after.length, after.timeline_length, after.window),
            (START + 120, 48, Some(48), Some((562.5, 687.5))));
        assert_eq!((after.id.0, after.recording, after.fade_out()), (before.id.0, Some(take), before.fade_out()));
        assert_eq!(app.state.session.history.done(), steps + 2);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[index], left);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session)[index], after);

        let play = |state: &State| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(state), &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, u64::from(START + 192));
            engine.render_all(512)
        };
        let rendered = play(&app.state);
        let onset = 2 * 250 * (START + 120) as usize;
        assert_eq!(rendered[onset - 2], 0.0);
        assert!((rendered[onset] - 0.370).abs() < 1e-4);
        let path = dir.join("Trimmed take.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let reopen = |path: &Path| {
            let mut opened = self::app();
            opened.state.z = vec![Win::Playlist];
            crate::project_io::open_headless(&mut opened.state.session, path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while opened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
                crate::project_io::host_tick(&mut opened.state.session);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(opened.state.session.loading.is_none());
            opened
        };
        let mut reopened = reopen(&path);
        let saved = clips(&reopened.state.session)[index];
        assert_eq!((saved.id.0, saved.position, saved.length, saved.timeline_length, saved.window, saved.recording, saved.fade_out()),
            (after.id.0, after.position, after.length, after.timeline_length, after.window, after.recording, after.fade_out()));
        assert_eq!(play(&reopened.state), rendered);
        let extend_step = reopened.state.session.history.done();
        trim(&mut reopened, true, START + 48);
        let extended_audio = play(&reopened.state);
        let new_onset = 2 * 250 * (START + 48) as usize;
        assert_eq!(extended_audio[new_onset - 2], 0.0);
        assert!((extended_audio[new_onset] - 0.220).abs() < 1e-5,
            "the extension restores captured frame 12000 across the tempo change, heard {}", extended_audio[new_onset]);
        let left_extended = clips(&reopened.state.session)[index];
        assert_eq!((left_extended.position, left_extended.length, left_extended.timeline_length, left_extended.window),
            (START + 48, 120, Some(120), Some((250.0, 687.5))));
        assert_eq!(reopened.state.session.history.done(), extend_step + 1);
        assert_eq!(crate::history_ui::undo(&mut reopened.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&reopened.state.session)[index], saved);
        assert_eq!(play(&reopened.state), rendered);
        assert_eq!(crate::history_ui::redo(&mut reopened.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(play(&reopened.state), extended_audio);

        reopened.state.playlist.last_clip = None;
        trim(&mut reopened, false, START + 240);
        let right_extended = clips(&reopened.state.session)[index];
        assert_eq!((right_extended.position, right_extended.length, right_extended.timeline_length, right_extended.window),
            (START + 48, 144, Some(144), Some((250.0, 750.0))), "the right edge stops at the last captured frame");
        let right_audio = play(&reopened.state);
        let tail = 2 * (250 * (START + 48) as usize + 24_000);
        assert!(right_audio[tail - 400] > 0.0);
        assert_eq!(right_audio[tail], 0.0);
        reopened.state.playlist.last_clip = None;
        trim(&mut reopened, true, START - 48);
        let restored = clips(&reopened.state.session)[index];
        assert_eq!((restored.position, restored.length, restored.timeline_length, restored.window),
            (START, 192, Some(192), Some((0.0, 750.0))), "the left edge stops at the first captured frame");
        assert_eq!((restored.id.0, restored.recording, restored.fade_out()), (before.id.0, Some(take), before.fade_out()));
        let restored_audio = play(&reopened.state);
        assert!((restored_audio[2 * 250 * START as usize] - 0.1).abs() < 1e-5);
        let extended_path = dir.join("Restored take.lemon");
        crate::project_io::save(&mut reopened.state.session, &extended_path).0.unwrap();
        let restored_project = reopen(&extended_path);
        let retained = clips(&restored_project.state.session)[index];
        assert_eq!((retained.id.0, retained.position, retained.length, retained.timeline_length, retained.window, retained.recording),
            (restored.id.0, restored.position, restored.length, restored.timeline_length, restored.window, restored.recording));
        assert_eq!(play(&restored_project.state), restored_audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn slice_insert_space_splits_at_the_ruler_and_keeps_the_measured_source() {
        use crate::app::Win;
        use crate::keys::{Key, NamedKey};

        const RATE: u32 = 48_000;
        const CUT: u32 = 120;
        const RESUME: u32 = 192;
        let dir = std::env::temp_dir().join(format!("lemon-slice-insert-space-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Recorded take.wav");
        write_measured_take(&source, RATE);

        let mut app = app();
        app.state.z = vec![Win::Playlist];
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let audio = add_audio_clip(&mut app.state, &source.to_string_lossy(), 0, 0).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, audio, 192));
        let take = os_model::RecordingTake { group: 7, lane: 1 };
        let section = &mut arr_mut(&mut app.state.session).clips[audio];
        section.recording = Some(take);
        section.set_fade_out(Some((10.0, 0.0)));

        let target = target::mixer(4, target::MIXER_VOLUME);
        let row = automation_channel(&mut app.state, target, "Send volume", vec![AutoPoint::new(0.0, 0.1), AutoPoint::new(2.0, 0.9)]);
        let auto = ClipSource::Channel(app.state.session.project.channels[row].index);
        let arrangement = arr_mut(&mut app.state.session);
        arrangement.clips.extend([Clip::new(0, 192, 1, auto), Clip::new(216, 384, 2, ClipSource::Pattern(1))]);
        arrangement.markers = vec![sig(96, 7, 8), sig(156, 5, 8), TimeMarker::new(216, "Following section")];
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session).to_vec();
        let before_markers = markers(&app.state.session).to_vec();
        let steps = app.state.session.history.done();
        let key = Key::Named(NamedKey::Insert);
        app.key_on(None, &key, true, true);
        assert_eq!(app.state.session.history.done(), steps, "slice and insert requires a time selection");
        let grid = Rect::new(150.0, 100.0, 850.0, 360.0);
        let geom = PGeom::new(&app.state, grid);
        app.alt = true;
        app.mouse = (geom.x_of(CUT as f32), grid.y - 6.0);
        press_ruler(&mut app, grid, true);
        let Drag::Pl(drag) = app.drag.take().unwrap() else { panic!("ruler time selection") };
        app.mouse.0 = geom.x_of(RESUME as f32);
        drag_move(&mut app, drag.clone(), grid);
        drag_end(&mut app, drag, grid);
        app.alt = false;
        assert_eq!(app.state.playlist.range, Some((CUT, RESUME)));

        let menu = options_menu(&app.state, 0.0, 0.0);
        let edit_menu = menu.items.iter().find(|item| item.label == "Edit").unwrap();
        assert!(edit_menu.children.iter().any(|item| item.cmd == Cmd::SliceInsertSpace && item.key == "Ctrl+Alt+Ins"));
        app.key_on(None, &key, true, true);
        let after = clips(&app.state.session).to_vec();
        let after_markers = markers(&app.state.session).to_vec();
        assert_eq!(after.len(), 5, "Ctrl+Alt+Insert splits both clips that cross the selection start");
        assert_eq!(app.state.session.history.done(), steps + 1);
        let pieces = |track| after.iter().filter(|c| c.track == track).collect::<Vec<_>>();
        let audio = pieces(0);
        assert_eq!((audio[0].position, audio[0].length, audio[0].window, audio[0].timeline_length),
            (0, CUT, Some((0.0, 562.5)), Some(CUT)));
        assert_eq!((audio[1].position, audio[1].length, audio[1].window, audio[1].timeline_length),
            (RESUME, RESUME - CUT, Some((562.5, 750.0)), Some(RESUME - CUT)));
        assert_eq!((audio[0].recording, audio[1].recording, audio[0].fade_out(), audio[1].fade_out()),
            (Some(take), Some(take), None, before[0].fade_out()));
        let automation = pieces(1);
        assert_eq!((automation[0].window, automation[1].position, automation[1].window),
            (Some((0.0, 1.25)), RESUME, Some((1.25, 2.0))));
        assert_eq!(pieces(2)[0].position, 288);
        assert_eq!(after_markers.iter().map(|m| (m.id.0, m.position)).collect::<Vec<_>>(),
            before_markers.iter().zip([96, 228, 288]).map(|(m, tick)| (m.id.0, tick)).collect::<Vec<_>>());
        let bars = Bars::new(&app.state.session);
        assert_eq!((bars.floor(200), bars.floor(230), bars.next_grid(228, None)), (96, 228, Some(468)));
        assert_eq!(audio[0].id.0, before[0].id.0);
        assert_ne!(audio[0].id.0, audio[1].id.0);
        let play = |state: &State| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(state), &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 300);
            engine.render_all(512)
        };
        let rendered = play(&app.state);
        assert_ne!(rendered[2 * 250 * 100], 0.0);
        assert_eq!(rendered[2 * 250 * 150], 0.0);
        assert!((rendered[2 * 250 * RESUME as usize] - 0.370).abs() < 1e-4);

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(markers(&app.state.session), before_markers);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session), after);
        assert_eq!(markers(&app.state.session), after_markers);
        let path = dir.join("Inserted space.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        let reopened_clips = clips(&reopened.state.session);
        let fields = |c: &Clip| (c.id.0, c.position, c.length, c.recording, c.timeline_length, c.window, c.fade_out());
        for clip in &after {
            assert!(reopened_clips.iter().any(|c| fields(c) == fields(clip)));
        }
        assert_eq!(markers(&reopened.state.session), after_markers);
        assert_eq!(play(&reopened.state), rendered);

        // Plain Insert moves the following clips and markers with the same span, leaving the overlapping clips whole.
        crate::history_ui::undo(&mut app.state).unwrap();
        app.state.playlist.range = Some((CUT, RESUME));
        app.key_on(None, &key, true, false);
        let moved = clips(&app.state.session);
        assert_eq!(moved.len(), 3);
        assert_eq!((&moved[..2], moved[2].position), (&before[..2], 288));
        assert_eq!(markers(&app.state.session), after_markers);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn arranger_output_names_fit_with_unicode_and_collision_suffixes() {
        let app = app();
        let root = std::env::temp_dir().join(format!("lemon-stem-names-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let project = root.join(format!("{}.lemon", "P".repeat(249)));
        std::fs::File::create(&project).unwrap();
        let title = project.file_stem().unwrap().to_str().unwrap();
        let publish = |name| {
            let mut stems = crate::export::PlaylistStems::new(&root, name).unwrap();
            let file = stems.staging_dir().join("fixture.wav");
            std::fs::write(&file, b"staged output").unwrap();
            stems.track_done(vec![file]).unwrap();
            stems.publish().unwrap().1
        };
        let first = publish(title);
        let second = publish(title);
        assert_ne!(first, second);
        assert!(second.file_name().unwrap().to_str().unwrap().ends_with(" tracks #2"));
        assert_eq!(publish("Song"), root.join("Song tracks"));

        let label = format!("01 {}", "音".repeat(96));
        let stem = crate::pattern_render::file_stem(&second, &label);
        assert!(stem.starts_with("01 音"));
        let job = render_job(&app.state, &second, &stem, 0, 96, true);
        let files = crate::export::write(&job, 44_100, vec![0.25; 200], Vec::new(), 100).unwrap();
        assert!(os_engine::sample::load(&files[0]).is_ok());
        let next = crate::pattern_render::file_stem(&second, &label);
        assert!(next.ends_with(" #2"));
        assert!(format!("{next}.wav").len() <= crate::pattern_render::FILE_NAME_BYTES);
        assert_eq!(crate::pattern_render::file_stem(&second, "02 Guitar"), "02 Guitar");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn arranger_output_keeps_a_file_created_after_choosing_the_name() {
        let app = app();
        let dir = std::env::temp_dir().join(format!("lemon-render-name-collision-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stem = crate::pattern_render::file_stem(&dir, "Consolidated");
        let job = render_job(&app.state, &dir, &stem, 0, 96, false);
        let path = job.file(crate::export::WAV);
        assert!(!path.exists());
        let mut file = std::fs::File::create_new(&path).unwrap();
        os_engine::wav::write_f32_stereo(&mut file, 44_100, &[0.125, 0.125]).unwrap();
        drop(file);
        let before = std::fs::read(&path).unwrap();

        assert!(crate::export::write(&job, 44_100, vec![0.5; 200], Vec::new(), 100).is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn arranger_output_placement_rejects_a_lossy_alias() {
        use std::os::unix::ffi::OsStringExt;

        let mut app = app();
        let root = std::env::temp_dir().join(format!("lemon-render-non-unicode-{}", std::process::id()));
        let dir = std::ffi::OsString::from_vec(b"Render\xff".to_vec());
        let output = root.join(dir).join("Consolidated.wav");
        let alias = PathBuf::from(output.to_string_lossy().into_owned());
        assert_ne!(output, alias);
        for (path, value) in [(&output, 0.25), (&alias, 0.75)] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::File::create_new(path).unwrap();
            os_engine::wav::write_f32_stereo(&mut file, 44_100, &[value, value]).unwrap();
        }
        let s = &mut app.state;
        arr_mut(&mut s.session).clips.push(Clip::new(0, 96, 0, ClipSource::Pattern(1)));
        clip_ids(s);
        let existing = clips(&s.session)[0];

        let message = consolidate_place(s, 0, 96, &[existing.id.0], &output);
        assert!(message.contains("path cannot be stored"));
        assert_eq!(clips(&s.session), [existing]);
        assert!(output.is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn slicing_an_automation_hold_preserves_the_transition_tick_and_frame_clock() {
        use crate::app::{Action, Win};

        let mut app = app();
        let hold = AutoPoint { mode: AutoMode::Hold, ..AutoPoint::new(32.0 / 96.0, 0.75) };
        let row = automation_channel(&mut app.state, target::TEMPO, "Hold over cut", vec![
            AutoPoint::new(0.0, 0.25), hold, AutoPoint::new(1.0, 0.75),
        ]);
        let ch = app.state.session.project.channels[row].index;
        let placed = Clip::new(0, 96, 0, ClipSource::Channel(ch));
        arr_mut(&mut app.state.session).clips.extend([
            placed, Clip::new(0, 192, 1, ClipSource::Pattern(1)),
        ]);
        let measure = |p: &os_model::Project, from| {
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            if from != 0 {
                e.seek_tick(from);
            }
            (from..110).map(|_| {
                let (_, _, frame, _, length) = e.next_tick().unwrap();
                (frame, length, e.tempo())
            }).collect::<Vec<_>>()
        };
        let original = measure(&app.state.session.project, 0);
        assert_eq!((original[30].2, original[31].2), (138.0, 394.0));

        app.state.z = vec![Win::Playlist];
        app.state.playlist_bar_w = 384.0;
        app.state.playlist.snap = EditorSnap::Grid(Snap::None);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        app.act(Action::PlTool(PlTool::Slice));
        let g = PGeom::new(&app.state, app.pl_grid().unwrap());
        app.mouse_move(g.x_of(23.0), g.body(&placed).cy());
        app.mouse_down();
        assert!(matches!(app.drag, Some(Drag::Pl(PlDrag::Slice { .. }))));
        app.mouse_up();

        let windows = |p: &os_model::Project| p.arrangements[0].clips.iter().filter(|c| c.source == ClipSource::Channel(ch))
            .map(|c| (c.position, c.length, c.window)).collect::<Vec<_>>();
        let pieces = |edge| [(0, 23, Some((0.0, edge))), (23, 73, Some((edge, 1.0)))];
        assert_eq!(windows(&app.state.session.project), pieces(23.0 / 96.0));
        let sliced = measure(&app.state.session.project, 0);
        assert_eq!(sliced[31], original[31], "the right piece must reach Hold at the same tick");
        assert_eq!(sliced, original);
        assert_eq!(measure(&app.state.session.project, 28), original[28..]);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(windows(&app.state.session.project), [(0, 96, None)]);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));

        let path = std::env::temp_dir().join(format!("lemon-sliced-hold-clock-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(windows(&app.state.session.project), pieces(f64::from(23.0_f32 / 96.0)));
        assert_eq!(measure(&app.state.session.project, 0), original);
    }

    #[test]
    fn slicing_an_automation_lfo_preserves_the_wave_and_envelope_clock() {
        use crate::app::{Action, Win};

        let mut app = app();
        let row = automation_channel(&mut app.state, target::TEMPO, "Modulated tempo", vec![
            AutoPoint::new(0.0, 0.5), AutoPoint::new(2.0, 0.5),
        ]);
        let ch = app.state.session.project.channels[row].index;
        let lfo = &mut app.state.session.project.get_mut().automation_mut(ch).unwrap().lfo;
        lfo.switch = -1;
        lfo.mode = 1;
        lfo.envelope = vec![
            os_model::clip_lfo::envelope_point(0.0, 0.25),
            os_model::clip_lfo::envelope_point(1.0, 0.75),
            os_model::clip_lfo::envelope_point(2.0, 0.5),
        ];
        let placed = Clip::new(0, 192, 0, ClipSource::Channel(ch));
        arr_mut(&mut app.state.session).clips.extend([
            placed, Clip::new(0, 288, 1, ClipSource::Pattern(1)),
        ]);
        let measure = |p: &os_model::Project, from| {
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            if from != 0 {
                e.seek_tick(from);
            }
            (from..200).map(|_| {
                let (_, _, frame, _, length) = e.next_tick().unwrap();
                (frame, length, e.tempo())
            }).collect::<Vec<_>>()
        };
        let before = measure(&app.state.session.project, 0);
        assert_ne!(before[12].2, before[38].2);

        app.state.z = vec![Win::Playlist];
        app.state.playlist_bar_w = 384.0;
        app.state.playlist.snap = EditorSnap::Grid(Snap::None);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        app.act(Action::PlTool(PlTool::Slice));
        let g = PGeom::new(&app.state, app.pl_grid().unwrap());
        app.mouse_move(g.x_of(38.0), g.body(&placed).cy());
        app.mouse_down();
        assert!(matches!(app.drag, Some(Drag::Pl(PlDrag::Slice { .. }))));
        app.mouse_up();

        let after = measure(&app.state.session.project, 0);
        assert_eq!(after[38], before[38], "the split point must keep the LFO phase and envelope");
        assert_eq!(after, before);
        let step = crate::history_ui::undo(&mut app.state);
        assert_eq!(step.as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session).len(), 2);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(clips(&app.state.session).len(), 3);
        let continued = |project: &os_model::Project| {
            project.arrangements[0].clips.iter().find(|clip| clip.automation_lfo_ticks != 0)
                .map(|clip| (clip.id.0, clip.position, clip.automation_lfo_ticks))
        };
        let owner = continued(&app.state.session.project).unwrap();
        assert_eq!((owner.1, owner.2), (38, 38));

        let path = std::env::temp_dir().join(format!("lemon-sliced-lfo-clock-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(continued(&app.state.session.project), Some(owner));
        assert_eq!(measure(&app.state.session.project, 0), before);
        for from in [37, 38, 85, 194] {
            assert_eq!(measure(&app.state.session.project, from), before[from as usize..]);
        }
        let mut retimed = app.state.session.project.clone();
        retimed.set_ppq(192);
        assert_eq!(continued(&retimed), Some((owner.0, 76, 76)));

        // Move the split seam without removing any music. The first piece's right edge
        // restores the hidden interval, then the second piece's left edge trims that overlap.
        app.state.z = vec![Win::Playlist];
        app.state.playlist_bar_w = 384.0;
        app.state.playlist.snap = EditorSnap::Grid(Snap::None);
        app.act(Action::PlTool(PlTool::Draw));
        let drag_edge = |app: &mut App, canvas: &mut os_ui::Canvas, from, left| {
            app.paint(canvas, None);
            let g = PGeom::new(&app.state, app.pl_grid().unwrap());
            let clip = clips(&app.state.session).iter().find(|c| c.source == ClipSource::Channel(ch) && c.position == from).unwrap();
            let bounds = g.body(clip);
            let x = if left { bounds.x + 1.0 } else { bounds.right() - 1.0 };
            let y = bounds.bottom() - 3.0;
            app.mouse_move(x, y);
            app.mouse_down();
            if left {
                assert!(matches!(app.drag, Some(Drag::Pl(PlDrag::ResizeL { .. }))));
            } else {
                assert!(matches!(app.drag, Some(Drag::Pl(PlDrag::ResizeR { .. }))));
            }
            app.mouse_move(x + 24.0 * g.ppt, y);
            app.mouse_up();
        };
        drag_edge(&mut app, &mut canvas, 0, false);
        assert_eq!(measure(&app.state.session.project, 0), before);
        drag_edge(&mut app, &mut canvas, 38, true);
        let trimmed = measure(&app.state.session.project, 0);
        assert_eq!(trimmed[62], before[62], "left trim must advance the continuing LFO");
        assert_eq!(trimmed, before);
        assert_eq!(continued(&app.state.session.project), Some((owner.0, 62, 62)));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(continued(&app.state.session.project), Some(owner));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(continued(&app.state.session.project), Some((owner.0, 62, 62)));
        assert_eq!(measure(&app.state.session.project, 0), before);
        assert_eq!(measure(&app.state.session.project, 62), before[62..]);

        let flp = path.with_extension("flp");
        assert!(app.save_to_result(flp.clone()));
        assert!(app.state.message.as_deref().is_some_and(|m| m.contains("automation LFO continuation")));
        app.open(flp.clone());
        std::fs::remove_file(flp).unwrap();
        assert!(continued(&app.state.session.project).is_none());
    }

    #[test]
    fn dragging_the_final_point_stretches_its_whole_placement_and_keeps_other_trims() {
        let mut app = app();
        let end = AutoPoint { mode: AutoMode::Hold, ..AutoPoint::new(1.0, 0.75) };
        let row = automation_channel(&mut app.state, target::TEMPO, "Ending tempo", vec![AutoPoint::new(0.0, 0.25), end]);
        let ch = app.state.session.project.channels[row].index;
        let whole = Clip::new(0, 96, 0, ClipSource::Channel(ch));
        let mut trimmed = Clip::new(240, 48, 0, ClipSource::Channel(ch));
        trimmed.window = Some((0.25, 0.75));
        arr_mut(&mut app.state.session).clips.extend([
            whole, Clip::new(0, 384, 1, ClipSource::Pattern(1)), trimmed,
        ]);
        let render = |p: &os_model::Project| {
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            (0..205).map(|_| {
                let (_, _, start, _, length) = e.next_tick().unwrap();
                (start, length, e.tempo())
            }).collect::<Vec<_>>()
        };
        let before = render(&app.state.session.project);
        assert_eq!((before[95].2, before[150].2), (394.0, 394.0));

        app.state.z = vec![crate::app::Win::Playlist];
        app.state.playlist_bar_w = 192.0;
        app.state.playlist.snap = crate::snap::EditorSnap::Grid(Snap::Beat);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        let g = PGeom::new(&app.state, app.pl_grid().unwrap());
        let x = point_x(&app.state.session, &g, &whole, 1.0) - 1.0;
        let y = value_y(g.body(&whole), 0.75);
        let steps = app.state.session.history.at();
        app.mouse_move(x, y);
        app.mouse_down();
        assert!(matches!(app.drag, Some(Drag::Pl(PlDrag::Point { i: 1, .. }))));
        app.mouse_move(x + g.ppt * 96.0, y);
        app.mouse_up();

        let after = render(&app.state.session.project);
        assert_eq!((after[150].2, after[191].2), (138.0, 394.0));
        assert!((76..=77).contains(&after[192].1));
        let placements = |p: &os_model::Project| p.arrangements[0].clips.iter()
            .filter(|c| c.source == ClipSource::Channel(ch)).map(|c| (c.position, c.length, c.window)).collect::<Vec<_>>();
        assert_eq!(placements(&app.state.session.project), [(0, 192, None), (240, 48, trimmed.window)]);
        assert_eq!(app.state.session.history.at(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(placements(&app.state.session.project), [(0, 96, None), (240, 48, trimmed.window)]);
        assert_eq!(render(&app.state.session.project), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));

        let path = std::env::temp_dir().join(format!("lemon-stretch-automation-endpoint-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(placements(&app.state.session.project), [(0, 192, None), (240, 48, trimmed.window)]);
        assert_eq!(render(&app.state.session.project), after);
    }

    #[test]
    fn dragging_a_tempo_endpoint_below_one_beat_releases_the_previous_clip_on_time() {
        let mut app = app();
        let flat = automation_channel(&mut app.state, target::TEMPO, "Earlier tempo", vec![
            AutoPoint::new(0.0, 0.5), AutoPoint::new(2.0, 0.5),
        ]);
        let final_point = AutoPoint { mode: AutoMode::Hold, ..AutoPoint::new(1.0, 0.75) };
        let edit = automation_channel(&mut app.state, target::TEMPO, "Shorter tempo", vec![
            AutoPoint::new(0.0, 0.25), final_point,
        ]);
        let (earlier, edited) = (app.state.session.project.channels[flat].index, app.state.session.project.channels[edit].index);
        let mut trim = Clip::new(160, 24, 0, ClipSource::Channel(edited));
        trim.window = Some((0.125, 0.375));
        arr_mut(&mut app.state.session).clips.extend([
            Clip::new(0, 128, 0, ClipSource::Channel(earlier)),
            Clip::new(0, 384, 2, ClipSource::Pattern(1)),
            Clip::new(12, 96, 1, ClipSource::Channel(edited)),
            trim,
        ]);
        let render = |p: &os_model::Project| {
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            (0..185).map(|_| {
                let (_, _, start, _, len) = e.next_tick().unwrap();
                (start, len, e.tempo())
            }).collect::<Vec<_>>()
        };
        let placement = |app: &App| clips(&app.state.session).iter().find(|c| c.position == 12).copied().unwrap();
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        let drag = |app: &mut App, canvas: &mut os_ui::Canvas, from, to: f64, cancel| {
            app.state.z = vec![crate::app::Win::Playlist];
            app.state.playlist_bar_w = 384.0;
            app.state.playlist.snap = crate::snap::EditorSnap::Grid(Snap::None);
            app.paint(canvas, None);
            let g = PGeom::new(&app.state, app.pl_grid().unwrap());
            let clip = placement(app);
            let x = point_x(&app.state.session, &g, &clip, from) - 1.0;
            let y = value_y(g.body(&clip), 0.75);
            app.mouse_move(x, y);
            app.mouse_down();
            assert!(matches!(app.drag, Some(Drag::Pl(PlDrag::Point { i: 1, .. }))));
            app.mouse_move(x + ((to - from) * 96.0) as f32 * g.ppt, y);
            assert_eq!(placement(app).length, clip.length);
            assert_eq!(automation_preview(&app.state, placement(app)).length, (to * 96.0).round() as u32);
            if cancel {
                app.key(&crate::keys::Key::Named(crate::keys::NamedKey::Escape), false, false);
                assert!(app.drag.is_none());
                assert_eq!(automation_preview(&app.state, placement(app)).length, clip.length);
            }
            app.mouse_up();
        };
        let before = render(&app.state.session.project);
        assert_eq!(before[60].2, 138.0);
        let step = app.state.session.history.at();
        drag(&mut app, &mut canvas, 1.0, 0.5, true);
        assert_eq!(app.state.session.history.at(), step);
        assert_eq!(render(&app.state.session.project), before);
        drag(&mut app, &mut canvas, 1.0, 0.5, false);
        let shortened = render(&app.state.session.project);
        assert_eq!((shortened[59].2, shortened[60].2), (394.0, 266.0));
        assert!((112..=113).contains(&shortened[61].1));
        assert_eq!((placement(&app).length, placement(&app).window), (48, None));
        assert_eq!(app.state.session.history.at(), step + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(render(&app.state.session.project), before);
        assert_eq!(placement(&app).length, 96);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));

        let path = std::env::temp_dir().join(format!("lemon-shrink-automation-endpoint-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(render(&app.state.session.project), shortened);
        assert_eq!((placement(&app).length, placement(&app).window), (48, None));
        drag(&mut app, &mut canvas, 0.5, 0.75, false);
        let regrown = render(&app.state.session.project);
        assert_eq!((regrown[83].2, regrown[84].2), (394.0, 266.0));
        assert_eq!((placement(&app).length, placement(&app).window), (72, None));
        let sibling = clips(&app.state.session).iter().find(|c| c.position == 160).unwrap();
        assert_eq!((sibling.length, sibling.window), (24, trim.window));
    }

    #[test]
    fn vertical_point_drag_preserves_off_grid_stereo_pan_timing() {
        let mut app = app();
        let dir = std::env::temp_dir().join(format!("lemon-off-grid-pan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("Stereo.wav");
        let samples = [0.25, 0.5].repeat(48_000);
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 48_000, &samples).unwrap();
        add_audio_clip(&mut app.state, wave.to_str().unwrap(), 1, 0).unwrap();

        let hold = |beat, value| AutoPoint { mode: AutoMode::Hold, flag: 0, ..AutoPoint::new(beat, value) };
        let beat = 0.375;
        let value = 0.65;
        let points = vec![AutoPoint::new(0.0, 0.5), hold(beat, value), hold(1.0, value)];
        let row = automation_channel(&mut app.state, target::mixer(0, target::MIXER_PAN), "Pan at tick 36", points);
        let ch = app.state.session.project.channels[row].index;
        let clip = Clip::new(0, 96, 0, ClipSource::Channel(ch));
        arr_mut(&mut app.state.session).clips.push(clip);
        let render = |p: &os_model::Project| {
            let mut engine = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            (0..76).map(|_| {
                let (audio, _, start, _, length) = engine.next_tick().unwrap();
                (start, length, audio.to_vec())
            }).collect::<Vec<_>>()
        };
        let before = render(&app.state.session.project);
        assert!(before[18].2.chunks_exact(2).any(|stereo| stereo[0] > 0.0 && stereo[1] > 0.0 && stereo[0] != stereo[1]));

        app.state.z = vec![crate::app::Win::Playlist];
        app.state.playlist.row_h = 100.0;
        app.state.playlist_bar_w = 384.0;
        app.state.playlist.snap = EditorSnap::Grid(Snap::Beat);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        app.act(crate::app::Action::PlTool(PlTool::Draw));
        let g = PGeom::new(&app.state, app.pl_grid().unwrap());
        let body = g.body(&clip);
        let x = point_x(&app.state.session, &g, &clip, beat);
        let y = value_y(body, value);
        let drag_y = y + 24.0;
        assert!(body.contains(x, drag_y));

        let mut expected_project = app.state.session.project.clone();
        expected_project.automation_mut(ch).unwrap().points[1].value = value + f64::from((y - drag_y) / (body.h - 4.0));
        let expected = render(&expected_project);
        assert_eq!(before[..35], expected[..35]);
        assert_ne!(before[46], expected[46]);

        let history = app.state.session.history.at();
        app.mouse_move(x, y);
        app.mouse_down();
        assert!(matches!(app.drag, Some(Drag::Pl(PlDrag::Point { i: 1, .. }))));
        app.mouse_move(x, drag_y);
        app.mouse_up();
        let changed = render(&app.state.session.project);
        for (tick, (got, want)) in changed.iter().zip(&expected).enumerate() {
            assert!(got == want, "stereo pan differs at tick {tick} (last pair {:?} vs {:?})", got.2.chunks_exact(2).last(), want.2.chunks_exact(2).last());
        }
        assert_eq!(app.state.session.project.automation(ch).unwrap().points[1].beat, beat);
        assert_eq!(app.state.session.history.at(), history + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(render(&app.state.session.project), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));

        let path = dir.join("Off-grid pan.lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path);
        assert_eq!(app.state.session.project.automation(ch).unwrap().points[1].beat, beat);
        assert_eq!(render(&app.state.session.project), expected);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shift_right_click_inserts_the_playing_level_in_a_trimmed_automation_clip() {
        let mut app = app();
        let dir = std::env::temp_dir().join(format!("lemon-neutral-automation-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("Signal.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 48_000, &vec![0.25; 96_000]).unwrap();
        add_audio_clip(&mut app.state, wave.to_str().unwrap(), 1, 0).unwrap();

        let end = AutoPoint { mode: AutoMode::Hold, ..AutoPoint::new(2.0, 0.75) };
        let row = automation_channel(&mut app.state, target::TEMPO, "Tempo and volume", vec![AutoPoint::new(0.0, 0.25), end]);
        let ch = app.state.session.project.channels[row].index;
        app.state.session.project.get_mut().automation_mut(ch).unwrap().targets.push(target::MAIN_VOLUME);
        let mut clip = Clip::new(96, 192, 0, ClipSource::Channel(ch));
        clip.window = Some((0.5, 2.5));
        arr_mut(&mut app.state.session).clips.push(clip);
        clip_ids(&mut app.state);
        let arranged = clips(&app.state.session).to_vec();
        let original = app.state.session.project.automation(ch).unwrap().clone();
        let render = |s: &State| {
            let mut engine = os_engine::Engine::new(&s.session.project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            engine.set_span(0, 288);
            (0..288).map(|_| {
                let (audio, _, start, _, length) = engine.next_tick().unwrap();
                let peak = audio.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                (start, length, peak, engine.tempo())
            }).collect::<Vec<_>>()
        };
        let before = render(&app.state);
        assert_eq!((before[120].3, before[250].3), (138.0, 394.0));
        assert!(before[95].2 > before[120].2 && before[120].2 > 0.0);

        app.state.z = vec![crate::app::Win::Playlist];
        app.state.playlist_bar_w = 192.0;
        app.state.playlist.snap = crate::snap::EditorSnap::Grid(Snap::Beat);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        let grid = app.pl_grid().unwrap();
        let g = PGeom::new(&app.state, grid);
        let body = g.body(&clip);
        app.shift = true;
        let (x, y) = (g.x_of(198.0), value_y(body, 0.85));
        assert_eq!(app.top_hit(x, y).map(|hit| &hit.action), Some(&crate::app::Action::PlaylistArea));
        assert!(point_near(&app.state.session, &g, 1, x, y).is_none());
        app.mouse_move(x, y);
        let steps = app.state.session.history.at();
        app.mouse_down_right();
        app.right_down = false;
        app.mouse_up();
        let played = render(&app.state);
        assert_eq!(played[120].3, before[120].3, "inserting on the held segment leaves the same tempo");
        assert_eq!(played, before, "tempo frame boundaries and volume samples");
        assert_eq!(clips(&app.state.session), arranged);
        let after = app.state.session.project.automation(ch).unwrap().clone();
        assert_eq!(after.targets, original.targets);
        assert_eq!(after.points[1], AutoPoint { mode: AutoMode::Hold, flag: 0, ..AutoPoint::new(1.5, 0.25) });
        assert_eq!(app.state.session.history.at(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(app.state.session.project.automation(ch), Some(&original));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));

        let path = dir.join("Inserted point.lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path);
        let reopened = app.state.session.project.automation(ch).unwrap();
        assert_eq!(reopened.points, after.points);
        assert_eq!(reopened.targets, after.targets);
        assert_eq!(render(&app.state), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn splitting_a_nonlinear_single_curve_keeps_the_rendered_tempo() {
        for tension in [-0.5, 0.5] {
            let mut app = app();
            let end = AutoPoint { tension, ..AutoPoint::new(2.0, 0.75) };
            let row = automation_channel(&mut app.state, target::TEMPO, "Curved tempo", vec![AutoPoint::new(0.0, 0.25), end]);
            let ch = app.state.session.project.channels[row].index;
            let mut clip = Clip::new(96, 192, 0, ClipSource::Channel(ch));
            clip.window = Some((0.5, 2.5));
            arr_mut(&mut app.state.session).clips.push(clip);
            let original = app.state.session.project.automation(ch).unwrap().points.clone();

            let render = |s: &State| {
                let mut engine = os_engine::Engine::new(&s.session.project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
                engine.set_span(0, 288);
                (0..288).map(|_| {
                    let (_, _, start, _, length) = engine.next_tick().unwrap();
                    (start, length, engine.tempo())
                }).collect::<Vec<_>>()
            };
            let before = render(&app.state);
            assert_ne!(before[120].2, before[210].2, "tempo must vary across the curve");

            app.state.z = vec![crate::app::Win::Playlist];
            app.state.playlist_bar_w = 192.0;
            app.state.playlist.snap = EditorSnap::Grid(Snap::Beat);
            let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
            app.paint(&mut canvas, None);
            let g = PGeom::new(&app.state, app.pl_grid().unwrap());
            app.shift = true;
            app.mouse_move(g.x_of(198.0), value_y(g.body(&clip), 0.65));
            app.mouse_down_right();
            app.right_down = false;
            app.mouse_up();

            let after = render(&app.state);
            assert_eq!(after[120], before[120], "tempo and clock after splitting {tension:+}");
            assert_eq!(after, before);
            let points = app.state.session.project.automation(ch).unwrap().points.clone();
            assert_eq!((points[1].beat, points[1].mode), (1.5, AutoMode::Single));
            assert_eq!((points[1].tension, points[2].tension), (tension * 0.75, tension * 0.25));
            assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
            assert_eq!(app.state.session.project.automation(ch).unwrap().points, original);
            assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
            let path = std::env::temp_dir().join(format!("lemon-split-single-{}-{tension}.lemon", std::process::id()));
            assert!(app.save_to_result(path.clone()));
            app.open(path.clone());
            std::fs::remove_file(path).unwrap();
            assert_eq!(app.state.session.project.automation(ch).unwrap().points, points);
            assert_eq!(render(&app.state), before);
        }
    }

    #[test]
    fn tempo_range_entry_edits_only_its_source_and_composes_with_min_max_and_lfo() {
        use crate::app::Action;
        use crate::keys::{Key, NamedKey};
        use crate::knobs::{KnobId, LfoKnob};
        use crate::typein::Target;
        use os_model::TempoRange;

        let mut app = app();
        let flat = || vec![AutoPoint::new(0.0, 0.25), AutoPoint::new(1.0, 0.25)];
        let wide_row = automation_channel(&mut app.state, target::TEMPO, "Wide Tempo", flat());
        let legacy_row = automation_channel(&mut app.state, target::TEMPO, "Legacy Tempo", flat());
        let wide = app.state.session.project.channels[wide_row].index;
        let legacy = app.state.session.project.channels[legacy_row].index;
        arr_mut(&mut app.state.session).clips.extend([
            Clip::new(0, 96, 0, ClipSource::Channel(wide)),
            Clip::new(96, 96, 0, ClipSource::Channel(legacy)),
        ]);
        let project = |app: &App| crate::rack::play_project(&app.state);
        let playing = |p: &os_model::Project| os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
        let next = |e: &mut os_engine::Engine| {
            let length = e.next_tick().unwrap().4;
            (e.tempo(), length)
        };
        let mut sent = project(&app);
        let mut live = playing(&sent);
        assert_eq!(next(&mut live).0, 138.0);

        let enter = |app: &mut App, text: &str| {
            app.act(Action::AutomationTargets(wide));
            let popup = app.state.playlist.popup.as_ref().unwrap();
            let at = popup.items.iter().position(|item| item.label == "Tempo range (BPM)...").unwrap();
            app.act(Action::PlPopup(at));
            let edit = app.state.playlist.edit.as_ref().unwrap();
            assert!(edit.sel && matches!(edit.target, EditTarget::AutomationTempoRange(_)));
            for c in text.chars() {
                app.key(&Key::Character(c.to_string()), false, false);
            }
            app.key(&Key::Named(NamedKey::Enter), false, false);
        };
        let send = |sent: &mut os_model::Project, live: &mut os_engine::Engine, app: &App| {
            for edit in os_engine::live_edits(sent, &project(app)).expect("Tempo bounds should update without rebuilding") {
                live.apply_edit(edit);
            }
        };
        let steps = app.state.session.history.at();
        enter(&mut app, "810..10");
        assert!(app.state.message.as_deref().is_some_and(|m| m.contains("increasing positive BPM")));
        assert_eq!(app.state.session.history.at(), steps);
        enter(&mut app, "10..810");
        assert_eq!(app.state.session.history.at(), steps + 1);
        send(&mut sent, &mut live, &app);
        assert_eq!(next(&mut live).0, 210.0);
        assert!((142..=143).contains(&next(&mut live).1));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Automation clip Tempo range"));
        send(&mut sent, &mut live, &app);
        assert_eq!(next(&mut live).0, 138.0);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Automation clip Tempo range"));
        send(&mut sent, &mut live, &app);
        assert_eq!(next(&mut live).0, 210.0);
        assert_eq!(app.state.session.project.automation(legacy).unwrap().tempo_range, TempoRange::LEGACY);

        for row in [wide_row, legacy_row] {
            for (knob, value) in [
                (KnobId::ChanPan(row), 0.75), (KnobId::ChanVol(row), 0.25),
                (KnobId::AutoLfo(row, LfoKnob::On), 1.0), (KnobId::AutoLfo(row, LfoKnob::Mode), 1.0),
            ] {
                crate::typein_ui::set_value(&mut app.state, Target::Knob(knob), value);
            }
        }
        let measure = |p: &os_model::Project| {
            let mut engine = playing(p);
            (0..192).map(|_| next(&mut engine)).collect::<Vec<_>>()
        };
        let edited = project(&app);
        let rendered = measure(&edited);
        let wide_range = TempoRange::new(10_000, 810_000).unwrap();
        assert_eq!(edited.automation(wide).unwrap().tempo_range, wide_range);
        let lfo = &edited.automation(wide).unwrap().lfo;
        assert!(lfo.on() && lfo.adds());
        let out = os_model::clip_lfo::ClipOut::new(lfo, 0.5, 0.25, 96);
        for tick in [1, 16, 47, 80] {
            let raw = os_model::clip_lfo::handed_on(out.out(0.25, tick as u64 + 1, 1.0));
            let level = raw as f64 / 1_073_741_824.0;
            for (at, range) in [(tick, wide_range), (96 + tick, TempoRange::LEGACY)] {
                assert_eq!(rendered[at].0, f64::from(range.value_at(level)) / 1000.0);
            }
        }
        assert_ne!(rendered[16].0, rendered[47].0);
        let path = std::env::temp_dir().join(format!("lemon-tempo-range-editor-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(measure(&project(&app)), rendered);
    }

    #[test]
    fn automation_range_knobs_reach_every_live_destination() {
        use crate::knobs::KnobId;
        use crate::typein::Target;

        let mut app = app();
        let dir = std::env::temp_dir().join(format!("lemon-live-automation-range-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("Signal.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 48_000, &vec![0.25; 192_000]).unwrap();
        add_audio_clip(&mut app.state, wave.to_str().unwrap(), 1, 0).unwrap();
        let row = automation_channel(&mut app.state, target::TEMPO, "Shared range", vec![
            AutoPoint::new(0.0, 0.25), AutoPoint::new(2.0, 0.25),
        ]);
        let ch = app.state.session.project.channels[row].index;
        let targets = [target::TEMPO, target::MAIN_VOLUME];
        app.state.session.project.get_mut().automation_mut(ch).unwrap().targets = targets.to_vec();
        for position in [0, 192] {
            arr_mut(&mut app.state.session).clips.push(Clip::new(position, 192, 0, ClipSource::Channel(ch)));
        }
        let project = |app: &App| crate::rack::play_project(&app.state);
        let start = |p: &os_model::Project| {
            let mut engine = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            engine.set_span(0, 384);
            engine
        };
        let sample = |engine: &mut os_engine::Engine| {
            let (audio, tick, _, _, length) = engine.next_tick().unwrap();
            let peak = audio.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
            (tick, length, engine.tempo(), peak)
        };

        let mut sent = project(&app);
        let mut playing = start(&sent);
        let initial = sample(&mut playing);
        assert_eq!(initial.2, 138.0);
        assert!(initial.3 > 0.0);

        let send = |playing: &mut os_engine::Engine, sent: &mut os_model::Project, app: &App| {
            for edit in os_engine::live_edits(sent, &project(app)).expect("a range knob can edit the playing engine in place") {
                playing.apply_edit(edit);
            }
        };
        let steps = app.state.session.history.at();
        crate::typein_ui::set_value(&mut app.state, Target::Knob(KnobId::ChanPan(row)), 0.75);
        send(&mut playing, &mut sent, &app);
        let min = sample(&mut playing);
        assert_eq!((min.0, min.2), (1.0, 426.0), "the running engine uses the new Min");
        assert!((70..=71).contains(&sample(&mut playing).1));
        assert!(min.3 > initial.3);
        // The Main volume gain glides across ticks, including when a tempo edit shortens those ticks.
        let min_steady = (0..24).map(|_| sample(&mut playing)).last().unwrap();

        crate::typein_ui::set_value(&mut app.state, Target::Knob(KnobId::ChanVol(row)), 0.25);
        send(&mut playing, &mut sent, &app);
        assert_eq!(sample(&mut playing).2, 330.0, "a negative Min/Max range inverts the curve");
        assert!((90..=91).contains(&sample(&mut playing).1));
        let inverted = (0..24).map(|_| sample(&mut playing)).last().unwrap();
        assert!(inverted.3 < min_steady.3 && inverted.3 > initial.3);
        assert_eq!(app.state.session.history.at(), steps + 2);

        assert!(crate::history_ui::undo(&mut app.state).is_some());
        send(&mut playing, &mut sent, &app);
        assert_eq!(sample(&mut playing).2, 426.0);
        assert!(crate::history_ui::redo(&mut app.state).is_some());
        send(&mut playing, &mut sent, &app);
        assert_eq!(sample(&mut playing).2, 330.0);
        let repeated = (0..192).map(|_| sample(&mut playing)).find(|tick| tick.0 == 192.0).unwrap();
        assert_eq!((repeated.2, repeated.3), (inverted.2, inverted.3));

        let path = dir.join("Range.lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path);
        assert_eq!(app.state.session.project.automation(ch).unwrap().targets, targets);
        let mut reopened = start(&project(&app));
        let initial = sample(&mut reopened);
        assert_eq!((initial.2, initial.3), (inverted.2, inverted.3));
        assert!((90..=91).contains(&sample(&mut reopened).1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn make_unique_groups_selected_automation_and_patterns_in_one_step() {
        use crate::app::Win;
        use crate::keys::Key;

        let mut app = app();
        let target = target::mixer(1, target::MIXER_VOLUME);
        let points = vec![AutoPoint::new(0.0, 0.5), AutoPoint::new(2.0, 0.75), AutoPoint::new(4.0, 1.0)];
        let row = automation_channel(&mut app.state, target, "Volume", points);
        let ch = app.state.session.project.channels[row].index;
        let source = ClipSource::Channel(ch);
        let mut left = Clip::new(0, 192, 0, source);
        left.window = Some((1.0, 3.0));
        let mut right = Clip::new(768, 96, 2, source);
        right.window = Some((0.5, 1.5));
        arr_mut(&mut app.state.session).clips = vec![
            left,
            Clip::new(192, 192, 1, ClipSource::Pattern(1)),
            Clip::new(384, 384, 0, source),
            right,
            Clip::new(960, 96, 1, ClipSource::Pattern(1)),
            Clip::new(1152, 96, 1, ClipSource::Pattern(1)),
        ];
        clip_ids(&mut app.state);
        let before = clips(&app.state.session).to_vec();
        let original = app.state.session.project.automation(ch).unwrap().clone();
        let selected = vec![0, 1, 3, 4];
        app.state.playlist.sel = selected.clone();
        app.state.z = vec![Win::Playlist];
        app.shift = true;
        let steps = app.state.session.history.at();
        app.key_on(None, &Key::Character("c".into()), true, false);

        assert_eq!(app.state.session.history.at(), steps + 1);
        assert_eq!(app.state.playlist.sel, selected);
        let after = clips(&app.state.session).to_vec();
        let ClipSource::Channel(unique) = after[0].source else { panic!("automation clone") };
        assert_ne!(unique, ch);
        assert_eq!(after[3].source, ClipSource::Channel(unique));
        assert_eq!(after[2].source, source);
        assert_eq!(after[5].source, ClipSource::Pattern(1));
        assert_eq!(after[1].source, ClipSource::Pattern(2));
        assert_eq!(after[4].source, ClipSource::Pattern(3));
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(old.id.0, new.id.0);
            assert_eq!(*old, Clip { source: old.source, ..*new }, "clip settings and trims");
        }
        let made = app.state.session.project.automation(unique).unwrap();
        assert_eq!(made.targets, [target]);
        assert_eq!(made.points, original.points);
        assert!(made.points.iter().zip(&original.points).all(|(a, b)| a.id.0 != b.id.0));

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Make unique"));
        assert_eq!(clips(&app.state.session), before);
        assert!(app.state.session.project.automation(unique).is_none());
        assert!(app.state.session.project.pattern(2).is_none());
        assert!(app.state.session.project.pattern(3).is_none());
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Make unique"));
        assert_eq!(clips(&app.state.session), after);

        app.state.value_clip = Some(0.25);
        run(&mut app, Cmd::PointPaste(unique, 1));
        let p = &app.state.session.project;
        assert_eq!(p.automation(unique).unwrap().points[1].value, 0.25);
        assert_eq!(p.automation(ch), Some(&original));
        assert_eq!(clips(&app.state.session)[2], before[2]);
    }

    /// A solo belongs to the arrangement it was made in: shown another one, soloing there starts afresh rather than
    /// putting the first arrangement's track states on this one's tracks.
    #[test]
    fn a_solo_stays_with_its_arrangement() {
        use crate::prefs::{set_check, RESTORE_AFTER_SOLO};
        set_check(&RESTORE_AFTER_SOLO, true);
        let mut app = app();
        let s = &mut app.state;
        arr_mut(&mut s.session).tracks[3].enabled = false;
        toggle_solo(s, 0);
        let mut other = s.session.project.arrangement().cloned().expect("an arrangement");
        other.tracks.iter_mut().for_each(|t| t.enabled = true);
        other.number += 1;
        let n = other.number;
        s.session.project.get_mut().arrangements.push(other);
        show_arrangement(s, n);
        toggle_solo(s, 5);
        assert!(arr_mut(&mut s.session).tracks.iter().enumerate().all(|(k, t)| t.enabled == (k == 5)), "a fresh solo of track 5");
        toggle_solo(s, 5);
        assert!(arr_mut(&mut s.session).tracks.iter().all(|t| t.enabled), "this arrangement's own states come back, track 3 on");
    }

    fn sig(pos: u32, num: u8, den: u8) -> TimeMarker {
        TimeMarker { kind: TimeMarker::SIGNATURE, numerator: num, denominator: den, ..TimeMarker::new(pos, &format!("{num}/{den}")) }
    }

    fn lens(s: &State, to: u32) -> Vec<(i32, u32, u32)> {
        Bars::new(&s.session).lines(0, to)
    }

    /// The playlist's bars are the project's (3/8: 144 ticks at PPQ 96), not always four beats; Snap > Bar and the
    /// ruler's bar lines follow, and a time-signature marker of the arrangement starts bars of its own length.
    #[test]
    fn bars_follow_the_time_signature() {
        let mut app = app();
        let s = &mut app.state;
        assert_eq!(lens(s, 800), [(0, 0, 384), (1, 384, 384), (2, 768, 384)], "4/4");
        assert_eq!(snap_ticks(s, Snap::Bar, 0.0), 384);
        // The project's bar: 3 beats of 2 steps = 3/8.
        s.session.project.get_mut().bar = Some((3, 2));
        assert_eq!(snap_ticks(s, Snap::Bar, 0.0), 144);
        assert_eq!(lens(s, 300), [(0, 0, 144), (1, 144, 144), (2, 288, 144)], "3/8");
        let b = Bars::new(&s.session);
        assert_eq!((b.floor(300), b.index(300), b.nearest(200.0), b.nearest(230.0)), (288, 2, 144, 288));
        // The snap itself: the nearest bar line, a quarter-bar unit counted from the bar's start.
        s.playlist.snap = crate::snap::EditorSnap::Grid(Snap::Bar);
        let g = PGeom::new(s, Rect::new(0.0, 0.0, 1000.0, 500.0));
        assert_eq!(snap_place(s, &g, 200.0, false), 144);
        assert_eq!(snap_place(s, &g, 230.0, false), 288);
        assert_eq!(snap_down(s, &g, 300.0, false), 288);
        s.playlist.snap = crate::snap::EditorSnap::Grid(Snap::Step);
        assert_eq!(snap_place(s, &g, 300.0, false), 288 + 24 * 1, "a step counted from the bar's start (12 ticks off is half a step)");
        // 4/4 again, a 3/4 marker at bar 3 (tick 768): its bars are 288 ticks and count on from the 3rd.
        s.session.project.get_mut().bar = None;
        add_marker(&mut s.session, sig(768, 3, 4));
        assert_eq!(lens(s, 1400), [(0, 0, 384), (1, 384, 384), (2, 768, 288), (3, 1056, 288), (4, 1344, 288)]);
        let b = Bars::new(&s.session);
        assert_eq!((b.floor(800), b.index(1100), b.index(100)), (768, 3, 0));
        s.playlist.snap = crate::snap::EditorSnap::Grid(Snap::Bar);
        assert_eq!(snap_place(s, &g, 1000.0, false), 1056);
        // A marker inside a bar cuts it short and starts new bars there; one at 0 sets the first bar.
        s.session.project.get_mut().arrangement_mut().unwrap().markers.clear();
        add_marker(&mut s.session, sig(1000, 3, 4));
        assert_eq!(lens(s, 1290), [(0, 0, 384), (1, 384, 384), (2, 768, 232), (3, 1000, 288), (4, 1288, 288)]);
        s.session.project.get_mut().arrangement_mut().unwrap().markers.clear();
        add_marker(&mut s.session, sig(0, 5, 8));
        assert_eq!(lens(s, 500)[0], (0, 0, 240));
    }

    #[test]
    fn bar_snap_uses_both_sides_of_a_signature_change() {
        let mut app = app();
        let s = &mut app.state;
        add_marker(&mut s.session, sig(1000, 7, 4));
        s.playlist.snap = EditorSnap::Grid(Snap::Bar);
        let g = PGeom::new(s, Rect::new(0.0, 0.0, 1000.0, 500.0));
        assert_eq!(snap_down(s, &g, 1500.0, false), 1000);
        assert_eq!(snap_edge(s, &g, 768, 260.0, false, &[]), 232);
        arr_mut(&mut s.session).clips = vec![
            Clip::new(960, 24, 0, ClipSource::Pattern(1)),
            Clip::new(1610, 24, 0, ClipSource::Pattern(1)),
        ];
        assert_eq!(quantize_starts(s), "Quick quantize: moved 2 clip starts");
        assert_eq!(clips(&s.session).iter().map(|c| c.position).collect::<Vec<_>>(), [1000, 1672]);
    }

    #[test]
    fn consolidate_checks_sources_and_commits_as_one_edit() {
        let mut app = app();
        let root = std::env::temp_dir().join(format!("lemon-consolidate-placement-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("sample.wav");
        let s = &mut app.state;
        let a = arr_mut(&mut s.session);
        a.clips = vec![
            Clip::new(0, 96, 0, ClipSource::Pattern(1)),
            Clip::new(0, 96, 1, ClipSource::Pattern(1)),
        ];
        a.tracks[2].link = os_model::TrackLink::audio(1);
        clip_ids(s);
        let used = [clips(&s.session)[0].id.0];
        assert!(consolidate_place(s, 0, 96, &used, &root.join("missing.wav")).contains("could not read back"));
        assert!(clips(&s.session).iter().all(|c| !c.muted));
        let mut writer = std::fs::File::create(&file).unwrap();
        os_engine::wav::write_f32_stereo(&mut writer, 44100, &vec![0.125; 2 * 22_050]).unwrap();
        drop(writer);
        assert!(consolidate_place(s, 0, 96, &used, &file).starts_with("Consolidated to"));
        let result = clips(&s.session);
        assert_eq!(result.len(), 3);
        assert!(result[0].muted && !result[1].muted && !result[2].muted);
        assert_eq!(result[2].track, 3);
        assert_eq!(s.session.project.channels.last().unwrap().mixer_track, 0);
        assert!(!s.session.project.channels.last().unwrap().misc.main_pitch);
        crate::history_ui::undo(s);
        assert_eq!(clips(&s.session).len(), 2);
        assert!(clips(&s.session).iter().all(|c| !c.muted));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn playlist_consolidate_range_keeps_the_full_intersection_and_avoids_locked_rows() {
        let mut app = app();
        let root = std::env::temp_dir().join(format!("lemon-consolidate-range-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let s = &mut app.state;
        s.session.path = Some(root.join("Range.lemon"));
        let channel = s.session.project.channels[0].index;
        s.session.project.get_mut().patterns[0].notes.push(os_model::Note::step(channel, 0));
        let a = arr_mut(&mut s.session);
        a.clips = vec![
            Clip::new(20, 96, 0, ClipSource::Pattern(1)),
            Clip::new(0, 192, 1, ClipSource::Pattern(1)),
            Clip::new(200, 96, 2, ClipSource::Pattern(1)),
        ];
        a.tracks[1].enabled = false;
        a.tracks[3].clip_lock = Some(ClipSource::Pattern(1));
        a.tracks[4].enabled = false;
        a.tracks[5].locked = true;
        s.playlist.range = Some((60, 70));

        assert_eq!(consolidate(&mut app), "Consolidating...");
        let start = std::time::Instant::now();
        while app.state.session.export.is_some() {
            assert!(start.elapsed() < std::time::Duration::from_secs(20), "consolidation did not finish");
            app.export_tick();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let clips = clips(&app.state.session);
        assert!(clips[0].muted);
        assert!(!clips[1].muted && !clips[2].muted);
        assert_eq!((clips[3].position, clips[3].length, clips[3].track), (20, 96, 6));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn playlist_export_stops_between_tracks_if_the_project_changes() {
        let mut app = app();
        let p = Box::new((*app.state.session.project).clone());
        let path = app.state.session.path.clone();
        app.state.session.project.get_mut().channels.swap(0, 1);
        let root = std::env::temp_dir().join(format!("lemon-stem-moved-{}", std::process::id()));
        let stems = crate::export::PlaylistStems::new(&root, "Project").unwrap();
        let finished = stems.staging_dir().join("01 Track 1.wav");
        std::fs::write(&finished, b"rendered before the project changed").unwrap();
        let pending = Render::Tracks {
            todo: vec![(1, "Track 2".into())],
            project: p.clone(),
            before: p,
            path,
            end: 96,
            stems,
            cancelled: false,
        };

        app.playlist_render_done(pending, Ok((0.5, vec![finished])));
        assert!(app.state.message.as_deref().unwrap().contains("Stem files were discarded"));
        assert!(app.playlist_render.is_none());
        assert!(app.state.session.export.is_none());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn playlist_consolidate_leaves_a_recreated_source_unmodified_after_render() {
        let mut app = app();
        let s = &mut app.state;
        arr_mut(&mut s.session).clips = vec![Clip::new(0, 96, 0, ClipSource::Pattern(1))];
        clip_ids(s);
        let used = vec![clips(&s.session)[0].id.0];
        let before = Box::new((*s.session.project).clone());
        let path = s.session.path.clone();
        arr_mut(&mut s.session).clips[0].id = os_model::Id::NONE;
        clip_ids(s);
        assert_ne!(clips(&s.session)[0].id.0, used[0]);
        let pending = Render::Consolidate { a: 0, b: 96, used, before, path };

        app.playlist_render_done(pending, Ok((0.5, vec![PathBuf::from("compiled.wav")])));
        assert!(app.state.message.as_deref().unwrap().starts_with("Project changed"));
        assert!(!clips(&app.state.session)[0].muted);
    }

    #[test]
    fn playlist_select_menu_shortcuts_match_the_actions() {
        use crate::keys::{Key, NamedKey};

        let mut app = app();
        arr_mut(&mut app.state.session).clips = vec![
            Clip::new(20, 50, 0, ClipSource::Pattern(1)),
            Clip::new(30, 50, 1, ClipSource::Pattern(2)),
            Clip::new(70, 50, 2, ClipSource::Pattern(1)),
        ];
        app.state.playlist.source = Some(ClipSource::Pattern(1));
        run(&mut app, Cmd::SelectSource);
        assert_eq!(app.state.playlist.sel, [0, 2]);
        assert!(key(&mut app, &Key::Named(NamedKey::Enter), true, false));
        assert_eq!(app.state.playlist.range, Some((20, 120)));
        assert!(!app.state.session.transport.playing());
    }

    #[test]
    fn playlist_consolidate_preserves_a_clip_whose_host_is_unavailable() {
        let mut app = app();
        let s = &mut app.state;
        let ch = &mut s.session.project.get_mut().channels[0];
        ch.kind = ChannelKind::Plugin;
        ch.plugin = Some("Unavailable instrument".into());
        let index = ch.index;
        s.session.project.get_mut().patterns[0].notes.push(os_model::Note::step(index, 0));
        arr_mut(&mut s.session).clips = vec![Clip::new(0, 96, 0, ClipSource::Pattern(1))];
        s.playlist.sel = vec![0];

        assert!(consolidate(&mut app).contains("unavailable"));
        assert!(export_tracks(&mut app).contains("unavailable"));
        assert!(app.state.session.export.is_none());
        assert!(!clips(&app.state.session)[0].muted);
    }

    #[test]
    fn chopping_at_the_grid_keeps_captured_audio_at_its_source_boundaries() {
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-clocked-chop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let recorded = dir.join("Clocked take.wav");
        write_measured_take(&recorded, RATE);
        let ordinary = dir.join("Ordinary.wav");
        let samples = (0..RATE).flat_map(|frame| [0.2 + frame as f32 / 1_000_000.0; 2]).collect::<Vec<_>>();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&ordinary).unwrap(), RATE, &samples).unwrap();

        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let take = add_audio_clip(&mut app.state, recorded.to_str().unwrap(), 0, 96).unwrap();
        assert!(preserve_timeline_length(&mut app.state.session, take, 192));
        let clip = &mut arr_mut(&mut app.state.session).clips[take];
        clip.set_fade_in(Some((2.0, 0.1)));
        clip.set_fade_out(Some((3.0, -0.2)));
        clip.recording = Some(os_model::RecordingTake { group: 11, lane: 2 });
        let normal = add_audio_clip(&mut app.state, ordinary.to_str().unwrap(), 1, 384).unwrap();
        assert_eq!(clips(&app.state.session)[normal].length, 192);
        crate::control_ui::settle_ids(&mut app.state);
        let before = clips(&app.state.session).to_vec();
        let steps = app.state.session.history.done();
        let render = |app: &App| {
            let project = crate::rack::play_project(&app.state);
            let mut engine = os_engine::Engine::new(&project, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 576);
            engine.render_all(512)
        };
        let at = |tick: usize| tick * 250 * 2;
        let original = render(&app);
        assert_eq!(original[at(96) - 2], 0.0);
        assert!((original[at(192)] - 0.34).abs() < 1e-5);

        app.state.playlist.snap = EditorSnap::Grid(Snap::Beat);
        app.state.playlist.sel = vec![take, normal];
        let menu = clip_menu(&app.state, take, 0.0, 0.0);
        let command = menu.items.iter().find(|item| item.label == "Chop at grid").unwrap().cmd.clone();
        assert_eq!(run(&mut app, command).as_deref(), Some("Chopped at 2 grid lines"));
        let chopped = render(&app);
        assert!((chopped[at(192)] - original[at(192)]).abs() < 1e-5, "tick 192 must start at captured frame 24000, heard {}", chopped[at(192)]);
        assert!((chopped[at(192) - 2] - original[at(192) - 2]).abs() < 1e-5);
        assert_eq!(chopped[at(96) - 2], 0.0);
        assert_eq!(chopped[at(240)], 0.0, "the recorded audio ends after its original 36000 source frames");
        assert_eq!(&chopped[at(384)..at(576)], &original[at(384)..at(576)], "ordinary audio is unchanged");

        let pieces = clips(&app.state.session).to_vec();
        assert_eq!(pieces.len(), 4);
        assert_eq!(app.state.playlist.sel, [0, 1, 2, 3]);
        assert_eq!(app.state.session.history.done(), steps + 1);
        let geometry = |c: &Clip| (c.position, c.length, c.timeline_length, c.window);
        assert_eq!(geometry(&pieces[0]), (96, 96, Some(96), Some((0.0, 500.0))));
        assert_eq!(geometry(&pieces[1]), (192, 96, Some(96), Some((500.0, 750.0))));
        assert_eq!(geometry(&pieces[2]), (384, 96, None, Some((0.0, 500.0))));
        assert_eq!(geometry(&pieces[3]), (480, 96, None, Some((500.0, 1000.0))));
        assert_eq!((pieces[0].id.0, pieces[2].id.0), (before[0].id.0, before[1].id.0));
        let mut ids = pieces.iter().map(|c| c.id.0).collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4);
        assert!(!ids.contains(&0));
        assert_eq!((pieces[0].recording, pieces[1].recording), (before[0].recording, before[0].recording));
        assert_eq!((pieces[0].fade_in(), pieces[0].fade_out(), pieces[1].fade_in(), pieces[1].fade_out()),
            (before[0].fade_in(), None, None, before[0].fade_out()));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Chop clips"));
        assert_eq!(clips(&app.state.session), before);
        assert_eq!(render(&app), original);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Chop clips"));
        assert_eq!(clips(&app.state.session), pieces);

        let path = dir.join("Chopped takes.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let reopen = |path: &Path| {
            let mut opened = self::app();
            crate::project_io::open_headless(&mut opened.state.session, path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while opened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
                crate::project_io::host_tick(&mut opened.state.session);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(opened.state.session.loading.is_none());
            opened
        };
        let mut reopened = reopen(&path);
        let saved = clips(&reopened.state.session);
        for piece in &pieces {
            let retained = saved.iter().find(|clip| clip.id.0 == piece.id.0).unwrap();
            assert_eq!(geometry(retained), geometry(piece));
            assert_eq!(retained.recording, piece.recording);
            let name = |app: &App, clip: &Clip| channel_of(&app.state.session, match clip.source {
                ClipSource::Channel(ch) => ch,
                _ => panic!("audio source"),
            }).unwrap().name.clone();
            assert_eq!(name(&reopened, retained), name(&app, piece));
        }
        assert_eq!(render(&reopened), chopped);
        let saved_pieces = saved.to_vec();
        let merge = |app: &mut App, source| {
            app.state.playlist.sel = clips(&app.state.session).iter().enumerate()
                .filter_map(|(index, clip)| (clip.source == source).then_some(index)).collect();
            let options = options_menu(&app.state, 0.0, 0.0);
            let command = options.items.iter().flat_map(|item| &item.children)
                .find(|item| item.label == "Merge selected clips").unwrap().cmd.clone();
            assert_eq!(run(app, command).as_deref(), Some("Merged 2 clips"));
        };

        let merge_step = reopened.state.session.history.done();
        merge(&mut reopened, before[0].source);
        fit_audio(&mut reopened.state.session);
        let joined = clips(&reopened.state.session)[reopened.state.playlist.sel[0]];
        assert_eq!(geometry(&joined), (96, 192, Some(192), Some((0.0, 750.0))), "Merge restores the full captured musical span");
        assert_eq!((joined.id.0, joined.source, joined.recording), (before[0].id.0, before[0].source, before[0].recording));
        assert_eq!((joined.fade_in(), joined.fade_out()), (before[0].fade_in(), before[0].fade_out()));
        let grid = Rect::new(0.0, 0.0, 800.0, 400.0);
        let geom = PGeom::new(&reopened.state, grid);
        assert_eq!(geom.body(&joined), geom.body(&before[0]));
        assert_eq!(clip_to_src(&reopened.state.session, &joined, 1.0), clip_to_src(&app.state.session, &before[0], 1.0));
        assert_eq!(reopened.state.session.history.done(), merge_step + 1);
        assert_eq!(render(&reopened), original);
        assert_eq!(crate::history_ui::undo(&mut reopened.state).as_deref(), Some("Merge clips"));
        assert_eq!(clips(&reopened.state.session), saved_pieces);
        assert_eq!(render(&reopened), chopped);
        assert_eq!(crate::history_ui::redo(&mut reopened.state).as_deref(), Some("Merge clips"));
        assert_eq!(render(&reopened), original);
        merge(&mut reopened, before[1].source);
        fit_audio(&mut reopened.state.session);
        let unmeasured = clips(&reopened.state.session)[reopened.state.playlist.sel[0]];
        assert_eq!(geometry(&unmeasured), (384, 192, None, Some((0.0, 1000.0))));
        assert_eq!(render(&reopened), original);
        let joined_project = dir.join("Rejoined takes.lemon");
        crate::project_io::save(&mut reopened.state.session, &joined_project).0.unwrap();
        let mut saved_join = reopen(&joined_project);
        fit_audio(&mut saved_join.state.session);
        let retained = clips(&saved_join.state.session).iter().find(|clip| clip.id.0 == joined.id.0).unwrap();
        assert_eq!(geometry(retained), geometry(&joined));
        assert_eq!(retained.recording, joined.recording);
        assert_eq!(render(&saved_join), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn playlist_chop_and_merge_use_signature_boundaries_and_keep_the_source() {
        let mut app = app();
        let s = &mut app.state;
        add_marker(&mut s.session, sig(500, 3, 4));
        s.playlist.snap = EditorSnap::Grid(Snap::Bar);
        s.playlist.sel = vec![0];
        arr_mut(&mut s.session).clips = vec![Clip::new(0, 900, 0, ClipSource::Pattern(1))];

        assert_eq!(chop_clips(s, None), "Chopped at 3 grid lines");
        let chopped = clips(&s.session).to_vec();
        assert_eq!(chopped.iter().map(|c| c.position).collect::<Vec<_>>(), [0, 384, 500, 788]);
        let ids = chopped.iter().map(|c| c.id.0).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids.len(), 4);
        assert!(!ids.contains(&0));

        assert_eq!(merge_clips(&mut app), "Merged 4 clips");
        let s = &mut app.state;
        let merged = clips(&s.session);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].length, 900);
        assert_eq!(merged[0].source, ClipSource::Pattern(1));
        assert_eq!(merged[0].window, Some((0.0, 900.0)));
        crate::history_ui::undo(s);
        assert_eq!(clips(&s.session), chopped);
    }

    #[test]
    fn playlist_merges_pattern_notes_and_events_at_their_song_positions() {
        let mut app = app();
        let s = &mut app.state;
        let ch = s.session.project.channels[0].index;
        let pat = os_model::Pattern {
            number: 2,
            notes: vec![os_model::Note { position: 15, length: 10, ..os_model::Note::step(ch, 0) }],
            controls: vec![os_model::ControlPoint::new(10, ch, os_model::ControlPoint::PAN, 6400)],
            ..Default::default()
        };
        s.session.project.get_mut().patterns.push(pat);
        s.session.project.get_mut().patterns[0].notes.push(os_model::Note::step(ch, 0));
        let first = Clip { window: Some((0.0, 96.0)), ..Clip::new(10, 96, 0, ClipSource::Pattern(1)) };
        let second = Clip { window: Some((5.0, 101.0)), ..Clip::new(200, 96, 0, ClipSource::Pattern(2)) };
        arr_mut(&mut s.session).clips = vec![first, second];
        s.playlist.sel = vec![0, 1];

        assert_eq!(merge_clips(&mut app), "Merged 2 clips");
        let s = &mut app.state;
        let ClipSource::Pattern(number) = clips(&s.session)[0].source else { panic!("pattern") };
        let p = s.session.project.pattern(number).unwrap();
        assert_ne!(number, 1);
        assert_ne!(number, 2);
        assert_eq!(p.notes.iter().map(|n| n.position).collect::<Vec<_>>(), [0, 200]);
        assert_eq!(p.controls[0].position, 195);
        crate::history_ui::undo(s);
        assert_eq!(clips(&s.session), [first, second]);
        assert!(s.session.project.pattern(number).is_none());
    }

    #[test]
    fn playlist_track_height_affects_geometry_undo_and_reopen() {
        let mut studio = app();
        let s = &mut studio.state;
        arr_mut(&mut s.session);
        assert_eq!(set_track_height(s, 0, 90), None);
        assert_eq!(set_track_height(s, 1, 28), None);
        let rows = Rows::new(s);
        assert_eq!((rows.height(0), rows.height(1), rows.top(2)), (90.0, 28.0, 118.0));
        assert!(!rows.strip(1), "a compact row is still a regular row");
        assert_eq!(rows.at(110.0), 1);
        let g = PGeom::new(s, Rect::new(0.0, 0.0, 800.0, 400.0));
        assert_eq!(g.clip_rect(&Clip::new(0, 96, 1, ClipSource::Pattern(1))).h, 25.0);
        assert!(crate::history_ui::undo(s).is_some());
        assert_eq!(Rows::new(s).height(1), ROW_H);
        assert!(crate::history_ui::redo(s).is_some());
        assert_eq!(Rows::new(s).height(1), 28.0);

        let root = std::env::temp_dir().join(format!("lemon-track-heights-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Heights.lemon");
        crate::project_io::save(&mut s.session, &file).0.expect("save");
        let mut reopened = app();
        crate::project_io::open_headless(&mut reopened.state.session, &file).expect("reopen");
        assert_eq!(Rows::new(&reopened.state).height(0), 90.0);
        assert_eq!(Rows::new(&reopened.state).height(1), 28.0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn playlist_fade_and_gain_commands_edit_clip_record_fields() {
        let mut app = app();
        let s = &mut app.state;
        let ch = s.session.project.channels[0].index;
        arr_mut(&mut s.session).clips = vec![Clip::new(0, 192, 0, ClipSource::Channel(ch))];
        run(&mut app, Cmd::SetClipHandle(0, Handle::FadeIn, 120.0));
        run(&mut app, Cmd::SetClipHandle(0, Handle::TensionIn, 2.0));
        run(&mut app, Cmd::SetClipHandle(0, Handle::Gain, -6.0));
        let clip = clips(&app.state.session)[0];
        assert_eq!(clip.fade_in(), Some((120.0, 2.0)));
        assert!((clip.gain() - 0.501187).abs() < 1e-5);
        crate::history_ui::undo(&mut app.state);
        assert_eq!(clips(&app.state.session)[0].gain(), 1.0);
        assert_eq!(clips(&app.state.session)[0].fade_in(), Some((120.0, 2.0)));
    }

    #[test]
    fn fallback_sampler_stops_at_the_saved_source_end_of_a_pinned_take() {
        const RATE: u32 = 48_000;
        const STARTS: [u32; 3] = [0, 144, 288];
        const SPAN: u32 = 108;
        const TRIMMED_FRAMES: usize = 12_000;
        let dir = std::env::temp_dir().join(format!("lemon-take-source-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app();
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 72;
        app.state.session.project.get_mut().auto_crossfades = Some(false);
        let mut indexes = Vec::new();
        for (row, tick) in STARTS.into_iter().enumerate() {
            let source = dir.join(format!("Take {row}.wav"));
            write_measured_take_span(&source, RATE, 193);
            let index = add_audio_clip(&mut app.state, source.to_str().unwrap(), row as u16, tick).unwrap();
            if row < 2 {
                assert!(preserve_timeline_length(&mut app.state.session, index, SPAN));
                let clip = &mut arr_mut(&mut app.state.session).clips[index];
                clip.window = Some((100.0, 750.0));
                clip.recording = Some(os_model::RecordingTake { group: row as u32 + 1, lane: 1 });
                if row == 1 {
                    let ClipSource::Channel(channel) = clip.source else { panic!("audio take") };
                    let sound = &mut app.state.session.project.get_mut().channels[usize::from(channel)].sound;
                    sound.fx.flags |= os_model::SampleFx::REVERSE;
                    sound.start_offset_bits = 0.125f64.to_bits();
                }
            }
            indexes.push(index);
        }
        crate::control_ui::settle_ids(&mut app.state);
        let new_engine = |app: &App| os_engine::Engine::new(&crate::rack::play_project(&app.state),
            &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
        let play = |app: &App| {
            let mut engine = new_engine(app);
            engine.set_span(0, 432);
            engine.render_all(512)
        };
        let before = play(&app);
        let steps = app.state.session.history.done();
        arr_edit(&mut app.state, ARRANGER_EDIT, |s| {
            for &index in &indexes[..2] {
                arr_mut(&mut s.session).clips[index].window = Some((100.0, 350.0));
            }
        });
        let after = play(&app);
        assert_eq!(after.len(), before.len());
        for (row, start) in [0, 48_000].into_iter().enumerate() {
            let prefix = 2 * start..2 * (start + TRIMMED_FRAMES);
            let trimmed = 2 * (start + TRIMMED_FRAMES)..2 * (start + 36_000);
            assert_eq!(&after[prefix.clone()], &before[prefix]);
            let expected_first = if row == 0 { 0.148 } else { 0.36809 };
            assert!((after[2 * start] - expected_first).abs() < 1e-5);
            assert!(before[trimmed.start] > 0.1);
            assert!(after[trimmed.clone()].iter().all(|&sample| sample == 0.0),
                "take {row} still audible at its source end: {}", after[trimmed.start]);
        }
        assert_eq!(&after[2 * 36_000..2 * 48_000], &before[2 * 36_000..2 * 48_000]);
        assert_eq!(&after[2 * 84_000..], &before[2 * 84_000..]);
        assert!(after[2 * 96_000] > 0.09);
        for start in STARTS[..2].iter().copied().map(u64::from) {
            let mut engine = new_engine(&app);
            engine.set_span(start + 40, start + 48);
            let skipped = engine.render_all(512);
            assert!(!skipped.is_empty());
            assert!(skipped.iter().all(|&sample| sample == 0.0));
        }
        assert_eq!(app.state.session.history.done(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(play(&app), before);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(ARRANGER_EDIT));
        assert_eq!(play(&app), after);

        let path = dir.join("Source ends.lemon");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        for &index in &indexes[..2] {
            let clip = clips(&reopened.state.session)[index];
            assert_eq!((clip.timeline_length, clip.window), (Some(SPAN), Some((100.0, 350.0))));
        }
        assert_eq!(play(&reopened), after);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn playlist_reverses_the_audible_trim_with_a_sampler_start_offset() {
        fn render(s: &State, hosted: bool, from: u64) -> Vec<f32> {
            let mut library = os_engine::SampleLibrary::default();
            if hosted {
                library.length_reader = Some(lemon_sampler::stream::length);
            }
            let instruments = if hosted { s.session.plugins.instruments() } else { Vec::new() };
            for (_, instrument) in &instruments {
                instrument.lock().unwrap().reset();
            }
            // Match the offline engine's blocking reads so a streamed source sounds its actual frames.
            struct StreamExport;
            impl Drop for StreamExport {
                fn drop(&mut self) {
                    lemon_sampler::stream::export_finished();
                }
            }
            lemon_sampler::stream::export_started();
            let _export = StreamExport;
            let mut engine = os_engine::Engine::with_instruments(
                &crate::rack::play_project(s),
                &mut library,
                48_000,
                os_engine::PlayMode::Song,
                &instruments,
            );
            engine.set_span(from, 48);
            engine.render_all(512).into_iter().step_by(2).collect()
        }

        let root = std::env::temp_dir().join(format!("lemon-reverse-offset-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("ramp.wav");
        let audio: Vec<f32> = (0..48_000).flat_map(|i| [0.1 + i as f32 / 60_000.0; 2]).collect();
        let mut file = std::fs::File::create(&path).unwrap();
        os_engine::wav::write_f32_stereo(&mut file, 48_000, &audio).unwrap();
        drop(file);

        for (hosted, boost) in [(false, 0), (true, 0), (true, 4)] {
            let mut studio = app();
            let s = &mut studio.state;
            s.set_tempo(120.0);
            let i = add_audio_clip(s, &path.to_string_lossy(), 0, 0).unwrap();
            let clip = &mut arr_mut(&mut s.session).clips[i];
            clip.window = Some((125.0, 375.0));
            clip.length = 48;
            let row = audio_clip_row(&s.session, &clips(&s.session)[i]).unwrap();
            let sound = &mut s.session.project.get_mut().channels[row].sound;
            sound.start_offset_bits = 0.375f64.to_bits();
            sound.fx.boost = boost;
            if hosted {
                s.session.plugins.available = crate::plugins::builtin();
                s.session.plugins.set_rate(48_000);
                assert!(crate::loading::sync_samplers(&mut s.session, None));
                assert!(s.session.plugins.instruments().iter().any(|(r, _)| *r == row));
            }
            let forward = render(s, hosted, 0);
            let continued = render(s, hosted, 24);
            let expected = 0.51667 * (1.0 + f32::from(boost) / 16.0);
            assert!((forward[1000] - expected).abs() < 0.025, "offset is audible ({hosted}, boost {boost}): {}", forward[1000]);
            assert!((continued[1000] - forward[7000]).abs() < 0.01, "seek keeps the audible offset");
            let (id, mut playback) = clip_playback(s, i).unwrap();
            playback.reversed = true;
            edit_clip_playback(s, id, playback).unwrap();

            let clip = &clips(&s.session)[i];
            assert_eq!(clip.window, Some((250.0, 500.0)));
            let copy = audio_clip_row(&s.session, clip).unwrap();
            assert_ne!(row, copy);
            assert_eq!(s.session.project.channels[row].sound.start_offset(), 0.375);
            assert_eq!(s.session.project.channels[copy].sound.start_offset(), 0.0);
            if hosted {
                assert!(crate::loading::sync_samplers(&mut s.session, None));
                assert!(s.session.plugins.instruments().iter().any(|(r, _)| *r == copy));
            }
            let reversed = render(s, hosted, 0);
            for i in (512..11_488).step_by(128) {
                assert!((reversed[i] - forward[11_999 - i]).abs() < 0.005,
                    "reversed frame {i} with hosted={hosted}: {} vs {}", reversed[i], forward[11_999 - i]);
            }
            playback.reversed = false;
            edit_clip_playback(s, id, playback).unwrap();
            assert_eq!(clips(&s.session)[i].window, Some((500.0, 750.0)));
            let restored = render(s, hosted, 0);
            assert!((restored[1000] - forward[1000]).abs() < 0.005, "reversing twice preserves the original segment");
            crate::history_ui::undo(s);
            assert!(clip_playback(s, i).unwrap().1.reversed);
            crate::history_ui::undo(s);
            assert_eq!(clips(&s.session)[i].window, Some((125.0, 375.0)));
            assert_eq!(audio_clip_row(&s.session, &clips(&s.session)[i]), Some(row));
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn playlist_explains_why_a_processed_trim_cannot_be_reversed() {
        let mut studio = app();
        let s = &mut studio.state;
        let ch = &mut s.session.project.get_mut().channels[0];
        ch.kind = ChannelKind::AudioClip;
        ch.sound.fx.fade_in = 64;
        let source = ClipSource::Channel(ch.index);
        let mut clip = Clip::new(0, 12, 0, source);
        clip.window = Some((10.0, 20.0));
        arr_mut(&mut s.session).clips.push(clip);
        clip_ids(s);
        let (id, mut playback) = clip_playback(s, 0).unwrap();
        playback.reversed = true;
        let before = (*s.session.project).clone();
        assert!(edit_clip_playback(s, id, playback).unwrap_err().contains("sample preprocessing"));
        assert_eq!(*s.session.project, before);
    }

    #[test]
    fn playlist_clip_properties_edit_only_one_instance_and_reopen() {
        use crate::dialog::DHit;
        use crate::keys::{Key, NamedKey};
        use crate::project_forms::FHit;

        let mut app = app();
        let root = std::env::temp_dir().join(format!("lemon-clip-properties-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let sample = root.join("sample.wav");
        let mut bytes = std::fs::File::create(&sample).unwrap();
        os_engine::wav::write_f32_stereo(&mut bytes, 44100, &vec![0.25; 2 * 44100]).unwrap();
        drop(bytes);
        let ch = add_audio_clip(&mut app.state, &sample.to_string_lossy(), 0, 0).expect("audio");
        let s = &mut app.state;
        let source = clips(&s.session)[ch].source;
        let a = arr_mut(&mut s.session);
        a.clips[0].window = Some((100.0, 400.0));
        a.clips.push(Clip::new(192, 192, 0, source));
        a.tracks[0].clip_lock = Some(source);
        a.tracks[2].link = os_model::TrackLink::audio(2);

        run(&mut app, Cmd::ClipProperties(0));
        app.dialog_key(&Key::Character("700".into()), false, false);
        app.dialog_key(&Key::Named(NamedKey::Tab), false, false);
        app.dialog_key(&Key::Character("-75".into()), false, false);
        app.dialog_click(DHit::Form(FHit::Check(0)));
        app.dialog_click(DHit::Form(FHit::Main));
        assert!(app.state.dialogs.is_empty());

        let expected = AudioClipPlayback { pitch: 700, pan: -0.75, reversed: true };
        let s = &mut app.state;
        assert_eq!(clip_playback(s, 0).unwrap().1, expected);
        assert_eq!(clip_playback(s, 1).unwrap().1, AudioClipPlayback { pitch: 0, pan: 0.0, reversed: false });
        assert_ne!(clips(&s.session)[0].source, source);
        assert_eq!(clips(&s.session)[0].window, Some((600.0, 900.0)));
        crate::history_ui::undo(s);
        assert_eq!(clips(&s.session)[0].source, source);
        assert_eq!(clips(&s.session)[0].window, Some((100.0, 400.0)));
        crate::history_ui::redo(s);
        assert_eq!(clip_playback(s, 0).unwrap().1, expected);

        let project = root.join("Properties.lemon");
        crate::project_io::save(&mut s.session, &project).0.expect("save");
        let reopened = os_flp::FlpFile::parse(&std::fs::read(&project).unwrap()).unwrap();
        let p = os_flp::project::load(&reopened).unwrap();
        let c = &p.arrangement().unwrap().clips[0];
        let ClipSource::Channel(ch) = c.source else { panic!("audio clip") };
        assert_eq!(AudioClipPlayback::of(p.channel(ch).unwrap()), expected);
        assert_eq!(c.window, Some((600.0, 900.0)));
        let grid = Rect::new(0.0, 0.0, 800.0, 400.0);
        let initial = clips(&s.session)[0];
        let geometry = PGeom::new(s, grid);
        let x0 = geometry.x_of(initial.position as f32);
        let y0 = geometry.y_of(initial.track) + 5.0;
        let y2 = geometry.y_of(2) + 5.0;
        let x1 = geometry.x_of(12.0);
        arr_begin(s, ARRANGER_EDIT);
        let trim = PlDrag::ResizeL { x0, orig: vec![(0, initial)] };
        app.alt = true;
        app.mouse = (x1, y0);
        drag_move(&mut app, trim.clone(), grid);
        drag_end(&mut app, trim, grid);
        let s = &mut app.state;
        let trimmed = clips(&s.session)[0];
        assert_eq!(trimmed.position, 12);
        assert!(trimmed.window.unwrap().0 > 600.0);
        assert_eq!(clip_playback(s, 0).unwrap().1, expected);
        arr_begin(s, ARRANGER_EDIT);
        let move_clip = PlDrag::Move { x0: x1, y0, orig: vec![(0, trimmed)], fresh: false };
        app.mouse = (x1, y2);
        drag_move(&mut app, move_clip.clone(), grid);
        drag_end(&mut app, move_clip, grid);
        let s = &app.state;
        assert_eq!(clips(&s.session)[0].track, 2);
        assert_eq!(clips(&s.session)[0].window, trimmed.window);
        let row = audio_clip_row(&s.session, &clips(&s.session)[0]).unwrap();
        assert_eq!(s.session.project.channels[row].mixer_track, 2);
        assert_eq!(clip_playback(s, 0).unwrap().1, expected);
        assert_eq!(track_info(&s.session, 0).unwrap().clip_lock, Some(source));
        let _ = std::fs::remove_dir_all(root);
    }

    /// The clip brush (issue #381, as FL draws): a clicked clip is the template of the next clips of its source, its
    /// window, fades and gain too, not its mute, group or selection; a resized clip, as it ends up, is one too. Picking
    /// its source in the picker keeps only its length and window, and another source's clip is drawn fresh.
    #[test]
    fn drawn_clips_copy_the_last_clicked_clip() {
        let mut app = app();
        let grid = Rect::new(0.0, 0.0, 1000.0, 500.0);
        let s = &mut app.state;
        let ch = s.session.project.channels[1].index;
        let audio = ClipSource::Channel(ch);
        let mut t = Clip { window: Some((200.0, 1584.0)), muted: true, ..Clip::new(0, 288, 0, audio) };
        t.set_fade_in(Some((300.0, -4.8)));
        t.set_fade_out(Some((250.0, 0.0)));
        t.set_gain(1.3);
        t.set_group(2);
        t.raw[19] |= CLIP_SELECTED;
        let p = Clip { window: Some((96.0, 288.0)), ..Clip::new(0, 192, 2, ClipSource::Pattern(1)) };
        arr_mut(&mut s.session).clips = vec![t, p];
        s.playlist.tool = PlTool::Draw;
        let g = PGeom::new(s, grid);
        let bar = g.bar_w;
        let press = |app: &mut App, x: f32, y: f32| {
            app.mouse = (x, y);
            press_grid(app, grid, false);
            if let Some(Drag::Pl(d)) = app.drag.take() {
                drag_end(app, d, grid);
            }
            clips(&app.state.session).len() - 1
        };
        let on = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let empty = |track: u16| (bar * 4.0 + 2.0, g.y_of(track) + 4.0);

        let (x, y) = on(g.clip_rect(&t));
        press(&mut app, x, y);
        assert_eq!(app.state.playlist.source, Some(audio), "the clicked clip's source is current");
        let (x, y) = empty(1);
        let n = press(&mut app, x, y);
        let c = clips(&app.state.session)[n];
        assert_eq!((c.source, c.track, c.length, c.window), (audio, 1, 288, Some((200.0, 1584.0))), "its length and window");
        assert_eq!((c.fade_in(), c.fade_out(), c.gain()), (t.fade_in(), t.fade_out(), 1.3), "its fades and gain");
        assert!(!c.muted && c.group() == 0 && c.raw[19] & CLIP_SELECTED == 0, "not its mute, group or selection");
        assert_eq!(c.position, 4 * ref_bar(&app.state.session));

        // A clip showing its whole pattern: the clips drawn after the pattern grew show all of it as well.
        let whole = Clip::new(0, source_len(&app.state.session, ClipSource::Pattern(1)), 7, ClipSource::Pattern(1));
        arr_mut(&mut app.state.session).clips.push(whole);
        let (x, y) = on(g.clip_rect(&whole));
        press(&mut app, x, y);
        let two = 2 * ref_bar(&app.state.session).max(whole.length);
        let pat = app.state.session.project.get_mut().patterns.iter_mut().find(|p| p.number == 1).expect("pattern 1");
        pat.length = Some(two);
        let (x, y) = empty(8);
        let n = press(&mut app, x, y);
        assert_eq!(clips(&app.state.session)[n].length, two, "the pattern's new length");
        arr_mut(&mut app.state.session).clips.truncate(3);

        let (x, y) = on(g.clip_rect(&p));
        press(&mut app, x, y);
        let (x, y) = empty(3);
        let n = press(&mut app, x, y);
        let c = clips(&app.state.session)[n];
        assert_eq!((c.source, c.length, c.window), (ClipSource::Pattern(1), 192, Some((96.0, 288.0))), "a pattern clip's window");

        // The picker: the brush's source keeps its length and window; another source is drawn whole.
        pick_source(&mut app.state, audio);
        assert_eq!(app.state.playlist.brush, None, "another source's pick drops the brush");
        let (x, y) = empty(4);
        let n = press(&mut app, x, y);
        let c = clips(&app.state.session)[n];
        assert_eq!((c.length, c.window), (source_len(&app.state.session, audio), None), "a fresh clip");
        let (x, y) = on(g.clip_rect(&clips(&app.state.session)[2]));
        press(&mut app, x, y);
        pick_source(&mut app.state, audio);
        let (x, y) = empty(5);
        let n = press(&mut app, x, y);
        let c = clips(&app.state.session)[n];
        assert_eq!((c.length, c.window), (288, Some((200.0, 1584.0))), "the same source's pick keeps the length and window");
        assert_eq!((c.fade_in(), c.fade_out()), (None, None), "but not the fades");

        // A resize (its press made the clip's source current): the clip as it ends up.
        let i = 3;
        let r = clips(&app.state.session)[i];
        app.state.playlist.source = Some(r.source);
        arr_mut(&mut app.state.session).clips[i].length = 96;
        drag_end(&mut app, PlDrag::ResizeR { x0: 0.0, orig: vec![(i, r)] }, grid);
        let (x, y) = empty(6);
        let n = press(&mut app, x, y);
        let c = clips(&app.state.session)[n];
        assert_eq!((c.source, c.length), (ClipSource::Pattern(1), 96), "the resized clip's length");
    }

    /// Rename... on an audio or automation clip renames its channel in the rack's name box; a pattern clip still edits
    /// its pattern's name in place.
    #[test]
    fn renaming_a_channel_clip_renames_its_channel() {
        let mut app = app();
        let ch = app.state.session.project.channels[1].index;
        arr_mut(&mut app.state.session).clips.push(Clip::new(0, 96, 0, ClipSource::Channel(ch)));
        let i = clips(&app.state.session).len() - 1;
        assert_eq!(run(&mut app, Cmd::ClipRename(i)), None);
        let b = app.state.pat_ui.name_box.as_mut().expect("the channel's name box opens");
        assert_eq!(b.target, crate::patterns::BoxTarget::Rack(crate::rack::RBox::Channel(1)));
        b.text = "Vocals".into();
        crate::patterns::accept(&mut app.state);
        assert_eq!(app.state.session.project.channels[1].name.as_deref(), Some("Vocals"));
        assert_eq!(source_name(&app.state.session, ClipSource::Channel(ch)), "Vocals");
    }

    /// TOOLS ▸ Lock / Unlock all tracks (Lemon Studio's design): a track whose clips share one source is locked to it
    /// and Draw places that source there whatever is current; a track of mixed sources stays free; each is one undo
    /// step, and one that changes nothing makes none.
    #[test]
    fn lock_tracks_to_their_clips() {
        let mut app = app();
        let s = &mut app.state;
        arr_mut(&mut s.session).clips.clear();
        let (p1, p2) = (ClipSource::Pattern(1), ClipSource::Pattern(2));
        arr_mut(&mut s.session).clips.extend([Clip::new(0, 96, 0, p1), Clip::new(384, 96, 0, p1), Clip::new(0, 96, 1, p1), Clip::new(96, 96, 1, p2)]);
        s.playlist.source = Some(p2);
        let steps = s.session.history.len();
        assert_eq!(run(&mut app, Cmd::LockClips(true)).as_deref(), Some("Locked 1 track(s) to their clips; 1 with clips of several sources left unlocked"));
        let s = &mut app.state;
        assert_eq!((track_info(&s.session, 0).unwrap().clip_lock, track_info(&s.session, 1).unwrap().clip_lock), (Some(p1), None));
        assert_eq!((source_for(s, 0), source_for(s, 1), source_for(s, 2)), (p1, p2, p2));
        let i = place(s, 0, 768);
        assert_eq!(clips(&s.session)[i].source, p1, "Draw on a locked track places its source");
        let i = place(s, 2, 0);
        assert_eq!(clips(&s.session)[i].source, p2);
        assert_eq!(s.session.history.len(), steps + 1);
        assert_eq!(run(&mut app, Cmd::LockClips(false)).as_deref(), Some("Unlocked 1 track(s)"));
        assert!(track_info(&app.state.session, 0).unwrap().clip_lock.is_none());
        let steps = app.state.session.history.len();
        assert_eq!(run(&mut app, Cmd::LockClips(false)).as_deref(), Some("No track is locked to a clip"));
        assert_eq!(app.state.session.history.len(), steps, "nothing to unlock: no step");
        crate::history_ui::undo(&mut app.state);
        assert_eq!(track_info(&app.state.session, 0).unwrap().clip_lock, Some(p1), "undo brings the lock back");
    }

    fn entry<'a>(m: &'a Popup, label: &str) -> &'a PItem {
        m.items.iter().find(|i| i.label == label && !i.head).expect(label)
    }

    /// The picker's Chokes itself is the rack's (ui/channel-rack.md §18): ticked while the channel cuts itself, ticking
    /// takes the lowest free cut group, unticking clears it, and each is one undo step.
    #[test]
    fn picker_cut_itself() {
        let mut app = app();
        app.state.session.project.get_mut().channels[0].kind = os_model::ChannelKind::AudioClip;
        let ch = app.state.session.project.channels[0].index;
        let it = |app: &App| entry(&pick_menu(&app.state.session, ch, 0.0, 0.0), "Chokes itself").clone();
        assert!(it(&app).enabled);
        assert_eq!(it(&app).mark, Mark::Check(false));
        let cmd = it(&app).cmd;
        run(&mut app, cmd);
        let m = &app.state.session.project.channels[0].misc;
        assert_eq!((m.cut, m.cut_by), (1, 1));
        assert_eq!(it(&app).mark, Mark::Check(true));
        let cmd = it(&app).cmd;
        run(&mut app, cmd);
        let m = &app.state.session.project.channels[0].misc;
        assert_eq!((m.cut, m.cut_by), (0, 0));
        crate::history_ui::undo(&mut app.state);
        assert_eq!(it(&app).mark, Mark::Check(true), "one undo step");
    }

    /// Edit sample... (Lemon Studio's design): greyed without a sample; with one, the sample goes into Tesla on the
    /// master track.
    #[test]
    fn picker_edit_sample_opens_tesla() {
        let mut app = app();
        app.state.session.plugins.effects = crate::plugins::builtin_effects();
        app.state.session.project.get_mut().channels[0].kind = os_model::ChannelKind::AudioClip;
        app.state.session.project.get_mut().channels[0].sample_path = None;
        let ch = app.state.session.project.channels[0].index;
        assert!(!entry(&pick_menu(&app.state.session, ch, 0.0, 0.0), "Edit sample...").enabled, "no sample");
        let dir = std::env::temp_dir().join(format!("ls_edit_sample_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Tone.wav");
        let tone = tesla::sample::Sample::from_channels(44100, vec![vec![0.25; 4410], vec![-0.25; 4410]], tesla::sample::Format::Int16);
        std::fs::write(&file, tesla::wav::write(&tone, tesla::wav::Depth::Own)).unwrap();
        app.state.session.project.get_mut().channels[0].sample_path = Some(file.to_string_lossy().into_owned());
        let it = entry(&pick_menu(&app.state.session, ch, 0.0, 0.0), "Edit sample...").clone();
        assert!(it.enabled);
        assert_eq!(run(&mut app, it.cmd).as_deref(), Some("Tone.wav is in the audio editor"));
        let Some(crate::mixer::FxReq::Create { owner, state: Some(st), .. }) = app.state.session.fx_requests.last().cloned() else {
            panic!("{:?}", app.state.session.fx_requests)
        };
        assert!(app.state.session.project.mixer[0].slots.iter().flatten().any(|fx| fx.id.0 == owner.0));
        let saved = tesla::state::from_plugin_state(&st).unwrap();
        assert_eq!((saved.sample.frames(), saved.sample.rate), (4410, 44100));
        assert_eq!(std::path::PathBuf::from(&saved.path), file);
        assert_eq!(app.state.session.project.channels[0].sample_path.as_deref(), Some(file.to_string_lossy().as_ref()), "the channel keeps its sample");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A channel's plugin window menu: Piano roll, Delete..., Rename, color and icon..., Change color... and Random
    /// color are the rack's channel entries.
    #[test]
    fn channel_window_menu_entries() {
        use crate::app::Win;
        let mut app = app();
        let mut m = plugin_window_menu(1, false, 0.0, 0.0);
        fill_plugin_window_menu(&app.state, 1, &mut m);
        for label in ["Piano roll", "Delete...", "Rename, color and icon...", "Change color...", "Random color"] {
            assert!(entry(&m, label).enabled, "{label}");
        }
        // Every entry of the menu's channel part works now.
        assert_eq!(entry(&m, "Link all parameters...").cmd, Cmd::Remote(crate::remote::RCmd::LinkAll(1)));
        assert_eq!(entry(&m, "Save channel state as...").cmd, Cmd::ChannelState(crate::channel_states::CsCmd::Save(1)));
        assert_eq!(entry(&m, "Browse channel states").cmd, Cmd::ChannelState(crate::channel_states::CsCmd::Browse));
        assert_eq!(entry(&m, "Change icon...").children.len(), 1 + ICONS.len());
        run(&mut app, entry(&m, "Piano roll").cmd.clone());
        assert!(app.state.shown(Win::PianoRoll));
        assert_eq!(app.state.selected_channel, 1);
        let before = app.state.session.project.channels[1].color;
        run(&mut app, entry(&m, "Random color").cmd.clone());
        assert_ne!(app.state.session.project.channels[1].color, before);
        run(&mut app, entry(&m, "Rename, color and icon...").cmd.clone());
        assert!(app.state.pat_ui.name_box.is_some(), "the name box opens");
        app.state.pat_ui.name_box = None;
        run(&mut app, entry(&m, "Change color...").cmd.clone());
        assert!(app.state.pat_ui.name_box.as_ref().is_some_and(|b| b.palette), "with its palette");
        app.state.pat_ui.name_box = None;
        run(&mut app, entry(&m, "Delete...").cmd.clone());
        assert!(app.state.rack.pending_delete.is_some() || app.state.rack.delete_now.is_some(), "asks first");
    }

    /// An effect slot's window menu: Replace ▸, Delete... and Rename, color and icon... act on that slot, whichever
    /// mixer track is selected; the channel entries stay greyed.
    #[test]
    fn slot_window_menu_entries() {
        let mut app = app();
        app.state.session.plugins.effects = crate::plugins::builtin_effects();
        app.state.plugdb.rebuild(&app.state.session.plugins);
        let (t, k) = (3u16, 2u8);
        crate::edit::mixer::track_mut(&mut app.state.session, t).unwrap().slots[usize::from(k)] = Some(crate::plugins::new_slot("Test FX"));
        app.state.selected_mixer = 5;
        let key = crate::plugins::fx_key(t, k);
        let mut m = plugin_window_menu(key, false, 0.0, 0.0);
        fill_plugin_window_menu(&app.state, key, &mut m);
        // As in the original: no Piano roll and no Channel column.
        for label in ["Piano roll", "Save channel state as...", "Browse channel states", "Route to free mixer track"] {
            assert!(!m.items.iter().any(|i| i.label == label), "{label}");
        }
        assert!(!m.items.iter().any(|i| i.col));
        assert_eq!(entry(&m, "Link all parameters...").cmd, Cmd::Remote(crate::remote::RCmd::LinkAll(key)));
        // Change icon... ▸: the slot's icon, its window's title draws it.
        let star = entry(&m, "Change icon...").children.iter().find(|i| i.label == "Star").unwrap().cmd.clone();
        run(&mut app, star);
        assert_eq!(window_icon(&app.state.session.project, key), Some(crate::icons::Icon::Star));
        // Change color... ▸ and Random color: the slot's colour, on that slot.
        let change = entry(&m, "Change color...");
        assert!(change.enabled && change.children.len() > 1);
        let red = change.children.iter().find(|i| i.cmd != Cmd::Nothing && i.label != change.children[0].label).unwrap().cmd.clone();
        run(&mut app, red);
        let c = crate::mixer::slot_colors_of(&app.state.session.project).get(&(t, k)).copied();
        assert!(c.is_some(), "a colour on slot {k} of track {t}");
        run(&mut app, entry(&m, "Random color").cmd.clone());
        assert!(crate::mixer::slot_colors_of(&app.state.session.project).get(&(t, k)).is_some_and(|&r| Some(r) != c));
        app.state.selected_mixer = 5;
        // Replace ▸: the effects, into this slot.
        fn leaf(items: &[PItem]) -> Option<&PItem> {
            items.iter().find_map(|i| if i.children.is_empty() { matches!(i.cmd, Cmd::SlotWin(..)).then_some(i) } else { leaf(&i.children) })
        }
        let replace = entry(&m, "Replace");
        assert!(replace.enabled && !replace.children.is_empty());
        let Some(Cmd::SlotWin(3, inner)) = leaf(&replace.children).map(|i| i.cmd.clone()) else { panic!("an effect to pick") };
        assert!(matches!(*inner, Cmd::Plugin(crate::plugin_menu::PlugCmd::Effect { slot: Some(2), .. })), "{inner:?}");
        run(&mut app, entry(&m, "Rename, color and icon...").cmd.clone());
        assert_eq!(app.state.playlist.edit.as_ref().map(|e| e.target.clone()), Some(EditTarget::SlotName(t, k)));
        app.state.playlist.edit = None;
        run(&mut app, entry(&m, "Delete...").cmd.clone());
        assert!(crate::edit::mixer::track(&app.state.session, t).unwrap().slots[usize::from(k)].is_none(), "the slot is cleared");
        assert_eq!(app.state.selected_mixer, 5, "the selection stays");
        crate::history_ui::undo(&mut app.state);
        assert!(crate::edit::mixer::track(&app.state.session, t).unwrap().slots[usize::from(k)].is_some(), "one undo step");
    }

    /// Change icon... (Lemon Studio's design, ui/plugin-window.md "Change icon"): the picker's and the window menu's
    /// submenu set the channel's icon, ticked there; the picker item and the clips draw it, it follows the channel when
    /// rows move, None clears it.
    #[test]
    fn change_icon() {
        let mut app = app();
        app.state.session.control.settle(app.state.session.project.get_mut());
        app.state.session.project.get_mut().channels[0].kind = os_model::ChannelKind::AudioClip;
        let ch = app.state.session.project.channels[0].index;
        let menu = |app: &App| entry(&pick_menu(&app.state.session, ch, 0.0, 0.0), "Change icon...").clone();
        let m = menu(&app);
        assert!(m.enabled && m.children[0].label == "None" && m.children[0].mark == Mark::Check(true));
        let keys = m.children.iter().find(|i| i.label == "Keys").unwrap().cmd.clone();
        run(&mut app, keys);
        assert_eq!(window_icon(&app.state.session.project, 0), Some(crate::icons::Icon::PianoRoll));
        assert_eq!(menu(&app).children.iter().find(|i| i.label == "Keys").unwrap().mark, Mark::Check(true));
        // The window menu shows the same choice.
        let mut w = plugin_window_menu(0, false, 0.0, 0.0);
        fill_plugin_window_menu(&app.state, 0, &mut w);
        assert_eq!(entry(&w, "Change icon...").children.iter().find(|i| i.label == "Keys").unwrap().mark, Mark::Check(true));
        // It belongs to the channel, not the row.
        app.state.session.project.get_mut().channels.swap(0, 1);
        assert_eq!(window_icon(&app.state.session.project, 1), Some(crate::icons::Icon::PianoRoll));
        assert_eq!(window_icon(&app.state.session.project, 0), None);
        run(&mut app, Cmd::SetIcon(1, None));
        assert!(crate::playlist::icons(&app.state.session.project).is_empty());
    }

    /// The window menu's CPU entries (ui/plugin-window.md "CPU"): ticked from the plugin's switches, each flip one undo
    /// step, for a plugin channel and an effect slot (whose switches follow it when it moves); greyed for a sampler.
    #[test]
    fn window_menu_cpu_switches() {
        let mut app = app();
        let menu = |app: &App, key: usize| {
            let mut m = plugin_window_menu(key, false, 0.0, 0.0);
            fill_plugin_window_menu(&app.state, key, &mut m);
            m
        };
        app.state.session.control.settle(app.state.session.project.get_mut());
        app.state.session.project.get_mut().channels[1].kind = os_model::ChannelKind::Sampler;
        for label in ["Allow threaded processing", "Auto-bypass when silent"] {
            assert!(!entry(&menu(&app, 1), label).enabled, "{label}: a sampler hosts no plugin");
        }
        app.state.session.project.get_mut().channels[1].kind = os_model::ChannelKind::Plugin;
        let m = menu(&app, 1);
        assert_eq!(entry(&m, "Allow threaded processing").mark, Mark::Check(true));
        assert_eq!(entry(&m, "Auto-bypass when silent").mark, Mark::Check(false));
        run(&mut app, entry(&m, "Auto-bypass when silent").cmd.clone());
        let cpu = app.state.session.project.channels[1].misc.cpu;
        assert_eq!((cpu.threaded, cpu.smart_disable), (true, true));
        assert_eq!(entry(&menu(&app, 1), "Auto-bypass when silent").mark, Mark::Check(true));
        assert!(crate::history::edit_label(&app.state.session, false).to_lowercase().contains("auto-bypass when silent"), "the step's name");
        crate::history_ui::undo(&mut app.state);
        assert!(!app.state.session.project.channels[1].misc.cpu.smart_disable, "one undo step");

        let (t, k) = (3u16, 2u8);
        crate::edit::mixer::track_mut(&mut app.state.session, t).unwrap().slots[usize::from(k)] = Some(crate::plugins::new_slot("Test FX"));
        let key = crate::plugins::fx_key(t, k);
        let cmd = entry(&menu(&app, key), "Allow threaded processing").cmd.clone();
        run(&mut app, cmd);
        assert!(!crate::edit::mixer::track(&app.state.session, t).unwrap().slot_cpu[usize::from(k)].threaded);
        assert_eq!(entry(&menu(&app, key), "Allow threaded processing").mark, Mark::Check(false));
        app.state.selected_mixer = t;
        run(&mut app, Cmd::Mixer(crate::mixer::MCmd::SlotMove(k, 1)));
        let m = crate::edit::mixer::track(&app.state.session, t).unwrap();
        assert_eq!((m.slot_cpu[2].threaded, m.slot_cpu[3].threaded), (true, false), "the switches follow the plugin");
        crate::history_ui::undo(&mut app.state);
        crate::history_ui::undo(&mut app.state);
        assert!(crate::edit::mixer::track(&app.state.session, t).unwrap().slot_cpu.iter().all(|c| c.threaded));
    }
}
