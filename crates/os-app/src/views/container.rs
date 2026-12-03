// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The container's window (Lemon Studio's design, the plain list window of the Patcher's slice 1): the effects (and
//! a channel's container's instruments) in order, each with its name (a click opens its window), its wet and dry knobs
//! and its menu button; Add effect (Add plugin on a channel) under them. A member's own colour and icon are drawn as a
//! slot's are: a bar at the row's left, the icon before the name.
// spec: plugins/patcher/README.md §4 slice 1, §4.3, §4.4

use os_ui::kit::lemon as lk;
use os_ui::{Font, Rect};

use super::{FrameInfo, Look};
use crate::app::{Action, State, Ui, Win};
use crate::container::{level_text, member_count, members, AudioEndpoint, CAct, Member, Panel};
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

/// The window's height for `n` members (an empty list keeps one row for "(empty)").
fn height(n: usize) -> f32 {
    TOP + ROW_H * n.max(1) as f32 + FOOT
}

pub fn rect(s: &State) -> Rect {
    let (t, k) = s.container.at;
    let n = member_count(&s.session, t, k).unwrap_or(0);
    if s.container.panel == Panel::Macros {
        let count = crate::container::macros(&s.session, t, k).len();
        return Rect::new(s.container.pos.0, s.container.pos.1, ROUTING_W, TOP + ROW_H * count.div_ceil(2).max(1) as f32 + FOOT);
    }
    if s.container.panel != Panel::Members {
        return Rect::new(s.container.pos.0, s.container.pos.1, ROUTING_W, TOP + NODE_H * (n + 2) as f32 + FOOT);
    }
    Rect::new(s.container.pos.0, s.container.pos.1, W, height(n))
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
    let title_end = if s.container.panel == Panel::Members { macro_button.x } else { presets.x };
    ui.hit(Rect::new(x0 + 1.0, y0 + 1.0, title_end - x0 - 3.0, TITLE_H - 4.0), Action::WinDrag(Win::Container), "");
    let title_font = Font::new(17);
    let title_y = (y0 + TITLE_H / 2.0 - ui.c.line_height(title_font) / 2.0).round();
    ui.c.text_clip(title_font, x0 + 9.0, title_y, title_end - x0 - 14.0, t.text, &title);
    if s.container.panel == Panel::Members {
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
        // The name (the one typed for it, else its plugin's), after its colour and icon: a click opens the effect's
        // window; a member whose plugin was not found is greyed.
        let name = m.shown();
        let found = crate::container::member_key(&s.session, crate::container::place_key(track, slot), m.id).is_some();
        let name_r = Rect::new(row.x, row.y, row.w - WET_X - 18.0, row.h);
        let hint = if found { format!("Open {name}'s window (right-click: its menu)") } else { format!("{name} was not found (right-click: its menu)") };
        let hov = ui.hit(name_r, Action::Container(CAct::Open(i)), hint);
        let ink = if !found { t.text_faint } else if hov { t.tx(0xffffff) } else { t.text };
        // A coloured member: a 3 px bar of its colour at the row's left edge, as a coloured slot's.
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
        // The wet and dry knobs, at the levels the chain plays.
        for (cx, wet) in [(wx, true), (dx, false)] {
            let id = KnobId::Member(track, slot, m.id, wet);
            let v = s.knob(id);
            ui.hit(Rect::new(cx - 15.0, row.cy() - 15.0, 30.0, 30.0), Action::Knob(id), level_text(name, wet, v));
            super::knob(ui, cx, row.cy(), 11.0, s.knob_at(id, cx, row.cy(), 13.0), false, t.text, t.text_dim);
        }
        // Its menu: Open editor, the levels' parameter menus, Move up, Move down, Remove.
        let b = Rect::new(mx - 12.0, row.cy() - 11.0, 24.0, 22.0);
        let hov = ui.hit(b, Action::Container(CAct::Menu(i)), "Menu: open, levels, move, remove");
        super::button_face(ui, b, if hov { Look::Hover } else { Look::Off });
        icons::draw(ui.c, Icon::ArrowRight, b.inset(5.0), if hov { t.tx(0xffffff) } else { t.glyph });
    }
    // Add effect: the effect list of an empty slot.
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
    routing_button(ui, audio, CAct::Panel(Panel::Audio), "Audio routing", true);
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
    routing_button(ui, Rect::new(win.right() - 112.0, y, 102.0, 24.0), CAct::AddMacro, "Add macro", controls.len() < crate::container::MACRO_COUNT);
}

fn auxiliary_port_button(row: Rect, output: bool) -> Rect {
    let x = if output { row.right() + 21.0 } else { row.x - 89.0 };
    Rect::new(x, row.y, 68.0, row.h)
}

