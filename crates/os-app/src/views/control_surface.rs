// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_engine::effects::control_surface;
use os_ui::kit::{self, inst};
use os_ui::{Font, Rect};

use crate::app::{Action, State, Ui, Win};
use crate::control_surface_ui::{self, Act};
use crate::icons::{self, Icon};

pub const SIZE: (f32, f32) = (390.0, 192.0);

pub fn rect(s: &State) -> Rect {
    let (x, y) = s.control_surface.pos;
    Rect::new(x, y, SIZE.0, SIZE.1)
}

pub fn bounds(s: &State) -> Rect {
    rect(s).outset(1.0)
}

fn row(window: Rect, output: usize) -> Rect {
    Rect::new(window.x + 8.0, window.y + 35.0 + output as f32 * 36.0, window.w - 16.0, 34.0)
}

pub fn slider(s: &State, output: usize) -> Rect {
    let row = row(rect(s), output);
    Rect::new(row.x + 131.0, row.cy() - 9.0, row.w - 218.0, 18.0)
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
    for (output, control) in surface.0.iter().enumerate() {
        let row = row(win, output);
        let track = slider(s, output);
        let selected = s.control_surface.focus == output && s.in_front(Win::ControlSurface);
        if selected {
            ui.c.stroke_rrect(row, 5.0, 1.0, t.glyph);
        }
        let y = y_of(row, ui.c.line_height(label));
        ui.c.text_clip(label, row.x + 7.0, y, 108.0, t.text, &control.name);
        let act = Action::ControlSurface(Act::Level(owner, output));
        let hint = format!("{}: drag to adjust. Right-click for Set value and Rename.", control.name);
        let hover = ui.hit(track.outset(6.0), act.clone(), hint);
        let state = kit::State::new(hover, ui.down(track.outset(6.0), &act), false);
        inst::hslider(ui.c, t, track.x - 6.0, track.right() + 6.0, track.cy(), f32::from(control.level) / 10_000.0, state);
        let value = Rect::new(track.right() + 15.0, row.y + 3.0, row.right() - track.right() - 20.0, row.h - 6.0);
        let menu = Action::ControlSurface(Act::Menu(owner, output));
        let hover = ui.hit(value, menu.clone(), "Set the exact value or rename this control");
        let state = kit::State::new(hover, ui.down(value, &menu), false);
        kit::button(ui.c, t, value, state);
        let text = format!("{:.2}%", f32::from(control.level) / 100.0);
        let x = value.cx() - ui.c.text_width(label, &text) / 2.0;
        ui.c.text(label, x.round(), y, t.text, &text);
    }
}
