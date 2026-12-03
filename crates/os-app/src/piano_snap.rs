// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The piano roll's snap (the toolbar's magnet button): the Snap menu and Stock note lengths, and where notes, the
//! play-start marker, time selections and event-panel points land.
// spec: ui/piano-snap.md

use crate::app::State;
use crate::piano::{self, Geom};
use crate::piano_tools::NCmd;
use crate::playlist::{Cmd, Mark, PItem, Popup, Snap};
use crate::snap::EditorSnap;

/// From this zoom (px per beat) up, Line does not snap (§4: FL's maximum zoom; §8).
const NO_LINE_PPB: f32 = 768.0;
/// Line takes the smallest unit at least this wide (§4).
const LINE_MIN_PX: f32 = 10.0;
/// Events and Markers catch a target this close (§3).
const CATCH_PX: f32 = 5.0;

/// Line's unit at a zoom (§4): the smallest of step, 1/2 beat, beat and bar at least 10 px wide; one tick from
/// 768 px per beat up.
pub fn line_unit(ppq: u32, px_per_beat: f32) -> u32 {
    if px_per_beat >= NO_LINE_PPB {
        return 1;
    }
    let px = |u: u32| u as f32 * px_per_beat / ppq as f32;
    [ppq / 4, ppq / 2, ppq].into_iter().find(|&u| u > 0 && px(u) >= LINE_MIN_PX).unwrap_or(ppq * 4).max(1)
}

/// A setting's unit in ticks at a zoom, Main read as `global` (§3); None for (none), Events and Markers.
pub fn unit_of(snap: EditorSnap, global: Snap, ppq: u32, px_per_beat: f32) -> Option<u32> {
    match snap.grid(global)? {
        Snap::None => None,
        Snap::Line | Snap::Cell => Some(line_unit(ppq, px_per_beat)),
        sn => Some(sn.ticks(ppq, 0.0)),
    }
}

fn ppq(s: &State) -> u32 {
    u32::from(s.session.project.ppq.max(4))
}

/// A snap choice on the ruler's time-signature regions. Fixed subdivisions of a step retain their own zero anchor.
#[derive(Clone, Copy)]
pub struct Grid<'a> {
    snap: Snap,
    ppq: u32,
    px_per_beat: f32,
    bars: &'a [(u32, u32, u32)],
}

impl<'a> Grid<'a> {
    pub fn new(s: &State, bars: &'a [(u32, u32, u32)]) -> Option<Self> {
        let snap = s.piano.snap.grid(s.global_snap.now)?;
        (snap != Snap::None).then_some(Self { snap, ppq: ppq(s), px_per_beat: s.piano.px_per_beat, bars })
    }

    /// The cell size and the origin and end of the region that owns it.
    fn region(self, tick: u32) -> (u32, u32, u32) {
        let i = self.bars.partition_point(|&(start, _, _)| start <= tick).saturating_sub(1);
        let (start, bar, beat) = self.bars[i];
        let end = self.bars.get(i + 1).map_or(u32::MAX, |next| next.0);
        let fixed = |unit: u32| (0, u32::MAX, unit.max(1));
        let meter = |unit: u32| (start, end, unit.max(1));
        match self.snap {
            Snap::Line | Snap::Cell => {
                let step = self.ppq / 4;
                let pixels = |unit| unit as f32 * self.px_per_beat / self.ppq as f32;
                if self.px_per_beat >= NO_LINE_PPB {
                    fixed(1)
                } else if pixels(step) >= LINE_MIN_PX {
                    fixed(step)
                } else if pixels(beat / 2) >= LINE_MIN_PX {
                    meter(beat / 2)
                } else if pixels(beat) >= LINE_MIN_PX {
                    meter(beat)
                } else {
                    meter(bar)
                }
            }
            Snap::Bar => meter(bar),
            Snap::Beat => meter(beat),
            Snap::HalfBeat => meter(beat / 2),
            Snap::ThirdBeat => meter(beat / 3),
            Snap::QuarterBeat => meter(beat / 4),
            Snap::SixthBeat => meter(beat / 6),
            _ => fixed(self.snap.ticks(self.ppq, 0.0)),
        }
    }

