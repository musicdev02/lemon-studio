// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The piano roll's Quantize tool (Tools ▸ Quantize…, Alt+Q): its settings, its templates and the quantizer itself, free
//! of any window. Notes move toward the nearest hit of a repeating score or the selected Snap grid in the pattern's
//! meter. The dialog's session is `piano_dlg.rs`, the window `views/piano_dlg.rs`.
// spec: ui/piano-quantize.md

use std::io::Read;
use std::path::{Path, PathBuf};

use os_model::{Note, Project};
use serde::{Deserialize, Serialize};

use crate::arpeggiate::{self, Pattern, Row};
use crate::playlist::{Cmd, Mark, PItem};

/// Wheel notches on the knobs' 0..1 positions (§1): Start time and Duration 1/32, the Levels 3/64, Sensitivity one of
/// its 45 steps.
pub const STRENGTH_NOTCH: f32 = 1.0 / 32.0;
pub const LEVEL_NOTCH: f32 = 3.0 / 64.0;
pub const SENS_NOTCH: f32 = 1.0 / (SENS_MAX - SENS_MIN) as f32;
/// Sensitivity in 1/48 of a beat (2 ticks at PPQ 96): 3..48, 9 after Reset (§1).
pub const SENS_MIN: u8 = 3;
pub const SENS_MAX: u8 = 48;
const SENS_RESET: u8 = 9;

/// The duration menu (§5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    LeaveDuration,
    LeaveEnd,
    QuantizeDuration,
    #[default]
    QuantizeEnd,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::LeaveDuration, Mode::LeaveEnd, Mode::QuantizeDuration, Mode::QuantizeEnd];

    pub fn name(self) -> &'static str {
        match self {
            Mode::LeaveDuration => "Leave duration",
            Mode::LeaveEnd => "Leave end time",
            Mode::QuantizeDuration => "Quantize duration",
            Mode::QuantizeEnd => "Quantize end time",
        }
    }
}

/// The Levels knobs (§6): label and hint, in the dialog's order (PAN … PITCH).
pub const LEVELS: [(&str, &str); 6] = [
    ("PAN", "Panning"),
    ("VEL", "Velocity"),
    ("REL", "Release"),
    ("MOD X", "Mod A"),
    ("MOD Y", "Mod B"),
    ("PITCH", "Fine pitch"),
];

/// The dialog's controls (§1), Reset's values by default.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Start time: the share of the way a start moves, 0..1.
    pub start: f32,
    /// Sensitivity in 1/48 beat, `SENS_MIN..=SENS_MAX`.
    pub sens: u8,
    /// Duration: the share of the way a length or an end moves, 0..1.
    pub dur: f32,
    pub mode: Mode,
    /// 0..1, in `LEVELS` order.
    pub levels: [f32; 6],
}

impl Default for Settings {
    fn default() -> Self {
        Settings { start: 0.5, sens: SENS_RESET, dur: 0.5, mode: Mode::QuantizeEnd, levels: [1.0; 6] }
    }
}

/// Whole percent, halves to even, as FL's hints.
fn pct(v: f32) -> i64 {
    (f64::from(v) * 100.0).round_ties_even() as i64
}

impl Settings {
    /// Sensitivity in ticks at `ppq`: a note is quantized only when it lies nearer than this (§3).
    pub fn sens_ticks(&self, ppq: u32) -> f64 {
        f64::from(self.sens.clamp(SENS_MIN, SENS_MAX)) * f64::from(ppq.max(1)) / 48.0
    }

    /// Sensitivity's knob position, 0..1.
    pub fn sens_pos(&self) -> f32 {
        f32::from(self.sens.clamp(SENS_MIN, SENS_MAX) - SENS_MIN) / f32::from(SENS_MAX - SENS_MIN)
    }

    pub fn set_sens_pos(&mut self, v: f32) {
        self.sens = SENS_MIN + (v.clamp(0.0, 1.0) * f32::from(SENS_MAX - SENS_MIN)).round() as u8;
    }

    /// Start time's and Duration's hint: "50%".
    pub fn pct_text(v: f32) -> String {
        format!("{}%", pct(v))
    }

    /// Sensitivity's hint: the distance as steps:ticks at `ppq` ("0:18" after Reset at PPQ 96).
    pub fn sens_text(&self, ppq: u32) -> String {
        let step = f64::from(ppq.max(4)) / 4.0;
        let t = self.sens_ticks(ppq).round();
        format!("{}:{:02}", (t / step).floor(), t - (t / step).floor() * step)
    }
}

