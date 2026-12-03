// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Piano-roll editing commands: quantize, legato, chop, glue, discard lengths, the Strum, Arpeggiate, Flam, Claw
//! machine, Limit, Flip, Scale levels, LFO, Quantize, Chop and Randomize dialogs, duplicate, mute, ghost channels, time markers, channel cycling and the
//! selection keys, with the Tools menu that lists them.
// spec: ui/piano-roll.md §3a, §10a, §11; ui/piano-keys.md

use os_model::Note;

use crate::app::{App, State};
use crate::piano;
use crate::playlist::{Cmd, Mark, PItem, Popup};

/// A piano-roll command (keyboard shortcut or Tools menu entry). Note values are `1/n` notes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NCmd {
    /// Move starts (and lengths unless `starts_only`) `strength` percent of the way to the snap grid.
    Quantize { strength: u8, starts_only: bool },
    Legato,
    /// Cut notes into snap-unit pieces from their own starts (Ctrl+U, spec: ui/piano-keys.md §4 rule 6; one-tick pieces
    /// without a unit, ui/piano-snap.md §6).
    QuickChop,
    /// Mute (true) or unmute the notes (Alt+M / Alt+Shift+M).
    Mute(bool),
    Glue,
    DiscardLengths,
    Duplicate,
    InsertSpace { slice: bool },
    DeleteSpace,
    /// Open the Strum dialog (spec: ui/piano-strum.md).
    Strum,
    /// Open the Arpeggiate dialog (spec: ui/piano-arpeggiate.md).
    Arpeggiate,
    /// Open one of the tool window's dialogs (spec: ui/piano-flam.md, ui/piano-flip.md, ui/piano-level-scaling.md,
    /// ui/piano-limit.md, ui/piano-claw.md, ui/piano-lfo.md, ui/piano-quantize.md, ui/piano-chop.md,
    /// ui/piano-randomize.md).
    Dialog(crate::piano_dlg::Tool),
    Ghosts,
    EditableGhosts,
    PreviewDuringPlayback,
    ResizeFromLeft,
    AddMarker,
    PatternLength { pattern: u16, tick: u32, explicit: bool },
    TimeSignature,
    /// The magnet button's menus (spec: ui/piano-snap.md): the snap setting, a stock length for new notes.
    Snap(crate::snap::EditorSnap),
    StockLength(crate::playlist::Snap),
    /// Make a channel rack row the piano roll's channel (the title's channel menu).
    Target(usize),
    Colour(u8),
    Recolour(u8),
    SelectColour(u8),
    SelectFilter(SelectionFilter),
    ScaleRoot(u8),
    Scale(usize),
    SnapPitches,
    IdentifyScale,
    Stamp(usize),
    Properties,
    SelectAll,
    ClearSelection,
    SelectGroup,
    Group(bool),
    FitNotes,
    EventPanel,
    NewNoteFlag(crate::note_properties::Flag),
    ArticulateGate(u8),
    RiffChange(crate::piano_phrasing::RiffChange),
    ImportNoteBatch,
    OpenScore,
    SaveScore,
    RunScript,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SelectionFilter {
    Color(u8),
    Muted,
    OffBeat,
    Stacked,
}

fn item(label: &'static str, c: NCmd) -> PItem {
    PItem::new(label, Cmd::Piano(c))
}

fn marker_menu_item(s: &State) -> PItem {
    let marker = item("Add time marker", NCmd::AddMarker).key("Alt+T");
    if s.song_mode() { marker.off() } else { marker }
}

fn marker_pattern(s: &State, pattern: u16, tick: u32) -> Option<&os_model::Pattern> {
    if s.song_mode() || s.pattern() != pattern {
        return None;
    }
    s.session.project.pattern(pattern)
        .filter(|p| p.length == Some(tick) || p.markers.iter().any(|m| m.position == tick))
}

/// The right-click menu for a pattern's ruler marker.
pub fn marker_menu(s: &State, pattern: u16, tick: u32, x: f32, y: f32) -> Option<Popup> {
    let p = marker_pattern(s, pattern, tick)?;
    let set = item("Set pattern length here", NCmd::PatternLength { pattern, tick, explicit: true });
    let reset = item("Reset pattern length to Auto", NCmd::PatternLength { pattern, tick, explicit: false });
    let items = vec![
        if tick == 0 || p.length == Some(tick) { set.off() } else { set },
        if p.length.is_none() { reset.off() } else { reset },
    ];
    Some(Popup { x, y, items, sub: None, scroll: [0; 2] })
}

/// Colour names and swatches for the sixteen stored note groups. Group zero uses the theme's default note colour.
pub const COLOURS: [(&str, u32); 16] = [
    ("Default", 0), ("Lime", 0xaebf50), ("Gold", 0xd2ae46), ("Orange", 0xdf8b4f),
    ("Coral", 0xe37062), ("Rose", 0xd36788), ("Pink", 0xd685b1), ("Lilac", 0xb494d7),
    ("Violet", 0x9881d5), ("Indigo", 0x828ed6), ("Sky", 0x6bace0), ("Cyan", 0x60bdcc),
    ("Teal", 0x55b8a8), ("Mint", 0x7bc497), ("Olive", 0xaaa477), ("Slate", 0x9ea9bc),
];

