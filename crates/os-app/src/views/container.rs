// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The container's window: the member list, the 2D Patcher visual node-graph editor (draggable nodes, curved audio
//! and event cables, port-to-port wiring, auxiliary ports), event inputs, and Macros.
// spec: plugins/patcher/README.md §4 slice 1, §4.3, §4.4

use std::collections::BTreeMap;

use os_ui::kit::lemon as lk;
use os_ui::{Font, Rect};

use super::{FrameInfo, Look};
use crate::app::{Action, State, Ui, Win};
use crate::container::{level_text, member_count, members, AudioEndpoint, AudioRoute, CAct, Member, Panel};
use crate::icons::{self, Icon};
use crate::knobs::KnobId;

pub const W: f32 = 330.0;
const TITLE_H: f32 = 30.0;
/// The knobs' captions, then the rows from here.
const TOP: f32 = 48.0;
pub const ROW_H: f32 = 34.0;
/// Under the rows: Add effect and the margin.
const FOOT: f32 = 40.0;
/// The knobs' centres and the menu button, from the window's right edge.
const WET_X: f32 = 108.0;
const DRY_X: f32 = 68.0;
const MENU_X: f32 = 34.0;
const ROUTING_W: f32 = 464.0;
const NODE_H: f32 = 28.0;

/// Visual Patcher 2D node-graph canvas dimensions.
pub const GRAPH_W: f32 = 640.0;
pub const GRAPH_H: f32 = 390.0;
pub const CARD_W: f32 = 120.0;
pub const CARD_H: f32 = 36.0;
const PORT_OFFSET: f32 = 8.0;
const CANVAS_PAD: f32 = 10.0;

/// The window's height for `n` members (an empty list keeps one row for "(empty)").
fn height(n: usize) -> f32 {
    TOP + ROW_H * n.max(1) as f32 + FOOT
}

pub fn rect(s: &State) -> Rect {
    let (t, k) = s.container.at;
    let n = member_count(&s.session, t, k).unwrap_or(0);
    match s.container.panel {
        Panel::Macros => {
            let count = crate::container::macros(&s.session, t, k).len();
            Rect::new(s.container.pos.0, s.container.pos.1, ROUTING_W, TOP + ROW_H * count.div_ceil(2).max(1) as f32 + FOOT)
        }
        Panel::Audio => Rect::new(s.container.pos.0, s.container.pos.1, GRAPH_W, GRAPH_H),
        Panel::Notes => Rect::new(s.container.pos.0, s.container.pos.1, ROUTING_W, TOP + NODE_H * (n + 2) as f32 + FOOT),
        Panel::Members => Rect::new(s.container.pos.0, s.container.pos.1, W, height(n)),
    }
}

pub fn graph_canvas(win: Rect) -> Rect {
    Rect::new(win.x + CANVAS_PAD, win.y + TOP, win.w - CANVAS_PAD * 2.0, win.h - TOP - FOOT)
}

pub fn clamp_node_pos(canvas: Rect, pos: (f32, f32)) -> (f32, f32) {
    let max_x = (canvas.w - CARD_W - 14.0).max(14.0);
    let max_y = (canvas.h - CARD_H - 20.0).max(8.0);
    (pos.0.clamp(14.0, max_x), pos.1.clamp(8.0, max_y))
}