// ---------------------------------------------------------------- templates (§2)

/// The dialog's template: a cyclic score or one of the current pattern's musical grids.
#[derive(Debug, Clone, PartialEq)]
pub enum Template {
    Score(Pattern),
    Groove { name: String, path: PathBuf, groove: Groove },
    Snap(usize),
}

pub const GROOVE_EXTENSION: &str = "lemon-groove";
const GROOVE_BYTES: u64 = 1024 * 1024;

/// Native groove timing uses an explicit cycle and records only the properties it applies.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Groove {
    version: u8,
    ppq: u16,
    cycle_ticks: u32,
    notes: Vec<GrooveNote>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GrooveNote {
    tick: u32,
    length: u32,
    velocity: u8,
}

impl Groove {
    pub(crate) fn capture(session: &os_session::session::Session, notes: impl Iterator<Item = Note>, (start, end): (u32, u32)) -> Result<Self, String> {
        let notes: Vec<_> = notes.filter(|n| (start..end).contains(&n.position)).map(|n| GrooveNote {
            tick: n.position - start,
            length: crate::piano::shown_len(session, &n).min(end - n.position),
            velocity: n.velocity.min(128),
        }).collect();
        if notes.is_empty() {
            return Err("Select notes inside the piano roll ruler range first".into());
        }
        Ok(Self { version: 1, ppq: session.project.ppq.max(4), cycle_ticks: end - start, notes })
    }

    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        let mut json = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        json.push(b'\n');
        if json.len() as u64 > GROOVE_BYTES {
            return Err("Groove exceeds 1 MiB".into());
        }
        os_session::replace_file::replace(path, &json).map_err(|e| e.to_string())
    }

    fn load(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut json = Vec::new();
        file.take(GROOVE_BYTES + 1).read_to_end(&mut json).map_err(|e| e.to_string())?;
        if json.len() as u64 > GROOVE_BYTES {
            return Err("Groove exceeds 1 MiB".into());
        }
        let groove: Self = serde_json::from_slice(&json).map_err(|e| e.to_string())?;
        if groove.version != 1 {
            return Err(format!("Unknown groove version {}", groove.version));
        }
        if groove.ppq < 4 || groove.cycle_ticks == 0 || groove.notes.is_empty() || groove.notes.iter().any(|n| {
            n.length == 0 || n.tick >= groove.cycle_ticks || n.length > groove.cycle_ticks - n.tick || n.velocity > 128
        }) {
            return Err("Groove has invalid timing or velocity".into());
        }
        Ok(groove)
    }
}