pub fn colour_menu(s: &State, x: f32, y: f32) -> Popup {
    let list = |make: fn(u8) -> NCmd, current: Option<u8>| -> Vec<PItem> {
        COLOURS.iter().enumerate().map(|(i, (name, _))| {
            let colour = i as u8;
            let mark = current.map_or(Mark::None, |c| Mark::Radio(c == colour));
            PItem::new(format!("{}  {name}", i + 1), Cmd::Piano(make(colour))).mark(mark)
        }).collect()
    };
    let items = vec![
        PItem::sub("New notes", list(NCmd::Colour, Some(s.piano.colour))),
        PItem::sub("Recolor selected notes", list(NCmd::Recolour, None)),
        PItem::sub("Select by color", list(NCmd::SelectColour, None)),
    ];
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

pub fn helpers_menu(s: &State, x: f32, y: f32) -> Popup {
    use crate::chords;
    let roots = os_model::NOTE_NAMES.iter().enumerate().map(|(k, &name)| {
        item(name, NCmd::ScaleRoot(k as u8)).mark(Mark::Radio(s.piano.scale_root == k as u8))
    }).collect();
    let mut scales = vec![item("Off", NCmd::Scale(0)).mark(Mark::Radio(s.piano.scale == 0)), PItem::sep()];
    scales.extend((chords::FIRST_SCALE..=chords::ENTRIES.len()).map(|k| {
        item(chords::label(k), NCmd::Scale(k)).mark(Mark::Radio(s.piano.scale == k))
    }));
    let stamp = |k| item(chords::label(k), NCmd::Stamp(k)).mark(Mark::Radio(s.piano.stamp == k));
    let mut stamps = vec![item("Single note", NCmd::Stamp(0)).mark(Mark::Radio(s.piano.stamp == 0)), PItem::sep()];
    for k in 1..chords::FIRST_SCALE {
        if k == 23 || k == 45 {
            stamps.push(PItem::col());
        }
        stamps.push(stamp(k));
    }
    let items = vec![
        PItem::sub("Scale root", roots),
        PItem::sub("Scale highlighting", scales),
        PItem::sub("Chord stamp", stamps),
        PItem::sub("Scale stamp", (chords::FIRST_SCALE..=chords::ENTRIES.len()).map(stamp).collect()),
        PItem::sep(),
        item("Snap pitches to scale", NCmd::SnapPitches).mark(Mark::Check(s.piano.snap_pitches && s.piano.scale != 0)),
        item("Suggest scale from notes", NCmd::IdentifyScale),
    ];
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

pub fn options_menu(s: &State, x: f32, y: f32) -> Popup {
    use crate::note_properties::Flag;
    use NCmd::*;
    let on = |flag: Flag| s.piano.last_controls.is_some_and(|n| flag.is_on(&n));
    let range = |entry: PItem| if s.piano.range.is_some_and(|(start, end)| start < end) { entry } else { entry.off() };
    let signature = item("Set time signature...", TimeSignature).key("Shift+Alt+T");
    let items = vec![
        PItem::head("File"),
        item("Open score...", OpenScore),
        item("Save score as...", SaveScore),
        PItem::new("Import MIDI file...", Cmd::MidiImport(true)),
        PItem::new("Export as MIDI file...", Cmd::MidiExport(true)),
        item("Apply note commands (JSON)...", ImportNoteBatch),
        PItem::head("Edit"),
        item("Note properties...", Properties),
        item("Duplicate", Duplicate).key("Ctrl+B"),
        range(item("Insert space", InsertSpace { slice: false }).key("Ctrl+Ins")),
        range(item("Slice and insert space", InsertSpace { slice: true }).key("Ctrl+Alt+Ins")),
        range(item("Delete space", DeleteSpace).key("Ctrl+Del")),
        item(crate::prefs::PIANO_RESIZE_FROM_LEFT.label, ResizeFromLeft).key("Ctrl+Alt+Home")
            .mark(Mark::Check(s.session.settings.check(&crate::prefs::PIANO_RESIZE_FROM_LEFT))),
        if s.song_mode() { signature.off() } else { signature },
        item("Group selected notes", Group(true)),
        item("Ungroup selected notes", Group(false)),
        PItem::head("Select"),
        item("All notes", SelectAll).key("Ctrl+A"),
        item("Deselect", ClearSelection).key("Ctrl+D"),
        item("Muted notes", SelectFilter(SelectionFilter::Muted)),
        item("Off-beat notes", SelectFilter(SelectionFilter::OffBeat)).key("Shift+O"),
        item("Stacked notes", SelectFilter(SelectionFilter::Stacked)),
        item("Select notes in the selected groups", SelectGroup),
        PItem::head("View"),
        item("Ghost channels", Ghosts).key("Alt+V").mark(Mark::Check(s.piano.ghosts)),
        item("Editable ghost notes", EditableGhosts).key("Ctrl+Alt+V").mark(Mark::Check(s.piano.editable_ghosts)),
        item(crate::prefs::PIANO_PREVIEW_DURING_PLAYBACK.label, PreviewDuringPlayback)
            .mark(Mark::Check(s.session.settings.check(&crate::prefs::PIANO_PREVIEW_DURING_PLAYBACK))),
        item("Event panel", EventPanel).mark(Mark::Check(!s.piano.split.panel_collapsed())),
        item("Fit notes", FitNotes),
        marker_menu_item(s),
        PItem::head("New notes"),
        item("Slide", NewNoteFlag(Flag::Slide)).mark(Mark::Check(on(Flag::Slide))),
        item("Portamento", NewNoteFlag(Flag::Portamento)).mark(Mark::Check(on(Flag::Portamento))),
    ];
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// The toolbar's Tools menu (§11).
pub fn tools_menu(s: &State, x: f32, y: f32) -> Popup {
    use crate::piano_dlg::Tool;
    use NCmd::*;
    let items = vec![
        PItem::head("File"),
        PItem::new("Import MIDI file...", Cmd::MidiImport(true)),
        PItem::new("Export as MIDI file...", Cmd::MidiExport(true)),
        item("Run Python script...", RunScript),
        item("Apply note commands (JSON)...", ImportNoteBatch),
        PItem::head("Edit"),
        item("Duplicate", Duplicate).key("Ctrl+B"),
        item("Glue", Glue).key("Ctrl+G"),
        item("Discard lengths", DiscardLengths).key("Shift+D"),
        PItem::head("Tools"),
        item("Quick quantize", Quantize { strength: 100, starts_only: false }).key("Ctrl+Q"),
        item("Quick quantize start times", Quantize { strength: 100, starts_only: true }).key("Shift+Q"),
        item("Quantize...", Dialog(Tool::Quantize)).key("Alt+Q"),
        item("Quick legato", Legato).key("Ctrl+L"),
        item("Articulate...", Dialog(Tool::Articulate)),
        item("Quick chop", QuickChop).key("Ctrl+U"),
        item("Chop...", Dialog(Tool::Chop)).key("Alt+U"),
        item("Strum...", Strum).key("Alt+S"),
        item("Arpeggiate...", Arpeggiate).key("Alt+A"),
        item("Flam...", Dialog(Tool::Flam)).key("Alt+F"),
        item("Claw machine...", Dialog(Tool::Claw)).key("Alt+W"),
        item("Limit...", Dialog(Tool::Limit)).key("Alt+K"),
        item("Flip...", Dialog(Tool::Flip)).key("Alt+Y"),
        item("Randomize...", Dialog(Tool::Randomize)).key("Alt+R"),
        item("Generate riff...", Dialog(Tool::Riff)),
        item("Scale levels...", Dialog(Tool::Levels)).key("Alt+X"),
        item("LFO...", Dialog(Tool::Lfo)).key("Alt+O"),
        PItem::head("View"),
        item("Ghost channels", Ghosts).key("Alt+V").mark(Mark::Check(s.piano.ghosts)),
        marker_menu_item(s),
    ];
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// The keys a held key repeats in the piano roll (spec: ui/piano-keys.md §4 rule 1): Shift / Ctrl / Alt + arrows (not
/// Ctrl+Shift+Up / Down), PgUp / PgDn, Ctrl+B and Ctrl+V.
pub fn repeats(key: &crate::keys::Key, ctrl: bool, alt: bool, shift: bool) -> bool {
    use crate::keys::{Key, NamedKey};
    match key {
        Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) => (shift || ctrl || alt) && !(ctrl && shift),
        Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight) => shift || ctrl || alt,
        Key::Named(NamedKey::PageUp | NamedKey::PageDown) => true,
        Key::Character(c) => ctrl && !alt && (c.eq_ignore_ascii_case("b") || c.eq_ignore_ascii_case("v")),
        _ => false,
    }
}

/// The piano roll's keyboard shortcuts (spec: ui/piano-roll.md §3a, §9, §10a, §11; ui/piano-keys.md). Returns true
/// when the key was taken. Called while the piano roll is shown and the playlist is not in front of it.
pub fn key(app: &mut App, key: &crate::keys::Key, ctrl: bool, alt: bool) -> bool {
    use crate::keys::{Key, NamedKey};
    let shift = app.shift;
    let is = |c: &str, l: &str| c.eq_ignore_ascii_case(l);
    let cmd = match key {
        Key::Character(c) if ctrl && is(c, "q") => NCmd::Quantize { strength: 100, starts_only: false },
        Key::Character(c) if shift && !ctrl && !alt && is(c, "q") => NCmd::Quantize { strength: 100, starts_only: true },
        Key::Character(c) if ctrl && !alt && is(c, "l") => NCmd::Legato,
        Key::Character(c) if ctrl && !alt && is(c, "u") => NCmd::QuickChop,
        Key::Character(c) if ctrl && !alt && is(c, "g") => NCmd::Glue,
        Key::Character(c) if ctrl && !alt && is(c, "b") => NCmd::Duplicate,
        Key::Named(NamedKey::Insert) if ctrl && !shift => NCmd::InsertSpace { slice: alt },
        Key::Named(NamedKey::Delete) if ctrl && !alt && !shift => NCmd::DeleteSpace,
        Key::Character(c) if shift && !ctrl && !alt && is(c, "d") => NCmd::DiscardLengths,
        Key::Character(c) if alt && !ctrl && is(c, "m") => NCmd::Mute(!shift),
        Key::Character(c) if alt && !ctrl && is(c, "q") => NCmd::Dialog(crate::piano_dlg::Tool::Quantize),
        Key::Character(c) if alt && !ctrl && is(c, "u") => NCmd::Dialog(crate::piano_dlg::Tool::Chop),
        Key::Character(c) if alt && !ctrl && is(c, "s") => NCmd::Strum,
        Key::Character(c) if alt && !ctrl && is(c, "a") => NCmd::Arpeggiate,
        Key::Character(c) if alt && !ctrl && is(c, "f") => NCmd::Dialog(crate::piano_dlg::Tool::Flam),
        Key::Character(c) if alt && !ctrl && is(c, "w") => NCmd::Dialog(crate::piano_dlg::Tool::Claw),
        Key::Character(c) if alt && !ctrl && is(c, "k") => NCmd::Dialog(crate::piano_dlg::Tool::Limit),
        Key::Character(c) if alt && !ctrl && is(c, "y") => NCmd::Dialog(crate::piano_dlg::Tool::Flip),
        Key::Character(c) if alt && !ctrl && is(c, "x") => NCmd::Dialog(crate::piano_dlg::Tool::Levels),
        Key::Character(c) if alt && !ctrl && is(c, "o") => NCmd::Dialog(crate::piano_dlg::Tool::Lfo),
        Key::Character(c) if alt && !ctrl && is(c, "r") => NCmd::Dialog(crate::piano_dlg::Tool::Randomize),
        Key::Character(c) if alt && ctrl && !shift && is(c, "v") => NCmd::EditableGhosts,
        Key::Character(c) if alt && !ctrl && is(c, "v") => NCmd::Ghosts,
        Key::Character(c) if alt && !ctrl && !shift && is(c, "t") => NCmd::AddMarker,
        Key::Character(c) if alt && !ctrl && shift && !app.state.song_mode() && is(c, "t") => NCmd::TimeSignature,
        Key::Character(c) if ctrl && !alt && is(c, "d") => {
            app.state.piano.clear_selection();
            app.invalidate();
            return true;
        }
        Key::Character(c) if ctrl && !alt && is(c, "x") => {
            let s = &mut app.state;
            let sel = s.piano.selection(s.pattern(), piano::channel(s));
            if sel.is_empty() {
                return true;
            }
            let all = piano::notes(&s.session);
            s.piano.clipboard = sel.iter().filter_map(|&i| all.get(i).copied()).collect();
            piano::snapshot(&mut s.session);
            piano::delete(s, sel);
            app.invalidate();
            return true;
        }
        // Selection keys (spec: ui/piano-keys.md §4 rules 11, 12, 14).
        Key::Character(c) if shift && !ctrl && !alt && matches!(c.to_ascii_lowercase().as_str(), "i" | "r" | "m") => {
            return pick(app, &c.to_ascii_lowercase());
        }
        Key::Character(c) if shift && !ctrl && !alt && is(c, "c") => NCmd::SelectColour(app.state.piano.colour),
        Key::Character(c) if shift && !ctrl && !alt && is(c, "o") => NCmd::SelectFilter(SelectionFilter::OffBeat),
        Key::Named(NamedKey::Enter) if ctrl && !alt && !shift => {
            span_to_range(&mut app.state);
            app.invalidate();
            return true;
        }
        Key::Named(NamedKey::Home) if ctrl && alt && !shift => NCmd::ResizeFromLeft,
        // Channel cycling (§11): Ctrl+K and (typing keyboard off) G / K = previous / next channel, H / J = previous / next
        // channel with notes in the pattern; Shift+K / Shift+H = next channel / next with notes, also with the typing
        // keyboard on (spec: ui/piano-keys.md §4 rule 13).
        Key::Character(c) if ctrl && !alt && !shift && is(c, "k") => return cycle_channel(app, 1, false),
        Key::Character(c) if shift && !ctrl && !alt && is(c, "k") => return cycle_channel(app, 1, false),
        Key::Character(c) if shift && !ctrl && !alt && is(c, "h") => return cycle_channel(app, 1, true),
        Key::Character(c) if !ctrl && !alt && !shift && !app.typing_on() && matches!(c.to_ascii_lowercase().as_str(), "g" | "k" | "h" | "j") => {
            let l = c.to_ascii_lowercase();
            let dir = if l == "g" || l == "h" { -1 } else { 1 };
            return cycle_channel(app, dir, l == "h" || l == "j");
        }
        Key::Named(NamedKey::PageUp) if !ctrl && !alt => return zoom_key(app, 1.0),
        Key::Named(NamedKey::PageDown) if !ctrl && !alt => return zoom_key(app, -1.0),
        // The global snap on / off (spec: ui/global-snap.md §1).
        Key::Named(NamedKey::Backspace) if !ctrl && !alt => {
            app.state.message = Some(crate::snap::toggle(&mut app.state));
            app.invalidate();
            return true;
        }
        _ => return false,
    };
    if let Some(m) = run(app, cmd) {
        app.state.message = Some(m);
    }
    app.invalidate();
    true
}

/// PgUp / PgDn: zoom time around the mouse when it is over the grid, else around the grid's left edge (§3a).
fn zoom_key(app: &mut App, notches: f32) -> bool {
    let Some(grid) = app.piano_grid else { return false };
    let g = piano::Geom::new(&app.state, grid);
    let x = if grid.contains(app.mouse.0, app.mouse.1) { app.mouse.0 } else { grid.x };
    let from = app.state.piano.px_per_beat;
    piano::zoom_time(&mut app.state, &g, x, from, notches);
    app.invalidate();
    true
}

/// Shift+I / R / M: invert the selection among the channel's notes, or choose one or about half at random.
fn pick(app: &mut App, letter: &str) -> bool {
    let s = &mut app.state;
    let Some(ch) = piano::channel(s) else { return true };
    let sel = s.piano.selection(s.pattern(), Some(ch));
    let all = piano::notes(&s.session);
    let mine: Vec<usize> = (0..all.len()).filter(|&i| all[i].channel == ch).collect();
    let mut rng = s.piano.rng;
    let one = |rng: &mut u64| mine.get((next(rng) % mine.len().max(1) as u64) as usize).copied();
    let new: Vec<usize> = match letter {
        "i" => mine.iter().copied().filter(|i| !sel.contains(i)).collect(),
        "r" => one(&mut rng).into_iter().collect(),
        "m" => {
            let half: Vec<usize> = mine.iter().copied().filter(|_| next(&mut rng) & 1 == 1).collect();
            if half.is_empty() { one(&mut rng).into_iter().collect() } else { half }
        }
        _ => unreachable!("selection shortcut only"),
    };
    s.piano.rng = rng;
    s.piano.select(s.pattern(), ch, new);
    app.invalidate();
    true
}

/// Ctrl+Enter (spec: ui/piano-keys.md §4 rule 12): the time selection becomes the selected notes' span (first start to
/// last end) and the play-start marker goes to its start; nothing selected: nothing.
pub fn span_to_range(s: &mut State) {
    let sel = s.piano.selection(s.pattern(), piano::channel(s));
    let all = piano::notes(&s.session);
    let picked: Vec<&Note> = sel.iter().filter_map(|&i| all.get(i)).collect();
    let (Some(a), Some(b)) = (picked.iter().map(|n| n.position).min(), picked.iter().map(|n| n.position + piano::shown_len(&s.session, n)).max()) else { return };
    s.piano.range = Some((a, b));
    s.session.pat_pos = a;
}

/// Select the channel `dir` rows away, wrapping; `with_notes` skips channels without notes in the pattern (§11).
pub fn cycle_channel(app: &mut App, dir: i32, with_notes: bool) -> bool {
    let s = &mut app.state;
    let n = s.session.project.channels.len();
    if n == 0 {
        return true;
    }
    let mut row = s.selected_channel.min(n - 1);
    for _ in 0..n {
        row = (row as i32 + dir).rem_euclid(n as i32) as usize;
        if !with_notes || has_notes(s, row) {
            s.message = Some(target(s, row));
            break;
        }
    }
    app.invalidate();
    true
}

/// Whether a channel rack row has notes in the current pattern.
fn has_notes(s: &State, row: usize) -> bool {
    let ch = s.session.project.channels[row].index;
    piano::notes(&s.session).iter().any(|nt| nt.channel == ch)
}

pub(crate) fn channel_name(s: &State, row: usize) -> String {
    s.session.project.channels[row].name.clone().unwrap_or_else(|| format!("Channel {}", row + 1))
}

/// Make `row` the piano roll's channel; the rack selects it. Returns the status message.
pub fn target(s: &mut State, row: usize) -> String {
    s.selected_channel = row;
    s.rack.select_only(row);
    s.piano.clear_selection();
    format!("Piano roll: {}", channel_name(s, row))
}

/// The title's channel menu (spec: ui/piano-target-channel.md §2, §5): the channels with notes in the pattern,
/// then one section per rack filter group and Unsorted; a ✓ marks the channels with notes.
pub fn target_menu(s: &State, x: f32, y: f32) -> Popup {
    let n = s.session.project.channels.len();
    let row_item = |row: usize| {
        let it = PItem::new(channel_name(s, row), Cmd::Piano(NCmd::Target(row)));
        if has_notes(s, row) { it.mark(Mark::Check(true)) } else { it }
    };
    let head = |name: String| PItem { label: name.into(), ..PItem::head("") };
    let mut items = vec![PItem::head("Current pattern")];
    items.extend((0..n).filter(|&r| has_notes(s, r)).map(row_item));
    let groups = crate::rack::groups(&s.session.project);
    for g in &groups {
        let rows: Vec<usize> = g.members.iter().copied().filter(|&r| r < n).collect();
        if !rows.is_empty() {
            items.push(head(g.name.clone()));
            items.extend(rows.into_iter().map(row_item));
        }
    }
    let unsorted: Vec<usize> = (0..n).filter(|&r| s.session.project.channels[r].rack.group.is_none()).collect();
    if !unsorted.is_empty() {
        items.push(PItem::head("Unsorted"));
        items.extend(unsorted.into_iter().map(row_item));
    }
    items.push(PItem::sep());
    items.push(PItem::not_yet("Auto locate"));
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// Run a command; returns a status message.
pub fn run(app: &mut App, cmd: NCmd) -> Option<String> {
    app.state.playlist.popup = None;
    if !matches!(cmd, NCmd::OpenScore | NCmd::SaveScore) {
        crate::piano_dlg::cancel_script_audition(&mut app.state);
    }
    let s = &mut app.state;
    // Quick quantize, Discard lengths and Quick chop use the piano roll's snap (spec: ui/piano-snap.md §6,
    // ui/global-snap.md §3).
    let done = |changed: bool, what: &str| if changed { format!("Piano roll: {what}") } else { format!("Piano roll: {what}: nothing to change") };
    let msg = match cmd {
        NCmd::Quantize { strength, starts_only } => {
            let k = f32::from(strength.min(100)) / 100.0;
            // Without a unit ((none), Events, Markers) nothing changes.
            let bars = piano::bar_regions(&s.session.project, s.pattern());
            let changed = crate::piano_snap::Grid::new(s, &bars)
                .is_some_and(|grid| apply(s, |_, ns| ns.into_iter().map(|n| grid.quantize(n, k, starts_only)).collect()));
            done(changed, if starts_only { "quantized start times" } else { "quantized" })
        }
        NCmd::Legato => {
            let end = piano::pattern_end(&s.session);
            done(apply(s, |_, ns| legato(ns, end)), "legato")
        }
        NCmd::QuickChop => {
            let bars = piano::bar_regions(&s.session.project, s.pattern());
            let grid = crate::piano_snap::Grid::new(s, &bars);
            let changed = apply(s, |_, ns| chop_from_start(ns, |tick| grid.map_or(1, |g| g.step_distance(tick, false))));
            if changed {
                crate::control_ui::settle_ids(s);
                crate::history::done_with(&mut s.session);
            }
            done(changed, "chopped")
        },
        NCmd::Mute(on) => {
            let f = |ns: Vec<Note>| ns.into_iter().map(|mut n| { n.set_muted(on); n }).collect();
            done(apply(s, |_, ns| f(ns)), if on { "muted" } else { "unmuted" })
        }
        NCmd::Glue => done(apply(s, |_, ns| glue(ns)), "glued"),
        NCmd::DiscardLengths => {
            let length = crate::piano_snap::unit(s).unwrap_or(0);
            done(apply(s, |_, ns| ns.into_iter().map(|n| Note { length, ..n }).collect()), "discarded lengths")
        },
        NCmd::Duplicate => {
            duplicate(s);
            return None;
        }
        NCmd::InsertSpace { .. } | NCmd::DeleteSpace => {
            let Some((start, end)) = s.piano.range.filter(|(start, end)| start < end) else {
                return Some("Select a Piano Roll time range first".into());
            };
            crate::piano_dlg::cancel_note_tool(s);
            let (edit, action) = match cmd {
                NCmd::InsertSpace { slice } => (piano::SpaceEdit::Insert { slice }, "Inserted"),
                _ => (piano::SpaceEdit::Delete, "Deleted"),
            };
            return match piano::edit_space(s, start, end, edit) {
                Ok(true) => Some(format!("{action} {} ticks in the pattern", end - start)),
                Ok(false) => Some("There is no pattern content to change in or after that range".into()),
                Err(e) => Some(e.into()),
            };
        }
        NCmd::Strum => {
            app.open_strum();
            return None;
        }
        NCmd::Arpeggiate => {
            app.open_arp();
            return None;
        }
        NCmd::Dialog(tool) => {
            app.open_piano_tool(tool);
            return None;
        }
        NCmd::Ghosts => {
            s.piano.ghosts = !s.piano.ghosts;
            format!("Ghost channels {}", if s.piano.ghosts { "on" } else { "off" })
        }
        NCmd::EditableGhosts => {
            s.piano.editable_ghosts = !s.piano.editable_ghosts;
            if s.piano.editable_ghosts {
                s.piano.ghosts = true;
                "Drag visible ghost notes with Draw to move or resize them".into()
            } else {
                "Editable ghost notes off".into()
            }
        }
        NCmd::PreviewDuringPlayback => {
            s.session.settings.toggle(&crate::prefs::PIANO_PREVIEW_DURING_PLAYBACK);
            return None;
        }
        NCmd::ResizeFromLeft => {
            s.session.settings.toggle(&crate::prefs::PIANO_RESIZE_FROM_LEFT);
            return None;
        }
        NCmd::AddMarker => {
            if s.song_mode() {
                return Some("Switch to Pattern mode to add a Piano Roll marker".into());
            }
            let transport = &s.session.transport;
            let tick = if transport.playing() && !transport.song() { transport.tick() as u32 } else { s.session.pat_pos };
            return Some(add_marker(app, tick));
        }
        NCmd::PatternLength { pattern, tick, explicit } => {
            let p = marker_pattern(s, pattern, tick)?;
            let length = explicit.then_some(tick);
            if length == Some(0) || p.length == length {
                return None;
            }
            crate::piano_dlg::cancel_tool(s);
            let old = s.session.project.pattern_length(pattern);
            let name = if explicit { "Set Piano roll pattern length" } else { "Reset Piano roll pattern length" };
            crate::control_ui::edit_app(app, name, crate::control::command::Region::Project, |app| {
                let session = &mut app.state.session;
                crate::edit::patterns::pat_mut(session, pattern).length = length;
                crate::edit::playlist::refit_pattern_clips(session, pattern, old);
            });
            return Some(length.map_or_else(|| "Pattern length set to Auto".into(), |tick| format!("Pattern length set to {tick} ticks")));
        }
        NCmd::TimeSignature => {
            if !s.song_mode() {
                app.open_piano_signature();
            }
            return None;
        }
        NCmd::Snap(p) => return Some(crate::piano_snap::set(s, p)),
        NCmd::StockLength(sn) => return Some(crate::piano_snap::set_length(s, sn)),
        NCmd::Target(row) => {
            if row >= s.session.project.channels.len() {
                return None;
            }
            let m = target(s, row);
            app.invalidate();
            return Some(m);
        }
        NCmd::Colour(colour) => {
            s.piano.colour = colour.min(15);
            return None;
        }
        NCmd::Recolour(colour) => {
            let selected = s.piano.selection(s.pattern(), piano::channel(s));
            let colour = colour.min(15);
            if let Some(ch) = piano::channel(s) {
                let notes = piano::notes(&s.session);
                let changed: Vec<_> = selected.into_iter().filter(|&i| notes.get(i).is_some_and(|n| n.channel == ch && n.colour() != colour)).collect();
                if !changed.is_empty() {
                    piano::snapshot_as(&mut s.session, "Piano roll note color");
                    let notes = &mut piano::pattern_mut(&mut s.session).notes;
                    for i in changed {
                        notes[i].set_colour(colour);
                    }
                    s.session.dirty = true;
                }
            }
            return None;
        }
        NCmd::SelectColour(colour) => return select_filtered(s, SelectionFilter::Color(colour)),
        NCmd::SelectFilter(filter) => return select_filtered(s, filter),
        NCmd::ScaleRoot(root) => {
            s.piano.scale_root = root % 12;
            return None;
        }
        NCmd::Scale(scale) => {
            s.piano.scale = scale;
            return None;
        }
        NCmd::SnapPitches => {
            s.piano.snap_pitches = !(s.piano.snap_pitches && s.piano.scale != 0);
            if s.piano.snap_pitches && s.piano.scale == 0 {
                s.piano.scale = crate::chords::FIRST_SCALE;
            }
            return None;
        }
        NCmd::IdentifyScale => return Some(identify_scale(s)),
        NCmd::Stamp(stamp) => {
            s.piano.stamp = stamp;
            s.piano.tool = piano::Tool::Draw;
            return Some(if stamp == 0 { "Piano roll: draw single notes".into() } else { format!("Piano roll: click the grid to stamp {}", crate::chords::label(stamp)) });
        }
        NCmd::Properties => {
            app.open_note_properties(None);
            return None;
        }
        NCmd::SelectAll => {
            select_all(s);
            return None;
        }
        NCmd::ClearSelection => {
            s.piano.clear_selection();
            return None;
        }
        NCmd::SelectGroup => {
            return Some(if select_group(s) { "Selected all notes in the groups" } else { "Select a grouped note first" }.into());
        }
        NCmd::Group(group) => {
            change_group(s, group);
            return None;
        }
        NCmd::FitNotes => {
            let grid = crate::views::piano::grid_rect(s);
            s.piano.scroll_x = 0.0;
            piano::auto_zoom(s, grid);
            return None;
        }
        NCmd::EventPanel => {
            s.piano.split = s.piano.split.toggled();
            crate::piano_split::save(s.piano.split);
            return None;
        }
        NCmd::NewNoteFlag(flag) => {
            flag.toggle(s.piano.last_controls.get_or_insert_with(|| Note::step(0, 0)));
            return None;
        }
        NCmd::ArticulateGate(gate) => {
            if s.shown(crate::app::Win::PianoDlg) && s.piano_dlg.tool == crate::piano_dlg::Tool::Articulate {
                s.piano_dlg.articulation.gate = gate.clamp(1, 125);
                crate::piano_dlg::preview(s);
            }
            return None;
        }
        NCmd::RiffChange(change) => {
            if s.shown(crate::app::Win::PianoDlg) && s.piano_dlg.tool == crate::piano_dlg::Tool::Riff {
                s.piano_dlg.riff.change(change);
                crate::piano_dlg::preview(s);
            }
            return None;
        }
        NCmd::RunScript => {
            crate::piano_script::choose(app);
            return None;
        }
        NCmd::ImportNoteBatch => {
            crate::note_batch::choose(app);
            return None;
        }
        NCmd::OpenScore => {
            crate::piano_score::choose_open(app);
            return None;
        }
        NCmd::SaveScore => {
            crate::piano_score::choose_save(app);
            return None;
        }
    };
    s.session.dirty = true;
    Some(msg)
}

fn identify_scale(s: &mut State) -> String {
    use crate::chords;
    let notes = piano::notes(&s.session);
    let mut count = [0usize; 12];
    let mut first = None;
    for note in piano::targets(s).into_iter().filter_map(|i| notes.get(i)).filter(|n| !n.muted() && !n.slide()) {
        let key = usize::from(note.key % 12);
        count[key] += 1;
        let onset = (note.position, key);
        first = Some(first.map_or(onset, |f: (u32, usize)| f.min(onset)));
    }
    if count.iter().filter(|&&n| n > 0).count() < 3 {
        return "Use at least three different pitches to suggest a scale".into();
    }
    let Some((_, first)) = first else { return "Select notes to suggest a scale".into() };
    let candidates = (chords::FIRST_SCALE..=chords::ENTRIES.len()).flat_map(|scale| (0..12u8).map(move |root| (scale, root)));
    let score = |&(scale, root): &(usize, u8)| {
        let classes = chords::classes(scale, root);
        let outside: usize = (0..12).filter(|&k| !classes[k]).map(|k| count[k]).sum();
        let unused = (0..12).filter(|&k| classes[k] && count[k] == 0).count();
        (outside, unused, usize::from(root) != first, std::cmp::Reverse(count[usize::from(root)]), scale, root)
    };
    if let Some((scale, root)) = candidates.min_by_key(score) {
        s.piano.scale = scale;
        s.piano.scale_root = root;
    }
    format!("Suggested scale {} {}", os_model::NOTE_NAMES[usize::from(s.piano.scale_root)], chords::label(s.piano.scale))
}

pub fn select_all(s: &mut State) {
    if let Some(ch) = piano::channel(s) {
        let all = piano::notes(&s.session).iter().enumerate().filter_map(|(i, n)| (n.channel == ch).then_some(i)).collect();
        s.piano.select(s.pattern(), ch, all);
        s.piano.range = Some((0, piano::pattern_end(&s.session)));
    }
}

/// Filter the active channel using note onsets in the ruler's half-open range, when set.
fn select_filtered(s: &mut State, filter: SelectionFilter) -> Option<String> {
    let ch = piano::channel(s)?;
    let pattern = s.pattern();
    let range = s.piano.range;
    let candidates = piano::notes(&s.session).iter().enumerate().filter(|(_, note)| {
        note.channel == ch && range.is_none_or(|(a, b)| a <= note.position && note.position < b)
    });
    let matching: Vec<usize> = match filter {
        SelectionFilter::Color(color) => candidates.filter_map(|(i, n)| (n.colour() == color).then_some(i)).collect(),
        SelectionFilter::Muted => candidates.filter_map(|(i, n)| n.muted().then_some(i)).collect(),
        SelectionFilter::OffBeat => {
            let regions = piano::bar_regions(&s.session.project, pattern);
            candidates.filter_map(|(i, n)| {
                let r = regions.partition_point(|&(start, _, _)| start <= n.position) - 1;
                let (start, _, beat) = regions[r];
                ((n.position - start) % beat != 0).then_some(i)
            }).collect()
        }
        SelectionFilter::Stacked => {
            // Coincident spans keep their lowest note, or the earlier entry when the pitches are equal.
            let span = |n: &Note| (n.position, piano::shown_len(&s.session, n));
            let mut lowest = std::collections::HashMap::new();
            for (i, n) in candidates.clone() {
                let rank = (n.key, i);
                let low = lowest.entry(span(n)).or_insert(rank);
                *low = (*low).min(rank);
            }
            candidates.filter_map(|(i, n)| (lowest[&span(n)].1 != i).then_some(i)).collect()
        }
    };
    let count = matching.len();
    s.piano.select_filtered(pattern, ch, matching);
    Some(match count {
        0 => "No matching notes".into(),
        1 => "Selected 1 note".into(),
        count => format!("Selected {count} notes"),
    })
}

/// Expand the selection to every note in the selected notes' groups, within the current piano roll channel.
fn select_group(s: &mut State) -> bool {
    let Some(ch) = piano::channel(s) else { return false };
    let mut selected = s.piano.selection(s.pattern(), Some(ch));
    if !piano::expand_groups(piano::notes(&s.session), ch, &mut selected) {
        return false;
    }
    s.piano.select(s.pattern(), ch, selected);
    true
}

fn change_group(s: &mut State, group: bool) {
    let Some(ch) = piano::channel(s) else { return };
    let notes = piano::notes(&s.session);
    let selected: Vec<_> = s.piano.selection(s.pattern(), Some(ch)).into_iter().filter(|&i| {
        notes.get(i).is_some_and(|n| n.channel == ch && (group || n.unk14 != 0))
    }).collect();
    let id = if group {
        if selected.len() < 2 {
            s.message = Some("Select at least two notes to group them".into());
            return;
        }
        let used: std::collections::HashSet<_> = notes.iter().map(|n| n.unk14).collect();
        let Some(id) = (1..=u16::MAX).find(|i| !used.contains(i)) else { return };
        id
    } else {
        if selected.is_empty() {
            return;
        }
        0
    };
    piano::snapshot_as(&mut s.session, if group { "Piano roll group notes" } else { "Piano roll ungroup notes" });
    let notes = &mut piano::pattern_mut(&mut s.session).notes;
    for i in selected {
        notes[i].unk14 = id;
    }
    s.session.dirty = true;
}

/// Add one undoable time marker at the exact playhead tick.
pub fn add_marker(app: &mut App, tick: u32) -> String {
    use crate::control::command::Region;

    crate::piano_dlg::cancel_tool(&mut app.state);
    crate::control_ui::edit_app(app, "Add Piano roll time marker", Region::Project, |app| {
        let s = &mut app.state.session;
        let markers = &mut piano::pattern_mut(s).markers;
        let name = (1..).map(|i| format!("Marker {i}")).find(|name| markers.iter().all(|m| m.name != *name))
            .expect("the pattern has finitely many markers");
        let at = markers.partition_point(|m| m.position <= tick);
        markers.insert(at, os_model::TimeMarker::new(tick, &name));
        s.dirty = true;
        format!("Added {name} at tick {tick}")
    })
}

/// Ctrl+B (§9): copy the selection (or every note of the channel) right after its end. With a time selection (§10) the
/// copies move by the range's length instead, so the space before and after the notes inside it is kept, and the range
/// moves on over them (as in the playlist); an empty range only moves on.
pub fn duplicate(s: &mut State) {
    let range = s.piano.range.filter(|(a, b)| b > a);
    let idx = match range {
        Some(_) => s.piano.selection(s.pattern(), piano::channel(s)),
        None => piano::targets(s),
    };
    let all = piano::notes(&s.session);
    let clip: Vec<Note> = idx.iter().filter_map(|&i| all.get(i).copied()).collect();
    let start = clip.iter().map(|n| n.position).min();
    let end = clip.iter().map(|n| n.position + piano::shown_len(&s.session, n)).max();
    if let Some((r0, r1)) = range {
        let span = r1 - r0;
        if let Some(a) = start {
            piano::paste(s, &clip, a + span);
        }
        s.piano.range = Some((r0 + span, r1 + span));
        s.session.dirty = true;
    } else if let (Some(a), Some(b)) = (start, end) {
        piano::paste(s, &clip, b.max(a + 1));
        s.session.dirty = true;
    }
}

/// Replace the target notes (the selection, or every note of the channel) with `f(state, targets)`, as one undo
/// step; a selection then holds the resulting notes. Returns false when nothing changed.
fn apply(s: &mut State, f: impl FnOnce(&State, Vec<Note>) -> Vec<Note>) -> bool {
    apply_as(s, f, Some("Piano roll edit"))
}

/// `apply`, its undo step named `step`; none for a tool's preview (spec: ui/piano-strum.md §1).
pub fn apply_as(s: &mut State, f: impl FnOnce(&State, Vec<Note>) -> Vec<Note>, step: Option<&'static str>) -> bool {
    let Some(ch) = piano::channel(s) else { return false };
    let idx = piano::targets(s);
    if idx.is_empty() {
        return false;
    }
    let filtered = s.piano.has_filter(s.pattern(), Some(ch));
    let had_sel = !s.piano.selection(s.pattern(), Some(ch)).is_empty();
    let all = piano::notes(&s.session);
    let picked: Vec<Note> = idx.iter().filter_map(|&i| all.get(i).copied()).collect();
    let out = f(s, picked.clone());
    if out == picked {
        return false;
    }
    if let Some(name) = step {
        piano::snapshot_as(&mut s.session, name);
    }
    let p = piano::pattern_mut(&mut s.session);
    let mut notes: Vec<Note> = p.notes.iter().enumerate().filter(|(i, _)| !idx.contains(i)).map(|(_, n)| *n).collect();
    let start = notes.len();
    notes.extend(out);
    let end = notes.len();
    p.notes = notes;
    if filtered {
        s.piano.select_filtered(s.pattern(), ch, (start..end).collect());
    } else if had_sel {
        s.piano.select(s.pattern(), ch, (start..end).collect());
    } else {
        s.piano.clear_selection();
    }
    piano::finish_edit(s);
    s.session.dirty = true;
    true
}

fn len_of(n: &Note, step: u32) -> u32 {
    if n.length == 0 { step } else { n.length }
}

/// Each note lasts until the next later start among `notes`, the last ones until `end` (the pattern's end); slide notes
/// keep their length and are no next start (spec: ui/piano-keys.md §4 rule 5).
pub fn legato(notes: Vec<Note>, end: u32) -> Vec<Note> {
    let mut starts: Vec<u32> = notes.iter().filter(|n| !n.slide()).map(|n| n.position).collect();
    starts.sort_unstable();
    starts.dedup();
    notes
        .into_iter()
        .map(|mut n| {
            let next = starts.iter().copied().find(|&t| t > n.position).unwrap_or(end);
            if !n.slide() && next > n.position {
                n.length = next - n.position;
            }
            n
        })
        .collect()
}

/// Cut each gate from its own onset, taking the next piece's length from the grid at that tick.
fn chop_from_start(notes: Vec<Note>, step_at: impl Fn(u32) -> u32) -> Vec<Note> {
    let mut out = Vec::new();
    for n in notes {
        let Some(end) = n.position.checked_add(n.length).filter(|&end| end > n.position) else {
            out.push(n);
            continue;
        };
        let mut at = n.position;
        while at < end {
            let length = step_at(at).max(1).min(end - at);
            let id = if at == n.position { n.id } else { os_model::Id::NONE };
            out.push(Note { position: at, length, id, ..n });
            at += length;
        }
    }
    out
}

/// Join touching notes of the same channel and pitch. The first note keeps its identity and properties.
pub fn glue(mut notes: Vec<Note>) -> Vec<Note> {
    let mut order: Vec<_> = (0..notes.len()).collect();
    order.sort_by_key(|&i| notes[i].position);
    let mut ends = std::collections::HashMap::<_, Vec<usize>>::new();
    let mut joined = vec![false; notes.len()];
    for i in order {
        let n = notes[i];
        if n.length == 0 {
            continue;
        }
        // A different voice can overlap the seam. Find an exact end instead of the previous start.
        let start = (n.channel, n.key, u64::from(n.position));
        let head = if let Some(head) = ends.get_mut(&start).and_then(Vec::pop) {
            notes[head].length = notes[head].length.saturating_add(n.length);
            joined[i] = true;
            head
        } else {
            i
        };
        let kept = &notes[head];
        let end = u64::from(kept.position) + u64::from(kept.length);
        ends.entry((n.channel, n.key, end)).or_default().push(head);
    }
    notes.into_iter().zip(joined).filter_map(|(n, joined)| (!joined).then_some(n)).collect()
}

/// splitmix64: a small, good-enough generator for humanizing.
pub fn next(rng: &mut u64) -> u64 {
    *rng = rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *rng;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn note(pos: u32, len: u32, key: u16) -> Note {
        Note { length: len, key, ..Note::step(0, pos) }
    }

    fn spans(ns: &[Note]) -> Vec<(u32, u32, u16)> {
        ns.iter().map(|n| (n.position, n.length, n.key)).collect()
    }

    #[test]
    fn quantize_moves_to_the_grid() {
        let mut app = App::new(None);
        app.state.piano.snap = crate::snap::EditorSnap::Grid(crate::playlist::Snap::Step);
        let grid = crate::piano_snap::Grid::new(&app.state, &[(0, 384, 96)]).unwrap();
        let n = grid.quantize(note(30, 40, 60), 1.0, false);
        assert_eq!((n.position, n.length), (24, 48));
        let n = grid.quantize(note(30, 40, 60), 1.0, true);
        assert_eq!((n.position, n.length), (24, 40), "start times only");
        let n = grid.quantize(note(40, 10, 60), 0.5, false);
        assert_eq!((n.position, n.length), (44, 17), "half way: 40 -> 48, 10 -> 24");
    }

    #[test]
    fn legato_chop_glue() {
        let l = legato(vec![note(0, 10, 60), note(0, 10, 64), note(48, 10, 62), note(96, 5, 60)], 384);
        assert_eq!(spans(&l), vec![(0, 48, 60), (0, 48, 64), (48, 48, 62), (96, 288, 60)], "the last note: to the pattern's end");
        // Ctrl+U counts from each note's start (FL 26: F5 581+30 -> 581+24, 605+6; D6 520+72 -> three of 24).
        let c = chop_from_start(vec![note(581, 30, 65), note(520, 72, 74), note(0, 24, 62), note(48, 0, 60)], |_| 24);
        assert_eq!(spans(&c), vec![(581, 24, 65), (605, 6, 65), (520, 24, 74), (544, 24, 74), (568, 24, 74), (0, 24, 62), (48, 0, 60)]);
        let g = glue(vec![note(24, 24, 60), note(0, 24, 60), note(60, 10, 60), note(48, 10, 62)]);
        assert_eq!(spans(&g), vec![(0, 48, 60), (60, 10, 60), (48, 10, 62)]);
    }

    /// Ctrl+L as FL 26 does it (spec: ui/piano-keys.md §2 "Editing"): slide notes stay and are no next start; the
    /// last notes last until the pattern's end.
    #[test]
    fn legato_skips_slides_and_ends_at_the_pattern_end() {
        let mut slide = note(96, 24, 64);
        slide.set_slide(true);
        let l = legato(vec![note(0, 96, 60), slide, note(384, 48, 72), note(800, 48, 60)], 1152);
        assert_eq!(spans(&l), vec![(0, 384, 60), (96, 24, 64), (384, 416, 72), (800, 352, 60)]);
    }
}