    pub fn unit(self, tick: u32) -> u32 {
        self.region(tick).2
    }

    /// The grid lines at or before, and strictly after, this tick when another line fits.
    pub fn cell(self, tick: u32) -> (u32, u32) {
        let (origin, end, unit) = self.region(tick);
        let lo = origin + (tick - origin) / unit * unit;
        (lo, lo.saturating_add(unit).min(end))
    }

    /// A one-cell move, keeping the original offset inside its cell.
    pub fn advance(self, tick: u32, left: bool) -> i64 {
        let (at, next) = self.cell(tick);
        if left {
            if at == 0 { -i64::from(self.unit(tick)) } else { i64::from(self.cell(at - 1).0) - i64::from(at) }
        } else {
            i64::from(next - at)
        }
    }

    /// A grid step preserves an off-grid offset until reaching a meter boundary.
    pub(crate) fn step_distance(self, tick: u32, back: bool) -> u32 {
        let (start, end, _) = self.region(tick);
        let size = self.advance(tick, back).unsigned_abs() as u32;
        if !back {
            size.min(end - tick)
        } else if tick > start {
            size.min(tick - start)
        } else {
            size
        }
    }

    fn nearest(self, tick: f64, tie_later: bool) -> u32 {
        let tick = tick.clamp(0.0, f64::from(u32::MAX));
        let (lo, hi) = self.cell(tick as u32);
        let (before, after) = (tick - f64::from(lo), f64::from(hi) - tick);
        if before < after || (before == after && !tie_later) { lo } else { hi }
    }

    pub fn quantize(self, mut note: os_model::Note, strength: f32, starts_only: bool) -> os_model::Note {
        let start = self.nearest(f64::from(note.position), true);
        let move_toward = |from: u32, to: u32| {
            let from = f64::from(from);
            (from + (f64::from(to) - from) * f64::from(strength)).round() as u32
        };
        note.position = move_toward(note.position, start);
        if !starts_only && note.length != 0 {
            let end = u64::from(start) + u64::from(note.length);
            let after = self.nearest(end as f64, true).max(self.cell(start).1);
            note.length = move_toward(note.length, (after - start).max(1)).max(1);
        }
        note
    }
}

/// The current setting's nominal unit at the play-start marker.
pub fn unit(s: &State) -> Option<u32> {
    let bars = piano::bar_regions(&s.session.project, s.pattern());
    Grid::new(s, &bars).map(|grid| grid.unit(s.session.pat_pos))
}

/// What Events and Markers catch (§3): the starts and ends of the pattern's notes (the other channels' too while
/// ghost channels show), or its time markers. `skip`: notes being dragged.
fn targets(s: &State, skip: &[usize]) -> Vec<u32> {
    match s.piano.snap {
        EditorSnap::Events => {
            let ch = piano::channel(s);
            piano::notes(&s.session)
                .iter()
                .enumerate()
                .filter(|&(i, n)| !skip.contains(&i) && (s.piano.ghosts || Some(n.channel) == ch))
                .flat_map(|(_, n)| [n.position, n.position + piano::shown_len(&s.session, n)])
                .collect()
        }
        EditorSnap::Markers => s.session.project.pattern(s.pattern())
            .map_or(Vec::new(), |p| p.markers.iter().map(|m| m.position).chain(p.length).collect()),
        _ => Vec::new(),
    }
}

/// The target nearest `tick` within 5 px.
fn catch(targets: &[u32], tick: f32, ppt: f32) -> Option<u32> {
    targets
        .iter()
        .map(|&t| (t, (t as f32 - tick).abs() * ppt))
        .filter(|&(_, px)| px <= CATCH_PX)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(t, _)| t)
}

