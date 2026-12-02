// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_engine::effects::control_surface::{self, ControlKind};
use os_ui::kit::{self, inst};
use os_ui::{Font, Rect};

use crate::app::{Action, Scroll, State, Ui, Win};
use crate::control_surface_ui::{self, Act};
use crate::icons::{self, Icon};

pub const ROW_HEIGHT: f32 = 36.0;
const CHROME_HEIGHT: f32 = 75.0;
const MAX_VISIBLE: usize = 8;

pub fn size(count: usize, available: f32) -> (f32, f32) {
    let rows = (((available - CHROME_HEIGHT) / ROW_HEIGHT).floor().max(1.0) as usize).min(MAX_VISIBLE);
    (390.0, CHROME_HEIGHT + count.clamp(1, rows) as f32 * ROW_HEIGHT)
}

fn window(s: &State, count: usize) -> Rect {
    let (x, y) = s.control_surface.pos;
    let work = s.work_rect();
    let (w, h) = size(count, work.h);
    Rect::new(x.min((work.right() - w).max(work.x)), y.min((work.bottom() - h).max(work.y)), w, h)
}

pub fn rect(s: &State) -> Rect {
    let count = control_surface_ui::read(s, s.control_surface.owner).map_or(0, |surface| surface.controls().len());
    window(s, count)
}

pub fn bounds(s: &State) -> Rect {
    rect(s).outset(1.0)
}

fn viewport(window: Rect, count: usize) -> (Rect, f32) {
    let h = window.h - CHROME_HEIGHT;
    let max = (count as f32 * ROW_HEIGHT - h).max(0.0);
    let margin = if max > 0.0 { 26.0 } else { 16.0 };
    (Rect::new(window.x + 8.0, window.y + 35.0, window.w - margin, h), max)
}

fn row(view: Rect, scroll: f32, output: usize) -> Rect {
    Rect::new(view.x, view.y + output as f32 * ROW_HEIGHT - scroll, view.w, 34.0)
}

fn track(row: Rect) -> Rect {
    Rect::new(row.x + 131.0, row.cy() - 9.0, row.w - 218.0, 18.0)
}

pub fn slider(s: &State, output: usize) -> Rect {
    let count = control_surface_ui::read(s, s.control_surface.owner).map_or(0, |surface| surface.controls().len());
    let (view, max) = viewport(window(s, count), count);
    track(row(view, s.control_surface.scroll.min(max), output))
}

pub fn reveal(s: &State, count: usize, output: usize) -> f32 {
    let (view, max) = viewport(window(s, count), count);
    let y = output as f32 * ROW_HEIGHT;
    s.control_surface.scroll.clamp((y + ROW_HEIGHT - view.h).max(0.0), y).min(max)
}

