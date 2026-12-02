// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The event editor's window: the title, the toolbar (menu and tools), the ruler and the level graph of one control's
//! events in the current pattern. With Edit automation in a window, a second editor is drawn behind the first.
// spec: ui/event-editor.md §2, §3, §3a (Lemon: ui/lemon-design.md)

use os_theme::design::lemon as brand;
use os_ui::kit::{self, lemon as lk};
use os_ui::{Color, Font, Rect};

use super::FrameInfo;
use crate::app::{Action, State, Ui, Win};
use crate::events::{self, EvAct, EventsUi, Tool};
use crate::icons::{self, Icon};

pub const SIZE: (f32, f32) = (720.0, 320.0);
/// The ruler and the graph, from the window's top-left; the graph's value labels sit left of it.
const RULER: Rect = Rect::new(52.0, 64.0, 660.0, 18.0);
const GRAPH: Rect = Rect::new(52.0, 82.0, 660.0, 230.0);

/// The editor in front.
pub fn rect(s: &State) -> Rect {
    rect_of(s, &s.events)
}

fn rect_of(s: &State, e: &EventsUi) -> Rect {
    if s.surface == Some(Win::Events) {
        Rect::new(0.0, 0.0, s.screen.0.max(SIZE.0), s.screen.1.max(SIZE.1))
    } else {
        Rect::new(e.pos.0, e.pos.1, SIZE.0, SIZE.1)
    }
}

/// What the window draws: the editor in front and the one behind it, if any.
pub fn bounds(s: &State) -> Rect {
    let r = rect(s);
    s.events_back.as_ref().map_or(r, |b| r.union(&rect_of(s, b))).outset(1.0)
}

/// The front editor's graph on screen.
pub fn graph(s: &State) -> Rect {
    graph_of(s, &s.events)
}

fn graph_of(s: &State, e: &EventsUi) -> Rect {
    let w = rect_of(s, e);
    Rect::new(w.x + GRAPH.x, w.y + GRAPH.y, GRAPH.w + (w.w - SIZE.0), GRAPH.h + (w.h - SIZE.1))
}

fn ruler_of(s: &State, e: &EventsUi) -> Rect {
    let w = rect_of(s, e);
    Rect::new(w.x + RULER.x, w.y + RULER.y, RULER.w + (w.w - SIZE.0), RULER.h)
}

/// The front editor's title: the control's name.
pub fn title(s: &State) -> String {
    title_of(&s.events)
}

fn title_of(e: &EventsUi) -> String {
    format!("Events - {}", e.name)
}

fn ppq(s: &State) -> f64 {
    f64::from(s.session.project.ppq.max(4))
}

/// The tick under x (unclamped).
pub fn tick_at(s: &State, x: f32) -> f64 {
    s.events.scroll + f64::from(x - graph(s).x) * ppq(s) / f64::from(s.events.px_per_beat)
}

pub fn x_of(s: &State, tick: f64) -> f32 {
    x_in(s, &s.events, tick)
}

fn x_in(s: &State, e: &EventsUi, tick: f64) -> f32 {
    graph_of(s, e).x + ((tick - e.scroll) * f64::from(e.px_per_beat) / ppq(s)) as f32
}

/// The playback marker in the current pattern, mapped from a Playlist clip in song mode.
pub(crate) fn playhead(s: &State, playing: bool, song: bool, tick: f64) -> Option<f64> {
    let start = f64::from(s.session.pat_pos);
    if song {
        let at = if playing { tick } else { f64::from(s.session.song_pos) };
        crate::piano::pattern_tick_in_song(&s.session, at).or_else(|| (!playing).then_some(start))
    } else {
        Some(if playing { tick } else { start })
    }
}

/// The graph strips that can show the marker, for repainting attached editors.
pub(crate) fn playhead_strips(s: &State, tick: f64) -> [Option<Rect>; 2] {
    let strip = |e: &EventsUi| {
        let g = graph_of(s, e);
        let x = x_in(s, e, tick).floor();
        (x >= g.x && x < g.right()).then_some(Rect::new(x, g.y, 2.0, g.h).intersect(&g))
    };
    [strip(&s.events), s.events_back.as_ref().and_then(strip)]
}

