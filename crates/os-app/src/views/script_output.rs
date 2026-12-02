// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_ui::{Font, Rect};

use crate::app::{Action, Scroll, State, Ui, Win};

const TITLE: f32 = 30.0;
pub(crate) const ROW: f32 = 18.0;

pub fn rect(s: &State) -> Rect {
    let (x, y) = s.script_output.pos;
    let work = s.work_rect();
    Rect::new(x, y, work.w.clamp(360.0, 680.0), work.h.clamp(180.0, 360.0))
}

pub fn bounds(s: &State) -> Rect {
    rect(s).outset(2.0)
}

pub fn rows(s: &State) -> usize {
    ((rect(s).h - TITLE - 20.0) / ROW) as usize
}

pub fn paint(ui: &mut Ui, s: &State) {
    let win = rect(s);
    let t = ui.t;
    ui.c.fill_rrect(win, 5.0, t.s(0x282d30));
    ui.c.stroke_rrect(win, 5.0, 1.0, t.s(0x151719));
    let title = Rect::new(win.x + 6.0, win.y + 2.0, win.w - 232.0, TITLE - 4.0);
    ui.hit(title, Action::WinDrag(Win::ScriptOutput), "Drag to move");
    ui.c.text_clip(Font::new(17), title.x + 4.0, title.y + 3.0, title.w - 8.0, t.text, "Script output");
    let close = Rect::new(win.right() - 27.0, win.y + 6.0, 18.0, 18.0);
    super::close_button(ui, close.outset(2.0), close, Action::CloseWin(Win::ScriptOutput), "Close");
    for (offset, label, action) in [
        (200.0, "Save…", Action::ScriptOutputSave),
        (144.0, "Latest", Action::ScriptOutputLatest),
        (88.0, "Clear", Action::ScriptOutputClear),
    ] {
        let button = Rect::new(win.right() - offset, win.y + 5.0, 52.0, 21.0);
        let enabled = !s.script_output.is_empty();
        let hovered = enabled && ui.hit(button, action, label);
        ui.c.fill_rrect(button, 4.0, if hovered { t.button_hi } else { t.button });
        ui.c.text_center(Font::new(13), button, if enabled { t.text } else { t.text_dim }, label);
    }
    let frame = Rect::new(win.x + 8.0, win.y + TITLE + 2.0, win.w - 16.0, win.h - TITLE - 10.0);
    ui.hit(frame, Action::ScriptOutputText, "Scroll through script output");
    ui.c.fill_rrect(frame, 4.0, t.s(0x1b2022));
    ui.c.push_clip(frame);
    if s.script_output.is_empty() {
        ui.c.text_clip(Font::new(13), frame.x + 8.0, frame.y + 7.0, frame.w - 16.0, t.text_dim, "No script output");
    }
    let visible = rows(s);
    let scrollbar = s.script_output.line_count() > visible;
    let text_width = frame.w - if scrollbar { 28.0 } else { 16.0 };
    for (row, line) in s.script_output.page(visible).enumerate() {
        let y = frame.y + 6.0 + row as f32 * ROW;
        ui.c.text_clip(Font::new(13), frame.x + 8.0, y, text_width, t.text, line);
    }
    ui.c.pop_clip();
    if scrollbar {
        let track = Rect::new(frame.right() - 12.0, frame.y + 4.0, 10.0, frame.h - 8.0);
        super::scrollbar(ui, track, true, s.script_output.top(visible) as f32 * ROW,
            visible as f32 * ROW, s.script_output.line_count() as f32 * ROW, Scroll::ScriptLog);
    }
}