pub fn paint(ui: &mut Ui, s: &State) {
    let win = rect(s);
    let t = ui.t;
    kit::lemon::outlined(ui.c, win, kit::lemon::r_panel(t), t.splitter_dark, t.window_title);
    ui.hit(win, Action::Swallow, "");
    ui.hit(Rect::new(win.x, win.y, win.w - 28.0, 30.0), Action::WinDrag(Win::ControlSurface), "Drag to move");
    ui.c.text(Font::new(17), win.x + 11.0, win.y + 5.0, t.text, control_surface::NAME);

    let close = Rect::new(win.right() - 21.0, win.y + 10.0, 10.0, 10.0);
    let active = super::close_button(ui, close.outset(4.0), close.outset(3.0), Action::CloseWin(Win::ControlSurface), "Close");
    icons::draw(ui.c, Icon::Close, close, if active { t.tx(0xffffff) } else { t.glyph });

    let owner = s.control_surface.owner;
    let Some(surface) = control_surface_ui::read(s, owner) else {
        ui.c.text(Font::new(14), win.x + 11.0, win.y + 46.0, t.text_dim, "Control Surface is no longer in this slot");
        return;
    };
    let label = Font::new(14);
    let y_of = |r: Rect, lh: f32| (r.cy() - lh / 2.0).round();
    let focus = control_surface_ui::focused_row(s, &surface);
    if surface.controls().is_empty() {
        ui.c.text(label, win.x + 15.0, win.y + 45.0, t.text_dim, "No controls");
    }
    let count = surface.controls().len();
    let (view, max) = viewport(win, count);
    let scroll = s.control_surface.scroll.min(max);
    ui.hit(view, Action::ControlSurface(Act::Rows), "");
    ui.c.push_clip(view);
    for (index, control) in surface.controls().iter().enumerate() {
        let row = row(view, scroll, index);
        if row.y >= view.bottom() || row.bottom() <= view.y {
            continue;
        }
        let track = track(row);
        let output = usize::from(control.id);
        let selected = focus == Some(index) && s.in_front(Win::ControlSurface);
        if selected {
            ui.c.stroke_rrect(row, 5.0, 1.0, t.glyph);
        }
        let y = y_of(row, ui.c.line_height(label));
        ui.c.text_clip(label, row.x + 7.0, y, 108.0, t.text, &control.name);
        let act = Action::ControlSurface(Act::Level(owner, output));
        let (hit, gesture) = match control.kind {
            ControlKind::Fader => (track.outset(6.0), "Drag to adjust"),
            ControlKind::Knob => (Rect::new(track.cx() - 18.0, track.cy() - 16.0, 36.0, 32.0), "Drag up or down to adjust"),
            ControlKind::Switch => (Rect::new(track.cx() - 22.0, track.cy() - 14.0, 44.0, 28.0), "Click to toggle"),
            ControlKind::Momentary => (Rect::new(track.cx() - 22.0, track.cy() - 14.0, 44.0, 28.0), "Hold for On"),
        };
        let hint = format!("{}. {gesture}. Right-click for control options.", control.name);
        let hover = ui.hit_in(view, hit, act.clone(), hint);
        let state = kit::State::new(hover, ui.down(hit, &act), false);
        let held = control.kind == ControlKind::Momentary && s.session.transport.surface_press().current() == Some((owner, control.id));
        let level = f32::from(control.level) / 10_000.0;
        match control.kind {
            ControlKind::Fader => {
                inst::hslider(ui.c, t, track.x - 6.0, track.right() + 6.0, track.cy(), level, state);
            }
            ControlKind::Knob => inst::dial(ui.c, t, track.cx(), track.cy(), 13.0, 2.0, level, false, t.glyph, state),
            ControlKind::Switch => kit::lemon::toggle(ui.c, track.cx(), track.cy(), control.level != 0, state),
            ControlKind::Momentary => {
                let button = Rect::new(track.cx() - 14.0, track.cy() - 9.0, 28.0, 18.0);
                kit::button(ui.c, t, button, kit::State::new(hover, held, held));
                kit::lemon::led(ui.c, t, button.cx(), button.cy(), 3.0, kit::State::new(hover, false, held));
            }
        }
        let value = Rect::new(track.right() + 15.0, row.y + 3.0, row.right() - track.right() - 20.0, row.h - 6.0);
        let menu = Action::ControlSurface(Act::Menu(owner, output));
        let hover = ui.hit_in(view, value, menu.clone(), "Value and layout options");
        let state = kit::State::new(hover, ui.down(value, &menu), false);
        kit::button(ui.c, t, value, state);
        let text = if held { "On".into() } else { control_surface_ui::level_text(control) };
        let x = value.cx() - ui.c.text_width(label, &text) / 2.0;
        ui.c.text(label, x.round(), y, t.text, &text);
    }
    ui.c.pop_clip();
    if max > 0.0 {
        let bar = Rect::new(view.right() + 2.0, view.y, 12.0, view.h);
        super::scrollbar(ui, bar, true, scroll, view.h, count as f32 * ROW_HEIGHT, Scroll::SurfaceRows);
    }
    let add = Rect::new(win.x + 14.0, win.bottom() - 34.0, 110.0, 24.0);
    let action = Action::ControlSurface(Act::Add(owner));
    let enabled = surface.can_insert();
    let hover = enabled && ui.hit(add, action.clone(), "Insert a new control after the selected one");
    let state = kit::State::new(hover, enabled && ui.down(add, &action), false);
    kit::button(ui.c, t, add, state);
    let ink = if enabled { t.text } else { t.text_faint };
    let y = y_of(add, ui.c.line_height(label));
    ui.c.text(label, add.x + 10.0, y, ink, "Add control");

    let presets = Rect::new(add.right() + 8.0, add.y, 88.0, add.h);
    let action = Action::ControlSurface(Act::Presets(owner));
    let hover = ui.hit(presets, action.clone(), "Open or save a Control Surface preset");
    let down = ui.down(presets, &action);
    kit::button(ui.c, t, presets, kit::State::new(hover, down, false));
    ui.c.text(label, presets.x + 10.0, y, t.text, "Presets");
}