/// The level (0..1) under y.
pub fn level_at(s: &State, y: f32) -> f64 {
    let g = graph(s);
    f64::from((g.bottom() - y) / g.h).clamp(0.0, 1.0)
}

fn y_of(g: Rect, level: f64) -> f32 {
    g.bottom() - (level as f32) * g.h
}

/// Text vertically centred on `cy` from `x` (or right-aligned to `x` when `right`).
fn label(ui: &mut Ui, f: Font, x: f32, cy: f32, right: bool, col: Color, s: &str) {
    let lh = ui.c.line_height(f);
    let y = (cy - lh / 2.0).round();
    let x = if right { (x - ui.c.text_width(f, s)).round() } else { x };
    ui.c.text(f, x, y, col, s);
}

/// A toolbar button; `live`: of the editor in front (the one behind takes no clicks).
fn button(ui: &mut Ui, live: bool, r: Rect, a: Action, hint: &'static str, face: Result<&str, Icon>, on: bool) {
    let hov = live && ui.hit(r, a.clone(), hint);
    let down = live && ui.down(r, &a);
    let t = ui.t;
    kit::button(ui.c, t, r, kit::State::new(hov, down, on));
    let ink = if on && super::lemon(ui) { lk::ink_on_lit(t) } else if hov { t.tx(0xffffff) } else { t.text };
    match face {
        Ok(text) => {
            let f = Font::new(14);
            let w = ui.c.text_width(f, text);
            label(ui, f, (r.cx() - w / 2.0).round(), r.cy(), false, ink, text);
        }
        Err(icon) => icons::draw(ui.c, icon, Rect::new(r.cx() - 7.0, r.cy() - 7.0, 14.0, 14.0), ink),
    }
}

pub fn paint(ui: &mut Ui, s: &State, f: &FrameInfo) {
    let head = playhead(s, f.playing, f.song, f.tick);
    let ink = if f.playing { ui.t.playhead } else { ui.t.text_dim };
    let marker = head.map(|tick| (tick, ink));
    // Edit automation in a window: the second editor, behind the first (spec: ui/event-editor.md §3a).
    if let Some(back) = s.events_back.as_ref().filter(|_| s.surface != Some(Win::Events)) {
        paint_one(ui, s, back, false, marker);
    }
    paint_one(ui, s, &s.events, true, marker);
}