/// Where a click at `tick` lands (§5): the nearest unit (Cell: the start of the unit it is in), the tick under the
/// pointer without a unit, a note edge or marker within 5 px for Events and Markers. Alt: no snapping.
pub fn place(s: &State, g: &Geom, tick: f32, alt: bool) -> u32 {
    placement(s, g, alt)(tick)
}

/// Resolve the placement grid and catch targets once for a gesture that uses it at several ticks.
pub(crate) fn placement<'a>(s: &State, g: &'a Geom, alt: bool) -> impl Fn(f32) -> u32 + 'a {
    let points = if alt { Vec::new() } else { targets(s, &[]) };
    let grid = (!alt).then(|| Grid::new(s, &g.bars)).flatten();
    move |tick| {
        let t = tick.max(0.0);
        if let Some(c) = catch(&points, t, g.ppt) {
            return c;
        }
        match grid {
            Some(grid) if grid.snap == Snap::Cell => grid.cell(t as u32).0,
            Some(grid) => grid.nearest(f64::from(t), true),
            None => t as u32,
        }
    }
}

/// A move's or resize's distance (§5, §8): rounded to the unit, whole ticks without one; for Events and Markers
/// the dragged edge (at `from`) goes to a target within 5 px. Alt: no snapping. `skip`: the dragged notes.
pub fn delta(s: &State, g: &Geom, from: u32, dt: f32, alt: bool, skip: &[usize]) -> i64 {
    if alt {
        return dt.round() as i64;
    }
    if let Some(c) = catch(&targets(s, skip), from as f32 + dt, g.ppt) {
        return i64::from(c) - i64::from(from);
    }
    let Some(grid) = Grid::new(s, &g.bars) else { return dt.round() as i64 };
    let (origin, end, unit) = grid.region(from);
    let at = grid.cell(from).0;
    let target = f64::from(at) + f64::from(dt);
    // Keep the anchor's offset. Only crossing a meter region changes the size of the grid cell.
    if origin == 0 && end == u32::MAX || target < 0.0 {
        return (dt / unit as f32).round() as i64 * i64::from(unit);
    }
    i64::from(grid.nearest(target, dt >= 0.0)) - i64::from(at)
}

/// The start of the unit `tick` is in (the tick itself without a unit): the event panel's channel lanes set a
/// point in every unit the pointer crosses (§8).
pub fn cell(s: &State, g: &Geom, tick: f32) -> u32 {
    let tick = tick.max(0.0) as u32;
    Grid::new(s, &g.bars).map_or(tick, |grid| grid.cell(tick).0)
}