/// Computes a clean left-to-right topological layout for Input, members, and Output on `canvas`.
pub fn auto_layout(canvas: Rect, list: &[Member], routes: &[AudioRoute]) -> BTreeMap<AudioEndpoint, (f32, f32)> {
    use AudioEndpoint::{Input, Member as Port, Output};

    let mut depth: BTreeMap<u32, usize> = BTreeMap::new();
    for m in list {
        depth.insert(m.id, 1);
    }
    // Relax topological column depths along forward audio routes (bounded by member count to stay cycle-safe).
    for _ in 0..list.len().max(1) {
        let mut changed = false;
        for r in routes {
            let src_d = match r.from.member() {
                None => 0,
                Some(id) => *depth.get(&id).unwrap_or(&1),
            };
            if let Some(dst_id) = r.to.member()
                && let Some(d) = depth.get_mut(&dst_id)
                && *d < src_d + 1
            {
                *d = (src_d + 1).min(list.len().max(1));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let max_col = depth.values().copied().max().unwrap_or(0) + 1;
    let mut columns: BTreeMap<usize, Vec<AudioEndpoint>> = BTreeMap::new();
    columns.entry(0).or_default().push(Input);
    for m in list {
        let col = *depth.get(&m.id).unwrap_or(&1);
        columns.entry(col).or_default().push(Port(m.id));
    }
    columns.entry(max_col).or_default().push(Output);

    let usable_w = (canvas.w - CARD_W - 36.0).max(1.0);
    let mut out = BTreeMap::new();
    for (col, nodes) in columns {
        let x = 18.0 + if max_col == 0 { 0.0 } else { usable_w * col as f32 / max_col as f32 };
        let count = nodes.len();
        let spacing = (CARD_H + 22.0).min((canvas.h - 24.0) / count.max(1) as f32);
        let total_h = spacing * count.saturating_sub(1) as f32 + CARD_H;
        let y0 = ((canvas.h - total_h) * 0.5).max(10.0);
        for (i, ep) in nodes.into_iter().enumerate() {
            out.insert(ep, clamp_node_pos(canvas, (x, y0 + i as f32 * spacing)));
        }
    }
    out
}

/// Returns the current 2D canvas position for every node (user-dragged override or topological default).
pub fn node_positions(s: &State, canvas: Rect, list: &[Member], routes: &[AudioRoute]) -> BTreeMap<AudioEndpoint, (f32, f32)> {
    let mut pos = auto_layout(canvas, list, routes);
    for (&ep, &custom) in &s.container.node_pos {
        if pos.contains_key(&ep) {
            pos.insert(ep, clamp_node_pos(canvas, custom));
        }
    }
    pos
}

pub fn bounds(s: &State) -> Rect {
    rect(s).outset(1.0)
}

pub fn paint(ui: &mut Ui, s: &State, _f: &FrameInfo) {
    let t = ui.t;
    let win = rect(s);
    let (x0, y0) = (win.x, win.y);
    let lemon = super::lemon(ui);
    let (bg, line) = (t.s(0x2f3335), t.s(0x16191a));
    if lemon {
        lk::outlined(ui.c, win, lk::r_panel(t), line, bg);
    } else {
        ui.c.fill_rect(win, line);
        ui.c.fill_rect(win.inset(1.0), bg);
    }
    ui.hit(win, Action::Swallow, "");
    let (track, slot) = s.container.at;
    let title = crate::container::title(&s.session, track, slot).unwrap_or_else(|| "Container".into());
    let presets = Rect::new(win.right() - 105.0, y0 + 4.0, 72.0, 22.0);
    let macro_button = Rect::new(presets.x - 72.0, y0 + 4.0, 66.0, 22.0);
    let show_macros = matches!(s.container.panel, Panel::Members | Panel::Audio);
    let title_end = if show_macros { macro_button.x } else { presets.x };
    ui.hit(Rect::new(x0 + 1.0, y0 + 1.0, title_end - x0 - 3.0, TITLE_H - 4.0), Action::WinDrag(Win::Container), "");
    let title_font = Font::new(17);
    let title_y = (y0 + TITLE_H / 2.0 - ui.c.line_height(title_font) / 2.0).round();
    ui.c.text_clip(title_font, x0 + 9.0, title_y, title_end - x0 - 14.0, t.text, &title);
    if show_macros {
        routing_button(ui, macro_button, CAct::Panel(Panel::Macros), "Macros", true);
    }
    routing_button(ui, presets, CAct::Presets, "Presets", true);
    let close = Rect::new(win.right() - 20.0, y0 + 10.0, 10.0, 10.0);
    let hov = super::close_button(ui, close.outset(4.0), close.outset(3.0), Action::CloseWin(Win::Container), "Close");
    icons::draw(ui.c, Icon::Close, close.outset(1.0), if hov { t.tx(0xffffff) } else { t.glyph });

    if s.container.panel == Panel::Macros {
        return macros(ui, s, win);
    }
    let list = members(&s.session, track, slot).unwrap_or_default();
    match s.container.panel {
        Panel::Audio => return routing(ui, s, win, &list),
        Panel::Notes => return note_inputs(ui, s, win, &list),
        Panel::Members | Panel::Macros => {}
    }
    let small = Font::new(9);
    let lf = Font::new(15);
    let (wx, dx, mx) = (x0 + W - WET_X, x0 + W - DRY_X, x0 + W - MENU_X);
    super::strum::label(ui, small, wx, y0 + TOP - 8.0, 0, t.text_dim, "WET");
    super::strum::label(ui, small, dx, y0 + TOP - 8.0, 0, t.text_dim, "DRY");
    if list.is_empty() {
        super::strum::label(ui, lf, x0 + 12.0, y0 + TOP + ROW_H / 2.0, -1, t.text_faint, "(empty)");
    }
    for (i, m) in list.iter().enumerate() {
        let row = Rect::new(x0 + 4.0, y0 + TOP + ROW_H * i as f32, W - 8.0, ROW_H);
        if i > 0 {
            ui.c.fill_rect(Rect::new(row.x, row.y, row.w, 1.0), t.s(0x272a2c));
        }
        let name = m.shown();
        let found = crate::container::member_key(&s.session, crate::container::place_key(track, slot), m.id).is_some();
        let name_r = Rect::new(row.x, row.y, row.w - WET_X - 18.0, row.h);
        let hint = if found { format!("Open {name}'s window (right-click: its menu)") } else { format!("{name} was not found (right-click: its menu)") };
        let hov = ui.hit(name_r, Action::Container(CAct::Open(i)), hint);
        let ink = if !found { t.text_faint } else if hov { t.tx(0xffffff) } else { t.text };
        if let Some(c) = m.color {
            ui.c.fill_rect(Rect::new(row.x, row.y + 6.0, 3.0, row.h - 12.0), super::rgb(c));
        }
        super::strum::label(ui, lf, row.x + 6.0, row.cy(), -1, t.text_dim, &format!("{}.", i + 1));
        let mut nx = row.x + 26.0;
        if let Some(icon) = m.icon {
            icons::draw(ui.c, icon, Rect::new(nx, row.cy() - 7.0, 14.0, 14.0), ink);
            nx += 18.0;
        }
        let ty = (row.cy() - ui.c.line_height(lf) / 2.0).round();
        ui.c.text_clip(lf, nx, ty, name_r.right() - nx - 2.0, ink, name);
        for (cx, wet) in [(wx, true), (dx, false)] {
            let id = KnobId::Member(track, slot, m.id, wet);
            let v = s.knob(id);
            ui.hit(Rect::new(cx - 15.0, row.cy() - 15.0, 30.0, 30.0), Action::Knob(id), level_text(name, wet, v));
            super::knob(ui, cx, row.cy(), 11.0, s.knob_at(id, cx, row.cy(), 13.0), false, t.text, t.text_dim);
        }
        let b = Rect::new(mx - 12.0, row.cy() - 11.0, 24.0, 22.0);
        let hov = ui.hit(b, Action::Container(CAct::Menu(i)), "Menu: open, levels, move, remove");
        super::button_face(ui, b, if hov { Look::Hover } else { Look::Off });
        icons::draw(ui.c, Icon::ArrowRight, b.inset(5.0), if hov { t.tx(0xffffff) } else { t.glyph });
    }
    let add = Rect::new(x0 + 10.0, win.bottom() - FOOT + 8.0, 112.0, 24.0);
    let full = list.len() >= crate::container::MAX_MEMBERS;
    let channel = slot == crate::container::CHANNEL;
    let hint = match (full, channel) {
        (true, _) => "The container is full (15 plugins)",
        (false, true) => "Add an instrument or an effect at the end of the chain",
        (false, false) => "Add an effect at the end of the chain",
    };
    let hov = ui.hit(add, Action::Container(CAct::Add), hint);
    super::button_face(ui, add, if hov { Look::Hover } else { Look::Off });
    let ink = if full { t.text_faint } else if hov { t.tx(0xffffff) } else { t.text };
    icons::draw(ui.c, Icon::Plus, Rect::new(add.x + 6.0, add.cy() - 6.0, 12.0, 12.0), ink);
    super::strum::label(ui, lf, add.x + 22.0, add.cy(), -1, ink, if channel { "Add plugin" } else { "Add effect" });
    let audio = Rect::new(add.right() + 8.0, add.y, 98.0, add.h);
    routing_button(ui, audio, CAct::Panel(Panel::Audio), "Map / Graph", true);
    if channel {
        routing_button(ui, Rect::new(audio.right() + 8.0, add.y, 82.0, add.h), CAct::Panel(Panel::Notes), "Event inputs", true);
    }
}

fn routing_button(ui: &mut Ui, rect: Rect, action: CAct, label: &str, enabled: bool) {
    let hovered = enabled && ui.hit(rect, Action::Container(action), label.to_owned());
    super::button_face(ui, rect, if hovered { Look::Hover } else { Look::Off });
    let ink = if enabled { ui.t.text } else { ui.t.text_faint };
    ui.c.text_center(Font::new(14), rect, ink, label);
}

fn macros(ui: &mut Ui, s: &State, win: Rect) {
    let (t, k) = s.container.at;
    let controls = crate::container::macros(&s.session, t, k);
    let w = (win.w - 28.0) / 2.0;
    if controls.is_empty() {
        ui.c.text_clip(Font::new(15), win.x + 12.0, win.y + TOP, win.w - 24.0, ui.t.text_dim, "Add a macro to control member parameters together.");
    }
    for (i, m) in controls.iter().enumerate() {
        let x = win.x + 10.0 + (i % 2) as f32 * (w + 8.0);
        let y = win.y + TOP + (i / 2) as f32 * ROW_H;
        let row = Rect::new(x, y, w, ROW_H - 4.0);
        let menu = Rect::new(row.right() - 31.0, row.y + 3.0, 27.0, 24.0);
        let name = Rect::new(row.x + 35.0, row.y, row.w - 67.0, row.h);
        ui.c.fill_rrect(row, 4.0, ui.t.button_hi);
        let id = KnobId::Macro(t, k, m.id);
        let value = crate::container::live_macro_value(&s.session, t, k, m.id).unwrap_or(m.value);
        let (cx, cy) = (row.x + 17.0, row.cy());
        ui.hit(Rect::new(cx - 14.0, cy - 14.0, 28.0, 28.0), Action::Knob(id), format!("{}  {:.0}%", m.name, value * 100.0));
        super::knob(ui, cx, cy, 11.0, value, false, ui.t.text, ui.t.text_dim);
        let action = Action::Container(CAct::MacroMenu(m.id));
        let hover = ui.hit(name, action.clone(), m.name.clone());
        ui.c.text_clip(Font::new(15), name.x, name.y + 5.0, name.w, if hover { ui.t.accent } else { ui.t.text }, &m.name);
        let menu_hover = ui.hit(menu, action, "Macro settings and connections");
        icons::draw(ui.c, Icon::ArrowRight, menu.inset(5.0), if menu_hover { ui.t.accent } else { ui.t.glyph });
    }
    let y = win.bottom() - 30.0;
    routing_button(ui, Rect::new(win.x + 10.0, y, 90.0, 24.0), CAct::Panel(Panel::Members), "Members", true);
    routing_button(ui, Rect::new(win.x + 108.0, y, 90.0, 24.0), CAct::Panel(Panel::Audio), "Map / Graph", true);
    routing_button(ui, Rect::new(win.right() - 112.0, y, 102.0, 24.0), CAct::AddMacro, "Add macro", controls.len() < crate::container::MACRO_COUNT);
}

fn draw_bezier(ui: &mut Ui, from: (f32, f32), to: (f32, f32), width: f32, color: os_ui::Color) {
    let dx = ((to.0 - from.0).abs() * 0.5).clamp(28.0, 120.0);
    let p1 = (from.0 + dx, from.1);
    let p2 = (to.0 - dx, to.1);
    const STEPS: usize = 16;
    let mut pts = [(0.0f32, 0.0f32); STEPS + 1];
    for (i, slot) in pts.iter_mut().enumerate() {
        let t = i as f32 / STEPS as f32;
        let u = 1.0 - t;
        let x = u * u * u * from.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * to.0;
        let y = u * u * u * from.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * to.1;
        *slot = (x, y);
    }
    ui.c.polyline(&pts, width, color);
}

fn aux_pill(card: Rect, output: bool) -> Rect {
    let w = 48.0;
    let h = 15.0;
    let x = if output { card.right() - w } else { card.x };
    Rect::new(x, card.bottom() + 2.0, w, h)
}

fn routing(ui: &mut Ui, s: &State, win: Rect, list: &[Member]) {
    use AudioEndpoint::{Input, InputAux, Member as Port, MemberAux as Aux, Output, OutputAux};

    let (t, k) = s.container.at;
    let routes = crate::container_ui::shown_audio_routes(s, t, k, list);
    let canvas = graph_canvas(win);
    let positions = node_positions(s, canvas, list, &routes);

    let hint = "Drag nodes to arrange · Drag output dot to input dot to connect · Double-click node to open · Right-click input for gain/disconnect";
    ui.c.text_clip(Font::new(12), win.x + 10.0, win.y + TITLE_H + 1.0, win.w - 20.0, ui.t.text_dim, hint);

    // Recessed 2D Patcher canvas with subtle dot grid.
    ui.c.fill_rrect(canvas, 4.0, ui.t.s(0x202325));
    let dot = ui.t.s(0x32373a);
    let mut gx = canvas.x + 16.0;
    while gx < canvas.right() - 8.0 {
        let mut gy = canvas.y + 16.0;
        while gy < canvas.bottom() - 8.0 {
            ui.c.fill_rect(Rect::new(gx, gy, 1.5, 1.5), dot);
            gy += 20.0;
        }
        gx += 20.0;
    }

    let card_of = |ep: AudioEndpoint| -> Option<Rect> {
        let base = match ep {
            InputAux(_) => Input,
            OutputAux(_) => Output,
            _ => ep.member().map_or(ep, Port),
        };
        let &(rx, ry) = positions.get(&base)?;
        Some(Rect::new(canvas.x + rx, canvas.y + ry, CARD_W, CARD_H))
    };

    let port_point = |ep: AudioEndpoint, output: bool| -> Option<(f32, f32)> {
        let card = card_of(ep)?;
        if matches!(ep, Aux(..) | InputAux(_) | OutputAux(_)) {
            let pill = aux_pill(card, output);
            Some((if output { pill.right() + 3.0 } else { pill.x - 3.0 }, pill.cy()))
        } else {
            Some((if output { card.right() + PORT_OFFSET } else { card.x - PORT_OFFSET }, card.cy()))
        }
    };

    // Draw MIDI/event routes on instrument containers in distinct cyan/mint so audio + note flow are both visible.
    if k == crate::container::CHANNEL {
        let note_color = ui.t.s(0x4bc0c8);
        let selected = crate::container::note_inputs(&s.session, t);
        if let Some(in_card) = card_of(Input) {
            let from = (in_card.right() + PORT_OFFSET, in_card.y + 9.0);
            for m in list.iter().filter(|m| m.instrument) {
                if selected.as_ref().is_none_or(|ids| ids.contains(&m.id))
                    && let Some(m_card) = card_of(Port(m.id))
                {
                    let to = (m_card.x - PORT_OFFSET, m_card.y + 9.0);
                    draw_bezier(ui, from, to, 1.3, note_color);
                }
            }
        }
        for route in crate::container::note_routes(&s.session, t) {
            if let (Some(a), Some(b)) = (card_of(Port(route.from)), card_of(Port(route.to))) {
                draw_bezier(ui, (a.right() + PORT_OFFSET, a.y + 9.0), (b.x - PORT_OFFSET, b.y + 9.0), 1.5, note_color);
            }
        }
    }

    // Draw curved cubic Bézier audio cables with gain shading and midpoint badge when gain != 100%.
    for route in &routes {
        let (Some(from), Some(to)) = (port_point(route.from, true), port_point(route.to, false)) else { continue };
        let ink = ui.t.text_faint.mix(ui.t.accent, 0.25 + route.gain.clamp(0.0, 1.0) * 0.75);
        draw_bezier(ui, from, to, 2.0, ink);
        let pct = (route.gain * 100.0).round() as i32;
        if pct != 100 {
            let mid = ((from.0 + to.0) * 0.5, (from.1 + to.1) * 0.5);
            let badge = Rect::new(mid.0 - 15.0, mid.1 - 7.0, 30.0, 14.0);
            ui.c.fill_rrect(badge, 3.0, ui.t.s(0x1b1e20));
            ui.c.text_center(Font::new(10), badge, ink, &format!("{pct}%"));
        }
    }

    // Live drag-to-connect cable preview.
    if let Some(source) = s.container.route_from
        && let Some(from) = port_point(source, true)
        && win.contains(ui.mouse.0, ui.mouse.1)
    {
        draw_bezier(ui, from, ui.mouse, 2.0, ui.t.accent);
    }

    // Render all 2D node cards (Input, members, Output).
    let mut node_list: Vec<(AudioEndpoint, &str, Option<os_model::Rgb>, Option<Icon>, bool)> = Vec::with_capacity(list.len() + 2);
    node_list.push((Input, "From Lemon Studio", Some(os_model::Rgb::new(82, 168, 120)), None, true));
    for m in list {
        let found = crate::container::member_key(&s.session, crate::container::place_key(t, k), m.id).is_some();
        node_list.push((Port(m.id), m.shown(), m.color, m.icon, found));
    }
    node_list.push((Output, "To Lemon Studio", Some(os_model::Rgb::new(220, 140, 72)), None, true));

    for (endpoint, label, color, icon, found) in node_list {
        let Some(card) = card_of(endpoint) else { continue };
        let body_hint = match endpoint {
            Port(_) => format!("Drag {label} · Double-click to open editor · Right-click for menu"),
            _ => format!("Drag {label} on the map"),
        };
        let body_hov = ui.hit(card, Action::Container(CAct::GraphNode(endpoint)), body_hint);
        let fill = if body_hov { ui.t.button_hi } else { ui.t.button };
        ui.c.fill_rrect(card, 5.0, fill);
        let bar_color = color.map(super::rgb).unwrap_or(ui.t.accent);
        ui.c.fill_rect(Rect::new(card.x + 2.0, card.y + 4.0, 3.0, card.h - 8.0), bar_color);

        let ink = if !found { ui.t.text_faint } else if body_hov { ui.t.tx(0xffffff) } else { ui.t.text };
        let mut tx = card.x + 9.0;
        if let Some(ic) = icon {
            icons::draw(ui.c, ic, Rect::new(tx, card.cy() - 6.0, 12.0, 12.0), ink);
            tx += 15.0;
        }
        let lf = Font::new(13);
        let ty = (card.cy() - ui.c.line_height(lf) / 2.0).round();
        ui.c.text_clip(lf, tx, ty, card.right() - tx - 5.0, ink, label);

        // Input port dot (left side).
        if endpoint != Input {
            let (px, py) = (card.x - PORT_OFFSET, card.cy());
            let area = Rect::new(px - 8.0, py - 8.0, 16.0, 16.0);
            let hovered = ui.hit(area, Action::Container(CAct::AudioDestination(endpoint)), format!("Audio input: {label} (right-click: edit cables)"));
            ui.c.fill_circle(px, py, if hovered { 5.0 } else { 4.0 }, if hovered { ui.t.accent } else { ui.t.text_dim });
        }
        // Output port dot (right side).
        if endpoint != Output {
            let (px, py) = (card.right() + PORT_OFFSET, card.cy());
            let area = Rect::new(px - 8.0, py - 8.0, 16.0, 16.0);
            let hovered = ui.hit(area, Action::Container(CAct::AudioSource(endpoint)), format!("Audio output: {label} (drag to an input)"));
            let selected = s.container.route_from == Some(endpoint);
            ui.c.fill_circle(px, py, if hovered || selected { 5.0 } else { 4.0 }, if hovered || selected { ui.t.accent } else { ui.t.text_dim });
        }

        // Auxiliary port pills (preserving exact CAct targets).
        if endpoint == Input && k != crate::container::CHANNEL {
            routing_button(ui, aux_pill(card, true), CAct::ContainerAudioInputs, "Aux in", true);
        }
        if endpoint == Output {
            routing_button(ui, aux_pill(card, false), CAct::ContainerAudioOutputs, "Aux out", true);
        }
        if let Port(id) = endpoint {
            for output in [false, true] {
                let advertised = crate::container::auxiliary_audio_ports(&s.session, t, k, id, output).iter().any(Option::is_some);
                let connected = routes.iter().any(|route|
                    matches!(if output { route.from } else { route.to }, Aux(owner, _) if owner == id)
                );
                if advertised || connected {
                    routing_button(ui, aux_pill(card, output), CAct::AuxiliaryAudioPorts(id, output),
                        if output { "Aux out" } else { "Aux in" }, true);
                }
            }
        }
    }

    // Graph footer controls.
    let y = win.bottom() - 30.0;
    let channel = k == crate::container::CHANNEL;
    routing_button(ui, Rect::new(win.x + 10.0, y, 76.0, 24.0), CAct::Panel(Panel::Members), "Members", true);
    routing_button(ui, Rect::new(win.x + 92.0, y, 88.0, 24.0), CAct::Add, if channel { "Add plugin" } else { "Add effect" }, list.len() < crate::container::MAX_MEMBERS);
    routing_button(ui, Rect::new(win.x + 186.0, y, 84.0, 24.0), CAct::AutoLayout, "Auto layout", true);
    if channel {
        routing_button(ui, Rect::new(win.x + 276.0, y, 102.0, 24.0), CAct::ChannelOutputTracks, "Mixer outputs", true);
    }
    let explicit = crate::container::audio_routes(&s.session, t, k).is_some();
    routing_button(ui, Rect::new(win.right() - 145.0, y, 135.0, 24.0), CAct::RestoreSerial, "Restore serial chain", explicit);
}

fn note_inputs(ui: &mut Ui, s: &State, win: Rect, list: &[Member]) {
    let track = s.container.at.0;
    let selected = crate::container::note_inputs(&s.session, track);
    let routes = crate::container::note_routes(&s.session, track);
    let source = Rect::new(win.x + 14.0, win.y + TOP, 128.0, 24.0);
    ui.c.fill_rrect(source, 4.0, ui.t.button_hi);
    ui.c.text_center(Font::new(15), source, ui.t.text, "Channel input");
    let line = (source.right() + 15.0, source.cy());
    for (row, member) in list.iter().filter(|m| m.instrument).enumerate() {
        let cable_count = routes.iter().filter(|route| route.from == member.id).count();
        let note_out = cable_count > 0 || crate::container::sends_notes(&s.session, track, member.id);
        let y = source.y + row as f32 * NODE_H;
        let w = win.w - if note_out { 303.0 } else { 206.0 };
        let r = Rect::new(win.x + 190.0, y, w, source.h);
        let connected = selected.as_ref().is_none_or(|ids| ids.contains(&member.id));
        let hint = if connected { "Disconnect channel input from" } else { "Connect channel input to" };
        let hover = ui.hit(r, Action::Container(CAct::ToggleNoteInput(member.id)), format!("{hint} {}", member.shown()));
        let ink = if connected { ui.t.accent } else { ui.t.text_faint };
        if connected {
            ui.c.polyline(&[(source.right(), source.cy()), line, (line.0, r.cy()), (r.x, r.cy())], 1.5, ink);
        }
        ui.c.fill_rrect(r, 4.0, if hover { ui.t.button_hi } else { ui.t.button });
        ui.c.fill_circle(r.x + 9.0, r.cy(), 3.0, ink);
        ui.c.text_clip(Font::new(15), r.x + 17.0, r.y + 3.0, r.w - 24.0, ui.t.text, member.shown());
        if note_out {
            let caption = if cable_count > 0 { format!("Event out ({cable_count})") } else { "Event out".into() };
            let button = Rect::new(r.right() + 8.0, y, 89.0, source.h);
            routing_button(ui, button, CAct::NoteRouteMenu(member.id), &caption, true);
        }
    }
    if !list.iter().any(|m| m.instrument) {
        ui.c.text(Font::new(14), win.x + 190.0, source.y + 3.0, ui.t.text_dim, "Add an instrument to send it events.");
    }
    let y = win.bottom() - 30.0;
    routing_button(ui, Rect::new(win.x + 10.0, y, 90.0, 24.0), CAct::Panel(Panel::Members), "Members", true);
    routing_button(ui, Rect::new(win.x + 108.0, y, 90.0, 24.0), CAct::Panel(Panel::Audio), "Map / Graph", true);
    routing_button(ui, Rect::new(win.right() - 145.0, y, 135.0, 24.0), CAct::RestoreNoteInputs, "All instruments", selected.is_some());
}