/// Editor `e`'s window. `front`: the editor edited; the one behind only takes a click, which brings it in front.
fn paint_one(ui: &mut Ui, s: &State, e: &EventsUi, front: bool, marker: Option<(f64, Color)>) {
    let t = ui.t;
    let win = rect_of(s, e);
    let (x0, y0) = (win.x, win.y);
    let at = |x: f32, y: f32, w: f32, h: f32| Rect::new(x0 + x, y0 + y, w, h);
    let lemon = super::lemon(ui);
    let (bg, line) = (t.s(0x202324), t.s(0x16191a));
    if lemon {
        lk::outlined(ui.c, win, lk::r_panel(t), line, bg);
    } else {
        ui.c.fill_rect(win, line);
        ui.c.fill_rect(win.inset(1.0), bg);
    }
    let close = at(win.w - 20.0, 10.0, 10.0, 10.0);
    let hov = if front {
        ui.hit(win, Action::Swallow, "");
        ui.hit(at(1.0, 1.0, win.w - 2.0, 29.0), Action::WinDrag(Win::Events), "");
        super::close_button(ui, close.outset(3.0), close.outset(3.0), Action::CloseWin(Win::Events), "Close")
    } else {
        ui.hit(win, Action::Events(EvAct::Front), "Event editor: click to bring it in front");
        false
    };
    label(ui, Font::new(17), x0 + 9.0, y0 + 15.0, false, if front { t.text } else { t.text_dim }, &title_of(e));
    icons::draw(ui.c, Icon::Close, close.outset(1.0), if hov { t.tx(0xffffff) } else { t.glyph });

    // The toolbar: the menu, then the tools.
    button(ui, front, at(8.0, 34.0, 60.0, 24.0), Action::Events(EvAct::Menu), "Event editor menu", Ok("Menu"), false);
    let tools = [
        (Tool::Draw, "Draw", "Draw (left: freehand, right: line)"),
        (Tool::Paint, "Paint", "Paint (draw ignoring the snap)"),
        (Tool::Erase, "Erase", "Erase events"),
        (Tool::Interpolate, "Interp.", "Interpolate (left: straight, right: smooth)"),
        (Tool::Select, "Select", "Select a stretch of time"),
        (Tool::Zoom, "Zoom", "Zoom (Z; click: in, drag: on the stretch, right-click: out)"),
    ];
    for (i, (tool, text, hint)) in tools.into_iter().enumerate() {
        button(ui, front, at(80.0 + 64.0 * i as f32, 34.0, 60.0, 24.0), Action::Events(EvAct::Tool(tool)), hint, Ok(text), e.tool == tool);
    }

    let g = graph_of(s, e);
    let r = ruler_of(s, e);
    let len = f64::from(s.session.project.pattern_length(s.pattern()));
    let accent = if lemon { t.brand_lit(brand::MAIN) } else { Color::rgb(0x8fb35c) };
    let lines = grid_lines(s, e);

    // The ruler: bar numbers.
    if front {
        ui.hit(r, Action::Events(EvAct::Ruler), "Event editor: drag to select a stretch of time");
    }
    ui.c.fill_rect(r, t.s(0x2a2e30));
    ui.c.push_clip(r);
    if let Some((a, b)) = e.sel {
        let (xa, xb) = (x_in(s, e, f64::from(a)), x_in(s, e, f64::from(b)));
        ui.c.fill_rect(Rect::new(xa, r.y, (xb - xa).max(1.0), r.h), accent.mix(t.s(0x2a2e30), 0.5));
    }
    for &(x, number) in &lines {
        let Some(number) = number else { continue };
        ui.c.fill_rect(Rect::new(x.floor(), r.y + 9.0, 1.0, 9.0), t.text_dim);
        label(ui, Font::new(12), x.floor() + 3.0, r.y + 6.0, false, t.text_dim, &number.to_string());
    }
    if let Some(p) = s.session.project.pattern(s.pattern()) {
        for m in &p.markers {
            let x = x_in(s, e, f64::from(m.position));
            if r.x <= x && x < r.right() {
                ui.c.fill_rect(Rect::new(x, r.bottom() - 5.0, 5.0, 5.0), accent);
                ui.c.text_clip(Font::new(12), x + 7.0, r.bottom() - 12.0, r.right() - x, accent, &m.name);
            }
        }
    }
    ui.c.pop_clip();

    // The graph: background, past the pattern's end darker, beat and bar lines.
    if front {
        ui.hit(g, Action::Events(EvAct::Graph), "Event editor: left drag draws, right drag draws a line");
    }
    let custom_grid = t.ee_grid;
    let grid = custom_grid.unwrap_or_else(|| t.s(0x34393b));
    let beyond = custom_grid.map_or_else(|| t.s(0x2b2f31), |c| c.shade(-0.12));
    let beat_line = custom_grid.map_or_else(|| t.s(0x3c4144), |c| c.shade(0.06));
    let bar_line = custom_grid.map_or_else(|| t.s(0x4a5053), |c| c.shade(0.14));
    let stroke = super::settings::grid_stroke(ui.c.scale);
    ui.c.fill_rect(g, grid);
    ui.c.push_clip(g);
    let end_x = x_in(s, e, len);
    if end_x < g.right() {
        ui.c.fill_rect(Rect::new(end_x.max(g.x), g.y, g.right() - end_x.max(g.x), g.h), beyond);
    }
    if e.grid {
        for &(x, bar) in &lines {
            let col = if bar.is_some() { bar_line } else { beat_line };
            let bg = if x < end_x { grid } else { beyond };
            ui.c.fill_rect(Rect::new(x, g.y, stroke, g.h), t.ee_line(bg, col));
        }
    }
    // A bipolar control's centre.
    let bipolar = os_model::target::bipolar(e.target);
    let base = if bipolar { y_of(g, 0.5) } else { g.bottom() };
    if bipolar {
        ui.c.fill_rect(Rect::new(g.x, base.round(), g.w, stroke), t.ee_line(grid, bar_line));
    }
    if let Some((a, b)) = e.sel {
        let (xa, xb) = (x_in(s, e, f64::from(a)), x_in(s, e, f64::from(b)));
        ui.c.fill_rect(Rect::new(xa, g.y, (xb - xa).max(1.0), g.h), t.s(0x46525a));
    }
    if e.note_starts {
        if let Some(channel) = s.session.project.channels.get(s.selected_channel) {
            let left = e.scroll.max(0.0) as u32;
            let notes = crate::piano::notes(&s.session);
            for note in &notes[notes.partition_point(|n| n.position < left)..] {
                let x = x_in(s, e, f64::from(note.position));
                if x > g.right() {
                    break;
                }
                if note.channel == channel.index {
                    ui.c.fill_rect(Rect::new(x, g.y, stroke, g.h), t.text_dim.mix(grid, 0.65));
                }
            }
        }
    }

    // The events: each one's level held until the next.
    let points = events::points_of(s, e.target);
    let fill = accent.mix(grid, 0.55);
    for (i, &(tick, v)) in points.iter().enumerate() {
        let xa = x_in(s, e, f64::from(tick)).floor();
        let xb = points.get(i + 1).map_or(g.right(), |n| x_in(s, e, f64::from(n.0)).floor());
        if xb < g.x || xa > g.right() {
            continue;
        }
        let y = y_of(g, events::level(e.range, v)).round();
        let top = y.min(base);
        ui.c.fill_rect(Rect::new(xa, top, (xb - xa).max(1.0), (base - y).abs().max(1.0)), fill);
        ui.c.fill_rect(Rect::new(xa, y - 1.0, (xb - xa).max(1.0), 2.0), accent);
        ui.c.fill_rect(Rect::new(xa, top, 1.0, (base - y).abs().max(1.0)), accent);
    }
    if let Some(((ta, la), (tb, lb))) = e.line {
        let (xa, xb) = (x_in(s, e, f64::from(ta)), x_in(s, e, f64::from(tb)));
        ui.c.line(xa, y_of(g, la), xb, y_of(g, lb), 2.0, t.tx(0xffffff));
    }
    if let Some((tick, ink)) = marker {
        let x = x_in(s, e, tick).floor();
        ui.c.fill_rect(Rect::new(x, g.y, 2.0, g.h), ink);
    }
    ui.c.pop_clip();
    ui.c.stroke_rrect(g, 0.0, 1.0, line);

    // The levels at the top, the middle and the bottom, in the setting's own stored unit.
    for lv in [1.0, 0.5, 0.0] {
        let text = events::value(e.range, lv).to_string();
        label(ui, Font::new(12), g.x - 6.0, y_of(g, lv).clamp(g.y + 6.0, g.bottom() - 6.0), true, t.text_dim, &text);
    }
    if points.is_empty() {
        let msg = "No events for this control in this pattern: draw some";
        let w = ui.c.text_width(Font::new(14), msg);
        label(ui, Font::new(14), (g.cx() - w / 2.0).round(), g.cy(), false, t.text_dim, msg);
    }
}

/// Visible beat and numbered bar lines on the pattern's own time-signature grid.
fn grid_lines(s: &State, e: &EventsUi) -> Vec<(f32, Option<u32>)> {
    let regions = s.session.project.pattern_bars(s.pattern());
    let g = graph_of(s, e);
    let mut out = Vec::new();
    let mut bars = 1u32;
    for (i, &(start, bar, (beats, _))) in regions.iter().enumerate() {
        let end = regions.get(i + 1).map_or(u32::MAX, |r| r.0);
        let beat = (bar / u32::from(beats.max(1))).max(1);
        let step = if e.px_per_beat >= 12.0 && bar % beat == 0 { beat } else { bar };
        let first = ((e.scroll - f64::from(start)) / f64::from(step)).floor().max(0.0) as u32;
        let mut tick = start.saturating_add(first.saturating_mul(step));
        while tick < end {
            let x = x_in(s, e, f64::from(tick)).floor();
            if x > g.right() {
                break;
            }
            let delta = tick - start;
            out.push((x, (delta % bar == 0).then(|| bars.saturating_add(delta / bar))));
            tick = tick.saturating_add(step);
        }
        bars = bars.saturating_add((end - start).div_ceil(bar));
    }
    out
}