pub fn load_template(path: &Path) -> Result<Template, String> {
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(GROOVE_EXTENSION)) {
        let groove = Groove::load(path)?;
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        Ok(Template::Groove { name, path: path.to_owned(), groove })
    } else {
        arpeggiate::load(path).map(Template::Score)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grid {
    Bar,
    Beat(u32),
    Step(u32),
}

const SNAPS: [(&str, Grid); 8] = [
    ("Bar", Grid::Bar),
    ("Beat", Grid::Beat(1)),
    ("Half-beat", Grid::Beat(2)),
    ("Half-step", Grid::Step(2)),
    ("Quarter-step", Grid::Step(4)),
    ("Sixth-beat", Grid::Beat(6)),
    ("Step", Grid::Step(1)),
    ("Third-beat", Grid::Beat(3)),
];

impl Default for Template {
    fn default() -> Self {
        Self::Score(default_score())
    }
}

impl Template {
    pub fn name(&self) -> &str {
        match self {
            Self::Score(score) => &score.name,
            Self::Groove { name, .. } => name,
            Self::Snap(i) => snap(*i).0,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Score(score) => score.path.as_deref(),
            Self::Groove { path, .. } => Some(path),
            Self::Snap(_) => None,
        }
    }
}

fn snap(i: usize) -> (&'static str, Grid) {
    SNAPS[i.min(SNAPS.len() - 1)]
}

/// FL's Default template: sixteen one-step notes, one on every step of a bar, with neutral levels.
fn default_score() -> Pattern {
    let rows = (0..16).map(|i| Row { pos: 24 * i, len: 24, key: 60, colour: 0, slide: false, fine: 120, rel: 64, pan: 64, vel: 100, mod_x: 128, mod_y: 128 }).collect();
    Pattern { name: "Default".into(), path: None, ppq: 96, rows }
}

/// FL's Quantization folder (read in place when FL Studio is installed).
pub fn folder() -> PathBuf {
    os_paths::default_fl_dir().join("Data").join("Patches").join("Scores").join("Quantization")
}

/// A pick from the dialog's menus.
#[derive(Debug, Clone, PartialEq)]
pub enum QCmd {
    /// A template file; None for the built-in Default.
    Template(Option<PathBuf>),
    SaveGroove,
    /// One of the Snap entries (an index into `SNAPS`).
    Snap(u8),
    Mode(Mode),
}

/// The ▸ menu (§2): save the selection, the folder's templates, each sub-folder under its name as a heading, deeper
/// folders as submenus, then the Snap grids under their heading. Entries named as the current template are ticked (FL
/// marks every "Default" when it is current). Without a Default file in the folder the built-in one comes first.
pub fn template_menu(cur: &Template, root: &Path) -> Vec<PItem> {
    let current_score = match cur { Template::Score(score) => &score.name, _ => "" };
    let mut items = score_items(current_score, root, |p| Cmd::Quant(QCmd::Template(p)));
    items.insert(0, PItem::new("Save selection as groove...", Cmd::Quant(QCmd::SaveGroove)));
    items.push(PItem::head("Snap"));
    for (i, &(name, _)) in SNAPS.iter().enumerate() {
        let on = matches!(cur, Template::Snap(current) if *current == i);
        items.push(PItem::new(name, Cmd::Quant(QCmd::Snap(i as u8))).mark(Mark::Radio(on)));
    }
    columns(&mut items);
    items
}

/// A score folder as FL's Quantize and Chop menus list it (§2): its files, then each sub-folder under its name as a
/// heading with its files, deeper folders as submenus. `pick` makes an entry's command (None: the built-in Default,
/// listed first when the folder has no Default file). Entries named as the current pattern are ticked.
pub fn score_items(cur: &str, root: &Path, pick: impl Fn(Option<PathBuf>) -> Cmd) -> Vec<PItem> {
    let item = |name: String, path: Option<PathBuf>| {
        let on = cur == name;
        PItem::new(name, pick(path)).mark(Mark::Radio(on))
    };
    let stem = |p: &Path| p.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let name = |p: &Path| p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut items = Vec::new();
    let (files, dirs) = arpeggiate::listing(root);
    if !files.iter().any(|p| stem(p).eq_ignore_ascii_case("Default")) {
        items.push(item("Default".into(), None));
    }
    items.extend(files.into_iter().map(|p| item(stem(&p), Some(p))));
    for d in dirs {
        let (files, subs) = arpeggiate::listing(&d);
        let mut part: Vec<PItem> = files.into_iter().map(|p| item(stem(&p), Some(p))).collect();
        for sub in subs {
            let (inner, _) = arpeggiate::listing(&sub);
            if !inner.is_empty() {
                part.push(PItem::sub(name(&sub), inner.into_iter().map(|p| item(stem(&p), Some(p))).collect()));
            }
        }
        if !part.is_empty() {
            items.push(PItem::head(name(&d)));
            items.extend(part);
        }
    }
    items
}

/// A long menu goes on in further columns (FL's own breaks where the screen ends).
pub fn columns(items: &mut [PItem]) {
    for i in (MENU_COLUMN..items.len()).step_by(MENU_COLUMN) {
        items[i - 1].col = true;
    }
}

/// The template menu's entries a column.
const MENU_COLUMN: usize = 48;

/// The duration menu, the current mode ticked.
pub fn mode_menu(set: &Settings) -> Vec<PItem> {
    Mode::ALL.iter().map(|&m| PItem::new(m.name(), Cmd::Quant(QCmd::Mode(m))).mark(Mark::Radio(set.mode == m))).collect()
}

// ---------------------------------------------------------------- the quantizer (§3-§6)

/// A template note at the project's PPQ: its start, end, length and levels.
struct TNote {
    start: i64,
    end: i64,
    len: i64,
    row: Row,
}

/// The template's notes in project ticks, and the period they repeat at: their largest end rounded up to whole beats
/// (§2). Times are rounded to the nearest tick, halves to the even one; a length is the rounded end less the rounded start.
fn marks(tpl: &Pattern, ppq: u32) -> (Vec<TNote>, i64) {
    let k = f64::from(ppq.max(1)) / f64::from(tpl.ppq.max(1));
    let at = |t: u64| (t as f64 * k).round_ties_even() as i64;
    let ms: Vec<TNote> = tpl.rows.iter().map(|row| {
        let start = at(u64::from(row.pos));
        let end = at(u64::from(row.pos) + u64::from(row.len));
        TNote { start, end, len: end - start, row: *row }
    }).collect();
    let beat = i64::from(ppq.max(1));
    let last = ms.iter().map(|m| m.end).max().unwrap_or(0).max(1);
    (ms, (last + beat - 1) / beat * beat)
}

/// The nearest of `points` repeated every `period` to `x`, and which point it is; a tie goes to the earlier.
fn nearest(x: i64, points: impl Iterator<Item = i64> + Clone, period: i64) -> Option<(i64, usize)> {
    let k0 = x.div_euclid(period);
    let mut best: Option<(i64, i64, usize)> = None;
    for k in k0 - 1..=k0 + 1 {
        for (i, p) in points.clone().enumerate() {
            let t = p + k * period;
            let key = ((t - x).abs(), t);
            if best.is_none() || best.is_some_and(|b| key < (b.0, b.1)) {
                best = Some((key.0, t, i));
            }
        }
    }
    best.map(|b| (b.1, b.2))
}

/// `x` moved the share `k` of the way to `target`, the move truncated toward `x` (§3).
fn toward(x: i64, target: f64, k: f32) -> i64 {
    x + ((target - x as f64) * f64::from(k)).trunc() as i64
}

/// A level moved toward the template row's (§6): velocity scales by the row's / 100 (the product truncated), the others
/// add the row's offset from its centre; the result is clamped to the level's range. Chop weighs its pieces the same
/// way (piano-chop.md §5).
pub fn level(x: u8, row: u8, i: usize, k: f32) -> u8 {
    let (centre, top) = [(64.0, 128), (100.0, 128), (64.0, 128), (128.0, 255), (128.0, 255), (120.0, 240)][i];
    let x64 = f64::from(x);
    let target = if i == 1 { (x64 * f64::from(row) / 100.0).trunc() } else { x64 + f64::from(row) - centre };
    toward(i64::from(x), target, k).clamp(0, top) as u8
}

/// Quantize `notes` to `tpl` at `ppq` (§3-§6); the order is kept.
pub fn quantize(notes: Vec<Note>, tpl: &Pattern, set: &Settings, ppq: u32) -> Vec<Note> {
    let (ms, period) = marks(tpl, ppq);
    if ms.is_empty() {
        return notes;
    }
    apply_grid(notes, set, ppq, |x, end| {
        let (at, i) = nearest(x, ms.iter().map(|m| if end { m.end } else { m.start }), period)?;
        Some(Hit { at, length: ms[i].len, levels: HitLevels::Score(ms[i].row) })
    })
}

/// Apply the selected Snap grid to the same meter regions as the piano roll. Imported scores keep their own cycle.
pub fn in_pattern(notes: Vec<Note>, template: &Template, set: &Settings, project: &Project, pattern: u16) -> Vec<Note> {
    let ppq = u32::from(project.ppq.max(4));
    let grid = match template {
        Template::Score(score) => return quantize(notes, score, set, ppq),
        Template::Groove { groove, .. } => return groove_quantize(notes, groove, set, ppq, &crate::piano::bar_regions(project, pattern)),
        Template::Snap(i) => snap(*i).1,
    };
    let regions = if matches!(grid, Grid::Step(_)) {
        vec![(0, ppq * 4, ppq)]
    } else {
        crate::piano::bar_regions(project, pattern)
    };
    apply_grid(notes, set, ppq, |x, _| Some(grid_nearest(x, grid, ppq, &regions)))
}

fn groove_quantize(notes: Vec<Note>, groove: &Groove, set: &Settings, ppq: u32, regions: &[(u32, u32, u32)]) -> Vec<Note> {
    let at = |tick| (f64::from(tick) * f64::from(ppq) / f64::from(groove.ppq)).round_ties_even() as i64;
    let period = at(groove.cycle_ticks).max(1);
    let marks: Vec<_> = groove.notes.iter().map(|n| {
        let start = at(n.tick).min(period - 1);
        let end = at(n.tick + n.length).clamp(start + 1, period);
        (start, end, n.velocity)
    }).collect();
    apply_grid(notes, set, ppq, |x, end| {
        // An end exactly on a signature marker can still be the end of the preceding region.
        let tick = x - i64::from(end);
        let i = regions.partition_point(|&(start, _, _)| i64::from(start) <= tick).saturating_sub(1);
        let anchor = i64::from(regions[i].0);
        let limit = regions.get(i + 1).map_or(i64::MAX, |r| i64::from(r.0));
        let cycle = (x - anchor) / period;
        ((cycle - 1).max(0)..=cycle + 1).flat_map(|k| {
            let offset = anchor + k * period;
            marks.iter().filter_map(move |&(start, finish, velocity)| {
                let start = offset + start;
                if start >= limit {
                    return None;
                }
                let finish = (offset + finish).min(limit);
                Some(Hit { at: if end { finish } else { start }, length: finish - start, levels: HitLevels::Velocity(velocity) })
            })
        }).min_by_key(|h| ((h.at - x).abs(), h.at))
    })
}

#[derive(Clone, Copy)]
enum HitLevels {
    None,
    Score(Row),
    Velocity(u8),
}

#[derive(Clone, Copy)]
struct Hit {
    at: i64,
    length: i64,
    levels: HitLevels,
}

/// Nearest grid line, with ties toward the earlier line. A meter marker ends one region and anchors the next.
fn grid_nearest(x: i64, grid: Grid, ppq: u32, regions: &[(u32, u32, u32)]) -> Hit {
    let i = regions.partition_point(|&(start, _, _)| i64::from(start) <= x).saturating_sub(1);
    let (start, bar, beat) = regions[i];
    let (pulse, parts) = grid_spacing(grid, ppq, bar, beat);
    let start = i64::from(start);
    let index = (x - start) * parts / pulse;
    let end = regions.get(i + 1).map_or(i64::MAX, |r| i64::from(r.0));
    let at = |i| (start + rounded_grid_offset(i, pulse, parts)).min(end);
    let (lo, hi) = (at(index), at(index + 1));
    let (nearest, next) = if x - lo <= hi - x { (lo, hi) } else { (hi, at(index + 2)) };
    let length = if nearest == end {
        let (_, bar, beat) = regions[i + 1];
        let (pulse, parts) = grid_spacing(grid, ppq, bar, beat);
        let full = rounded_grid_offset(1, pulse, parts);
        regions.get(i + 2).map_or(full, |r| full.min(i64::from(r.0) - end))
    } else {
        next - nearest
    };
    Hit { at: nearest, length, levels: HitLevels::None }
}

fn grid_spacing(grid: Grid, ppq: u32, bar: u32, beat: u32) -> (i64, i64) {
    let (pulse, parts) = match grid {
        Grid::Bar => (bar, 1),
        Grid::Beat(parts) => (beat, parts),
        // The editor's step is a sixteenth, even when a beat is an eighth.
        Grid::Step(parts) => (ppq, 4 * parts),
    };
    (i64::from(pulse), i64::from(parts.min(pulse)))
}

fn rounded_grid_offset(index: i64, pulse: i64, parts: i64) -> i64 {
    let ticks = index * pulse;
    let (whole, rest) = (ticks / parts, ticks % parts);
    whole + i64::from(2 * rest > parts || (2 * rest == parts && whole % 2 != 0))
}

fn apply_grid(notes: Vec<Note>, set: &Settings, ppq: u32, nearest: impl Fn(i64, bool) -> Option<Hit>) -> Vec<Note> {
    let sens = set.sens_ticks(ppq);
    let min = i64::from((ppq / 24).max(1));
    let near = |x, end| nearest(x, end).filter(|p| ((p.at - x).abs() as f64) < sens);
    notes
        .into_iter()
        .map(|mut n| {
            let (s, len) = (i64::from(n.position), i64::from(n.length));
            let e = s + len;
            let hit = near(s, false);
            let s2 = hit.map_or(s, |p| toward(s, p.at as f64, set.start)).clamp(0, i64::from(u32::MAX));
            match hit.map(|p| p.levels) {
                Some(HitLevels::Score(row)) => {
                    let levels = [row.pan, row.vel, row.rel, row.mod_x, row.mod_y, row.fine];
                    let mine = [&mut n.pan, &mut n.velocity, &mut n.release, &mut n.mod_x, &mut n.mod_y, &mut n.fine_pitch];
                    for (j, x) in mine.into_iter().enumerate() {
                        *x = level(*x, levels[j], j, set.levels[j]);
                    }
                }
                Some(HitLevels::Velocity(v)) => n.velocity = level(n.velocity, v, 1, set.levels[1]),
                _ => {}
            }
            let len2 = match set.mode {
                Mode::LeaveDuration => len,
                Mode::LeaveEnd => (e - s2).max(min),
                Mode::QuantizeDuration => hit.map_or(len, |p| toward(len, p.length as f64, set.dur)),
                Mode::QuantizeEnd => {
                    let e2 = near(e, true).map_or(e, |p| toward(e, p.at as f64, set.dur));
                    (e2 - s2).max(min)
                }
            };
            n.position = s2 as u32;
            n.length = len2.clamp(0, i64::from(u32::MAX)) as u32;
            n
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn note(pos: u32, len: u32) -> Note {
        Note { length: len, ..Note::step(0, pos) }
    }

    fn notes(v: &[(u32, u32)]) -> Vec<Note> {
        v.iter().map(|&(p, l)| note(p, l)).collect()
    }

    /// A template of (pos, len) rows with neutral levels at `ppq`.
    fn tpl(rows: &[(u32, u32)], ppq: u32) -> Pattern {
        let mut p = default_score();
        let base = p.rows[0];
        p.rows = rows.iter().map(|&(pos, len)| Row { pos, len, ..base }).collect();
        p.ppq = ppq;
        p
    }

    fn run(ns: Vec<Note>, tpl: &Pattern, ppq: u32, f: impl FnOnce(&mut Settings)) -> Vec<(u32, u32)> {
        let mut set = Settings::default();
        f(&mut set);
        quantize(ns, tpl, &set, ppq).iter().map(|n| (n.position, n.length)).collect()
    }

    /// The notes FL's batches start from (spec §8).
    const QN: [(u32, u32); 12] = [(5, 20), (30, 30), (50, 10), (70, 40), (100, 24), (130, 50), (200, 7), (250, 100), (301, 13), (347, 60), (395, 2), (420, 36)];

    /// §3, §5: Reset's settings on the Default template (Start 50 %, Duration 50 %, Quantize end time, 0:18).
    #[test]
    fn reset_matches_fl() {
        let got = run(notes(&QN), &default_score(), 96, |_| {});
        let fl = [(3, 22), (27, 27), (49, 5), (71, 44), (98, 24), (125, 49), (196, 15), (245, 110), (306, 7), (342, 65), (390, 12), (414, 42)];
        assert_eq!(got, fl);
    }

    /// §5: Leave end time keeps the end, at least a 24th of a beat; Quantize duration takes the template's length.
    #[test]
    fn duration_modes_match_fl() {
        let d = default_score();
        let leave_end = run(notes(&QN), &d, 96, |s| (s.start, s.mode) = (1.0, Mode::LeaveEnd));
        assert_eq!(leave_end, [(0, 25), (24, 36), (48, 12), (72, 38), (96, 28), (120, 60), (192, 15), (240, 110), (312, 4), (336, 71), (384, 13), (408, 48)]);
        let q_dur = run(notes(&QN), &d, 96, |s| (s.start, s.dur, s.mode) = (1.0, 1.0, Mode::QuantizeDuration));
        assert!(q_dur.iter().all(|n| n.1 == 24));
        // A start moved past the old end: both modes give the minimum.
        let back = notes(&[(20, 2), (70, 1), (118, 3), (141, 2)]);
        for mode in [Mode::LeaveEnd, Mode::QuantizeEnd] {
            let got = run(back.clone(), &d, 96, |s| (s.start, s.dur, s.mode) = (1.0, 0.5, mode));
            assert_eq!(got, [(24, 4), (72, 4), (120, 4), (144, 4)]);
        }
    }

    /// §3: only notes nearer than Sensitivity move; at its least (0:06) most stay.
    #[test]
    fn sensitivity_matches_fl() {
        let got = run(notes(&QN), &default_score(), 96, |s| (s.start, s.sens) = (1.0, SENS_MIN));
        assert_eq!(got, [(0, 25), (30, 30), (48, 12), (72, 38), (96, 26), (130, 50), (200, 7), (250, 100), (301, 12), (347, 60), (395, 4), (420, 36)]);
        assert_eq!(Settings::default().sens_text(96), "0:18");
        assert_eq!(Settings::default().sens_ticks(192), 36.0);
    }

    /// §2: the period is the largest end rounded up to whole beats (250 → 288), repeated from tick 0.
    #[test]
    fn period_matches_fl() {
        let t = tpl(&[(0, 50), (100, 50), (200, 50)], 96);
        let got = run(notes(&[(285, 10), (380, 10), (475, 10), (570, 10)]), &t, 96, |s| (s.start, s.mode) = (1.0, Mode::LeaveDuration));
        assert_eq!(got, [(288, 10), (388, 10), (488, 10), (576, 10)]);
    }

    /// §3: on a tie the earlier template note wins.
    #[test]
    fn ties_go_to_the_earlier() {
        let got = run(notes(&[(0, 36), (96, 60), (200, 16), (300, 2), (420, 1)]), &default_score(), 96, |s| (s.start, s.dur) = (1.0, 1.0));
        assert_eq!(got, [(0, 24), (96, 48), (192, 24), (288, 24), (408, 24)]);
    }

    /// §2: a PPQ 768 template's halves round to the even tick; a length is the rounded end less the rounded start.
    #[test]
    fn halves_round_to_even() {
        let t = tpl(&[(12, 400), (780, 396), (1548, 404), (2316, 400)], 768);
        let starts = run(notes(&[(10, 10), (105, 10), (200, 10), (295, 10)]), &t, 96, |s| (s.start, s.mode) = (1.0, Mode::LeaveDuration));
        assert_eq!(starts, [(2, 10), (98, 10), (194, 10), (290, 10)]);
        let ends = run(notes(&[(40, 20), (100, 40), (230, 20), (330, 15)]), &t, 96, |s| (s.start, s.dur) = (0.0, 1.0));
        assert_eq!(ends, [(40, 12), (100, 47), (230, 14), (330, 10)]);
        let lens = run(notes(&[(5, 20), (100, 20), (196, 20), (292, 20)]), &t, 96, |s| (s.start, s.dur, s.mode) = (0.0, 1.0, Mode::QuantizeDuration));
        assert_eq!(lens, [(5, 50), (100, 49), (196, 50), (292, 50)]);
    }

    /// §3: two template notes on one start: the first in the file wins (its length, its levels).
    #[test]
    fn duplicate_starts_take_the_first() {
        let mut a = tpl(&[(0, 24), (0, 48), (96, 24), (192, 24), (192, 72)], 96);
        for (i, v) in [(0, 20), (1, 120), (3, 20), (4, 120)] {
            a.rows[i].vel = v;
        }
        let mut b = a.clone();
        b.rows.swap(0, 1);
        b.rows.swap(3, 4);
        let ns = notes(&[(5, 30), (100, 30), (190, 30), (380, 30)]);
        let go = |p: &Pattern| {
            let set = Settings { start: 1.0, dur: 1.0, mode: Mode::QuantizeDuration, ..Settings::default() };
            quantize(ns.clone(), p, &set, 96).iter().map(|n| (n.position, n.length, n.velocity)).collect::<Vec<_>>()
        };
        assert_eq!(go(&a), [(0, 24, 20), (96, 24, 100), (192, 24, 20), (384, 24, 100)]);
        assert_eq!(go(&b), [(0, 48, 120), (96, 24, 100), (192, 72, 120), (384, 24, 100)]);
    }

    /// §6: each level moves the knob's share toward the template note's, truncated; velocity scales by the row's / 100.
    #[test]
    fn levels_match_fl() {
        let mut t = tpl(&[(0, 96), (96, 96), (192, 96), (288, 96)], 96);
        // (pan, vel, rel, mod X, mod Y, fine)
        let lv = [(0, 20, 10, 0, 255, 0), (128, 127, 127, 255, 0, 240), (32, 60, 30, 64, 200, 60), (96, 90, 100, 192, 50, 180)];
        for (r, &(pan, vel, rel, mod_x, mod_y, fine)) in t.rows.iter_mut().zip(lv.iter()) {
            (r.pan, r.vel, r.rel, r.mod_x, r.mod_y, r.fine) = (pan, vel, rel, mod_x, mod_y, fine);
        }
        let ns: Vec<Note> = [5, 100, 150, 190, 300, 380]
            .iter()
            .map(|&p| Note { velocity: 80, pan: 80, release: 50, mod_x: 100, mod_y: 150, fine_pitch: 100, ..note(p, 20) })
            .collect();
        let set = Settings { start: 1.0, levels: [31.0 / 64.0; 6], ..Settings::default() };
        let got: Vec<_> = quantize(ns, &t, &set, 96).iter().map(|n| (n.position, n.velocity, n.pan, n.release, n.mod_x, n.mod_y, n.fine_pitch)).collect();
        let fl = [
            (0, 49, 49, 24, 38, 211, 42),
            (96, 90, 111, 80, 161, 88, 158),
            (150, 80, 80, 50, 100, 150, 100),
            (192, 65, 65, 34, 69, 184, 71),
            (288, 77, 95, 67, 131, 113, 129),
            (384, 49, 49, 24, 38, 211, 42),
        ];
        assert_eq!(got, fl);
        // The velocity target is truncated before the move: FL's 16_tight took velocity 90 with rows 33, 99 and 63 to
        // 29, 89 and 56.
        assert_eq!([33, 99, 63].map(|r| level(90, r, 1, 1.0)), [29, 89, 56]);
    }

    /// §2: the Snap entries are bars of notes on their grid, each a grid step long.
    #[test]
    fn snap_grids_match_fl() {
        let probes = [5, 13, 20, 29, 37, 50, 70, 100, 130, 200, 250, 301, 347, 395, 420];
        let go = |i: usize| {
            let set = Settings { start: 1.0, dur: 1.0, sens: SENS_MAX, mode: Mode::QuantizeDuration, ..Settings::default() };
            let ns = probes.iter().map(|&p| note(p, 10)).collect();
            in_pattern(ns, &Template::Snap(i), &set, &Project { ppq: 96, ..Project::default() }, 1).iter().map(|n| (n.position, n.length)).collect::<Vec<_>>()
        };
        let starts = |i: usize| go(i).iter().map(|n| n.0).collect::<Vec<_>>();
        assert_eq!(starts(5), [0, 16, 16, 32, 32, 48, 64, 96, 128, 192, 256, 304, 352, 400, 416], "Sixth-beat");
        assert_eq!(starts(4), [6, 12, 18, 30, 36, 48, 72, 102, 132, 198, 252, 300, 348, 396, 420], "Quarter-step");
        assert_eq!(starts(7), [0, 0, 32, 32, 32, 64, 64, 96, 128, 192, 256, 288, 352, 384, 416], "Third-beat");
        // Bar: notes over a beat from a bar line stay where they were.
        assert_eq!(go(0)[6..10], [(0, 384), (100, 10), (130, 10), (200, 10)]);
        assert!(go(3).iter().all(|n| n.1 == 12));
    }

    #[test]
    fn snap_fractional_ticks_and_meter_boundary_lengths() {
        // A third of 97 ticks rounds to alternating lengths. A marker can end a grid cell partway through it.
        let regions = [(0, 388, 97), (69, 485, 97)];
        let hit = |x| {
            let hit = grid_nearest(x, Grid::Beat(3), 97, &regions);
            (hit.at, hit.length)
        };
        assert_eq!(hit(31), (32, 33));
        assert_eq!(hit(61), (65, 4));
        assert_eq!(hit(67), (65, 4), "ties go to the earlier tick");
        assert_eq!(hit(68), (69, 32));
        assert_eq!(hit(69), (69, 32));

        // Several subdivisions of a short beat can land on one tick. Every tick is then a valid start.
        let hit = grid_nearest(100, Grid::Step(4), 4, &[(0, 12, 2)]);
        assert_eq!((hit.at, hit.length), (100, 1));

        let compound = [(0, 288, 48), (335, 480, 96)];
        let hit = |x, grid| {
            let hit = grid_nearest(x, grid, 96, &compound);
            (hit.at, hit.length)
        };
        assert_eq!(hit(142, Grid::Beat(1)), (144, 48));
        assert_eq!(hit(13, Grid::Step(1)), (24, 24));
        assert_eq!(hit(338, Grid::Beat(1)), (335, 96));
    }

    /// §2: the menu ends with the Snap grids; a missing folder still gives the built-in Default.
    #[test]
    fn template_menu_without_fl() {
        let items = template_menu(&Template::default(), Path::new("/nonexistent"));
        let labels: Vec<_> = items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(labels, ["Save selection as groove...", "Default", "Snap", "Bar", "Beat", "Half-beat", "Half-step", "Quarter-step", "Sixth-beat", "Step", "Third-beat"]);
        assert!(items[1].mark == Mark::Radio(true) && items[4].mark == Mark::Radio(false));
        let beat = template_menu(&Template::Snap(1), Path::new("/nonexistent"));
        assert!(beat[4].mark == Mark::Radio(true) && beat[1].mark == Mark::Radio(false));
    }

    /// §1: the knobs' hints and Sensitivity's steps.
    #[test]
    fn knob_text() {
        let mut s = Settings::default();
        assert_eq!(Settings::pct_text(s.start), "50%");
        assert_eq!(Settings::pct_text(1.0 - LEVEL_NOTCH), "95%");
        s.set_sens_pos(1.0);
        assert_eq!((s.sens, s.sens_text(96)), (SENS_MAX, "4:00".to_string()));
        s.set_sens_pos(0.0);
        assert_eq!(s.sens_text(96), "0:06");
    }
}