/// The Snap menu (§2). The caller opens it 11 px left of and below the button's centre (§1).
pub fn snap_menu(s: &State, x: f32, y: f32) -> Popup {
    let now = s.piano.snap;
    let radio = |p: EditorSnap| PItem::new(p.label(), Cmd::Piano(NCmd::Snap(p))).mark(Mark::Radio(now == p));
    let mut items = vec![radio(EditorSnap::Main), PItem::sep(), radio(EditorSnap::Grid(Snap::Line)), radio(EditorSnap::Grid(Snap::Cell)), PItem::sep()];
    items.extend(Snap::MENU.iter().filter(|sn| !matches!(sn, Snap::Line | Snap::Cell)).map(|&sn| radio(EditorSnap::Grid(sn))));
    items.extend([PItem::sep(), radio(EditorSnap::Events), radio(EditorSnap::Markers)]);
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// The right-click menu (§7): the length of the next notes drawn.
pub fn lengths_menu(x: f32, y: f32) -> Popup {
    let mut items = vec![PItem::head("Stock note lengths")];
    items.extend(Snap::MENU.iter().filter(|sn| !matches!(sn, Snap::Line | Snap::Cell | Snap::None)).map(|&sn| PItem::new(sn.label(), Cmd::Piano(NCmd::StockLength(sn)))));
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

/// Pick a Snap menu entry (kept in the user folder, §8).
pub fn set(s: &mut State, p: EditorSnap) -> String {
    s.piano.snap = p;
    crate::snap::save(s);
    format!("Piano roll snap: {}", p.label())
}

/// Pick a stock note length: the next notes drawn get it, the snap is unchanged (§7).
pub fn set_length(s: &mut State, sn: Snap) -> String {
    let bars = piano::bar_regions(&s.session.project, s.pattern());
    let grid = Grid { snap: sn, ppq: ppq(s), px_per_beat: s.piano.px_per_beat, bars: &bars };
    s.piano.last_len = grid.unit(s.session.pat_pos);
    format!("New notes: {}", sn.label())
}

/// The button's hint (§8).
pub fn hint(s: &State) -> String {
    format!("Snap to grid: {} (right-click: stock note lengths)", s.piano.snap.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_follows_the_zoom() {
        // §4 at PPQ 96: a step down to 10 px wide, then 1/2 beat, beat, bar; none at FL's maximum zoom.
        assert_eq!(line_unit(96, 768.0), 1);
        assert_eq!(line_unit(96, 1600.0), 1);
        assert_eq!(line_unit(96, 747.8), 24);
        assert_eq!(line_unit(96, 96.0), 24);
        assert_eq!(line_unit(96, 40.0), 24);
        assert_eq!(line_unit(96, 39.0), 48);
        assert_eq!(line_unit(96, 20.0), 48);
        assert_eq!(line_unit(96, 19.0), 96);
        assert_eq!(line_unit(96, 10.0), 96);
        assert_eq!(line_unit(96, 6.0), 384);
        // The fixed units at PPQ 96 and the settings without one.
        let u = |p: EditorSnap| unit_of(p, Snap::Line, 96, 96.0);
        assert_eq!(u(EditorSnap::Main), Some(24));
        assert_eq!(u(EditorSnap::Grid(Snap::Cell)), Some(24));
        assert_eq!(u(EditorSnap::Grid(Snap::SixthStep)), Some(4));
        assert_eq!(u(EditorSnap::Grid(Snap::ThirdStep)), Some(8));
        assert_eq!(u(EditorSnap::Grid(Snap::ThirdBeat)), Some(32));
        assert_eq!(u(EditorSnap::Grid(Snap::Bar)), Some(384));
        assert_eq!(u(EditorSnap::Grid(Snap::None)), None);
        assert_eq!(u(EditorSnap::Events), None);
        assert_eq!(u(EditorSnap::Markers), None);
        // Main reads the global snap with the piano roll's rules.
        assert_eq!(unit_of(EditorSnap::Main, Snap::Beat, 96, 96.0), Some(96));
        assert_eq!(unit_of(EditorSnap::Main, Snap::Cell, 96, 20.0), Some(48));
        assert_eq!(unit_of(EditorSnap::Main, Snap::None, 96, 96.0), None);
    }

    #[test]
    fn menus_match_the_spec() {
        let app = crate::app::App::new(None);
        let s = &app.state;
        let labels = |p: &Popup| p.items.iter().map(|i| if i.sep { "-".to_string() } else { i.label.to_string() }).collect::<Vec<_>>().join(",");
        assert_eq!(
            labels(&snap_menu(s, 0.0, 0.0)),
            "Main,-,Line,Cell,-,(none),1/6 step,1/4 step,1/3 step,1/2 step,Step,1/6 beat,1/4 beat,1/3 beat,1/2 beat,Beat,Bar,-,Events,Markers"
        );
        let l = labels(&lengths_menu(0.0, 0.0));
        assert_eq!(l, "Stock note lengths,1/6 step,1/4 step,1/3 step,1/2 step,Step,1/6 beat,1/4 beat,1/3 beat,1/2 beat,Beat,Bar");
    }
}