fn routing(ui: &mut Ui, s: &State, win: Rect, list: &[Member]) {
    use AudioEndpoint::{Input, InputAux, Member as Port, MemberAux as Aux, Output, OutputAux};

    let (t, k) = s.container.at;
    let routes = crate::container_ui::shown_audio_routes(s, t, k, list);
    let nodes: Vec<_> = [(Input, "Input")].into_iter()
        .chain(list.iter().map(|member| (Port(member.id), member.shown())))
        .chain([(Output, "Output")])
        .enumerate()
        .map(|(i, (endpoint, name))| {
            (endpoint, name, Rect::new(win.x + 132.0, win.y + TOP + i as f32 * NODE_H, win.w - 264.0, NODE_H - 6.0))
        })
        .collect();

    let note = "Connect an output to an input. Right-click an input to edit cables.";
    ui.c.text_clip(Font::new(13), win.x + 9.0, win.y + TITLE_H, win.w - 18.0, ui.t.text_dim, note);
    let point = |endpoint: AudioEndpoint, output: bool| {
        let row = match endpoint {
            InputAux(_) => Input,
            OutputAux(_) => Output,
            _ => endpoint.member().map_or(endpoint, Port),
        };
        let rect = nodes.iter().find(|(id, _, _)| *id == row)?.2;
        let x = if matches!(endpoint, Aux(..) | InputAux(_) | OutputAux(_)) {
            let button = auxiliary_port_button(rect, output);
            if output { button.right() + 2.0 } else { button.x - 2.0 }
        } else if output { rect.right() + 10.0 } else { rect.x - 10.0 };
        Some((x, rect.cy()))
    };
    for (i, route) in routes.iter().enumerate() {
        let (Some(from), Some(to)) = (point(route.from, true), point(route.to, false)) else { continue };
        let lane = (i % 12) as f32 * 6.0;
        let (right, left) = (win.right() - 18.0 - lane, win.x + 18.0 + lane);
        let crossover = if from.1 < to.1 { to.1 - NODE_H / 2.0 } else { to.1 + NODE_H / 2.0 };
        let ink = ui.t.text_faint.mix(ui.t.accent, 0.15 + route.gain * 0.85);
        ui.c.polyline(&[from, (right, from.1), (right, crossover), (left, crossover), (left, to.1), to], 1.5, ink);
    }
    if let Some(source) = s.container.route_from
        && let Some(from) = point(source, true)
        && win.contains(ui.mouse.0, ui.mouse.1)
    {
        let to = ui.mouse;
        ui.c.polyline(&[from, (from.0 + 13.0, from.1), (to.0 - 10.0, to.1), to], 1.5, ui.t.accent);
    }
    for (endpoint, name, rect) in nodes {
        ui.c.fill_rrect(rect, 4.0, ui.t.button_hi);
        ui.c.text_clip(Font::new(15), rect.x + 7.0, rect.y + 2.0, rect.w - 14.0, ui.t.text, name);
        if endpoint != Input {
            let (x, y) = (rect.x - 10.0, rect.cy());
            let area = Rect::new(x - 8.0, y - 8.0, 16.0, 16.0);
            let hovered = ui.hit(area, Action::Container(CAct::AudioDestination(endpoint)), format!("Audio input: {name}"));
            ui.c.fill_circle(x, y, 4.0, if hovered { ui.t.text } else { ui.t.text_dim });
        }
        if endpoint != Output {
            let (x, y) = (rect.right() + 10.0, rect.cy());
            let area = Rect::new(x - 8.0, y - 8.0, 16.0, 16.0);
            let hovered = ui.hit(area, Action::Container(CAct::AudioSource(endpoint)), format!("Audio output: {name}"));
            let selected = s.container.route_from == Some(endpoint);
            ui.c.fill_circle(x, y, 4.0, if hovered || selected { ui.t.accent } else { ui.t.text_dim });
        }
        if endpoint == Input && k != crate::container::CHANNEL {
            routing_button(ui, auxiliary_port_button(rect, true), CAct::ContainerAudioInputs, "Aux in", true);
        }
        if endpoint == Output {
            routing_button(ui, auxiliary_port_button(rect, false), CAct::ContainerAudioOutputs, "Aux out", true);
        }
        if let Port(id) = endpoint {
            for output in [false, true] {
                let advertised = crate::container::auxiliary_audio_ports(&s.session, t, k, id, output).iter().any(Option::is_some);
                let connected = routes.iter().any(|route|
                    matches!(if output { route.from } else { route.to }, Aux(owner, _) if owner == id)
                );
                if advertised || connected {
                    routing_button(ui, auxiliary_port_button(rect, output), CAct::AuxiliaryAudioPorts(id, output),
                        if output { "Aux out" } else { "Aux in" }, true);
                }
            }
        }
    }
    let y = win.bottom() - 30.0;
    routing_button(ui, Rect::new(win.x + 10.0, y, 90.0, 24.0), CAct::Panel(Panel::Members), "Members", true);
    if k == crate::container::CHANNEL {
        let outputs = Rect::new(win.x + 108.0, y, 108.0, 24.0);
        routing_button(ui, outputs, CAct::ChannelOutputTracks, "Mixer outputs", true);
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
    routing_button(ui, Rect::new(win.right() - 145.0, y, 135.0, 24.0), CAct::RestoreNoteInputs, "All instruments", selected.is_some());
}
