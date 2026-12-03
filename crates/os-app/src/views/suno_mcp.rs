// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_ui::{Font, Rect, kit};

use crate::app::{Action, State, Ui, Win};
use crate::suno_mcp::{Act, Field, TOOLS_PER_PAGE};

pub fn rect(s: &State) -> Rect {
    let (x, y) = s.suno.pos;
    let mut work = s.work_rect();
    if work.w < 340.0 {
        work.w += work.x;
        work.x = 0.0;
    }
    crate::win_clamp::inside(Rect::new(x, y, 660.0, 488.0), work, (work.w.min(340.0), 488.0))
}

pub fn bounds(s: &State) -> Rect {
    rect(s).outset(2.0)
}

pub(crate) fn field_rect(s: &State, field: Field) -> Rect {
    let win = rect(s);
    let y = match field {
        Field::Url => 41.0,
        Field::Prompt => 282.0,
        Field::Arguments => 310.0,
    };
    Rect::new(win.x + 107.0, win.y + y, win.w - 124.0, 21.0)
}

fn button(ui: &mut Ui, r: Rect, label: &str, action: Act, enabled: bool) {
    let t = ui.t;
    let hovered = enabled && ui.hit(r, Action::Suno(action), label.to_owned());
    ui.c.fill_rrect(r, 4.0, if hovered { t.button_hi } else { t.button });
    ui.c.text_center(Font::new(13), r, if enabled { t.text } else { t.text_dim }, label);
}

fn text(ui: &mut Ui, x: f32, y: f32, width: f32, value: &str, dim: bool) {
    let t = ui.t;
    ui.c.text_clip(Font::new(13), x, y, width, if dim { t.text_dim } else { t.text }, value);
}

pub fn paint(ui: &mut Ui, s: &State) {
    let win = rect(s);
    let p = &s.suno;
    let t = ui.t;
    ui.c.fill_rrect(win, 6.0, t.s(0x272d30));
    ui.c.stroke_rrect(win, 6.0, 1.0, t.s(0x151719));
    ui.hit(Rect::new(win.x + 4.0, win.y + 2.0, win.w - 38.0, 31.0), Action::WinDrag(Win::Suno), "Drag to move");
    ui.c.text_clip(Font::new(17), win.x + 15.0, win.y + 8.0, win.w - 60.0, t.text, "Suno MCP");
    let close = Rect::new(win.right() - 33.0, win.y + 4.0, 27.0, 25.0);
    let hovered = super::close_button(ui, close, close, Action::CloseWin(Win::Suno), "Close Suno MCP");
    kit::cross(ui.c, close.inset(3.0), if hovered { t.text } else { t.glyph });
    let left = win.x + 14.0;
    let right = win.right() - 14.0;
    let usable = right - left;
    let active = p.connected && !p.busy;
    let url_hint = p.url().split_once('?').map_or_else(|| p.url().to_owned(), |(start, _)| format!("{start}?…"));
    for (field, label, value, enabled) in [
        (Field::Url, "Server URL", url_hint, !p.connected && !p.busy),
        (Field::Prompt, "Prompt", p.prompt(), active && p.prompt_field().is_some()),
        (Field::Arguments, "Arguments", p.arguments.clone(), active && p.selected.is_some()),
    ] {
        let r = field_rect(s, field);
        let hovered = enabled && ui.hit(r, Action::Suno(Act::Edit(field)), label);
        ui.c.fill_rrect(r, 3.0, if hovered { t.button_hi } else { t.s(0x1b2022) });
        text(ui, left, r.y + 3.0, 89.0, label, !enabled);
        let placeholder = match field {
            Field::Url => "https://…/mcp",
            Field::Prompt => "Enter a generation prompt",
            _ => "",
        };
        text(
            ui,
            r.x + 5.0,
            r.y + 3.0,
            r.w - 10.0,
            if value.is_empty() { placeholder } else { &value },
            !enabled || value.is_empty(),
        );
    }
    if p.can_copy_sign_in_link() {
        button(ui, Rect::new(left, win.y + 68.0, 126.0, 23.0), "Copy sign-in link", Act::CopySignInLink, true);
    }
    if p.connected || p.busy {
        button(ui, Rect::new(left, win.y + 98.0, 93.0, 23.0), "Disconnect", Act::Disconnect, true);
    } else if p.needs_sign_in() {
        button(ui, Rect::new(left, win.y + 98.0, 93.0, 23.0), "Sign in", Act::SignIn, true);
    } else {
        button(ui, Rect::new(left, win.y + 98.0, 93.0, 23.0), "Connect", Act::Connect, !p.url().is_empty());
    }
    text(ui, left + 104.0, win.y + 101.0, usable - 108.0, &p.status, false);
    let tools = Rect::new(left, win.y + 130.0, usable, 136.0);
    ui.c.fill_rrect(tools, 4.0, t.s(0x1b2022));
    text(ui, left + 8.0, tools.y + 5.0, usable - 100.0, "Tools", false);
    button(ui, Rect::new(right - 54.0, tools.y + 3.0, 22.0, 18.0), "‹", Act::ToolsPage(-1), active && p.page > 0);
    button(
        ui,
        Rect::new(right - 27.0, tools.y + 3.0, 22.0, 18.0),
        "›",
        Act::ToolsPage(1),
        active && (p.page + 1) * TOOLS_PER_PAGE < p.tools.len(),
    );
    let offset = p.page * TOOLS_PER_PAGE;
    for (i, tool) in p.tools.iter().enumerate().skip(offset).take(TOOLS_PER_PAGE) {
        let row = Rect::new(left + 4.0, tools.y + 24.0 + (i - offset) as f32 * 21.0, usable - 8.0, 20.0);
        let description = tool.description.as_deref().unwrap_or(&tool.name);
        let hovered =
            active && ui.hit(row, Action::Suno(Act::Tool(i)), description.chars().take(180).collect::<String>());
        if hovered || p.selected == Some(i) {
            ui.c.fill_rrect(row, 3.0, if hovered { t.button_hi } else { t.button });
        }
        text(ui, row.x + 6.0, row.y + 2.0, row.w - 12.0, tool.title.as_deref().unwrap_or(&tool.name), false);
    }
    let call_y = win.y + 342.0;
    let review = p.export_id();
    let response_x = if review.is_some() {
        button(ui, Rect::new(left, call_y, 124.0, 23.0), "Confirm export", Act::ConfirmExport, active);
        button(ui, Rect::new(left + 131.0, call_y, 62.0, 23.0), "Cancel", Act::CancelExport, active);
        left + 201.0
    } else {
        button(ui, Rect::new(left, call_y, 116.0, 23.0), p.call_label(), Act::Call, active && p.selected.is_some());
        left + 123.0
    };
    button(
        ui,
        Rect::new(response_x, call_y, 102.0, 23.0),
        "View response",
        Act::ShowResult,
        p.result.as_ref().is_some_and(|response| !response.text.is_empty()),
    );
    let mut media_y = win.y + 375.0;
    if let Some(id) = review {
        text(ui, left, media_y, usable, &format!("Export clip {id}"), false);
        text(ui, left, media_y + 21.0, usable, "The provider may charge a download credit.", false);
        media_y += 48.0;
    } else if let Some(clip) = p.clips.get(p.selected_clip) {
        let title = clip.title.as_deref().unwrap_or(&clip.id);
        let caption = match &clip.status {
            Some(status) => format!("Clip {} of {}  ·  {title}  ·  {status}", p.selected_clip + 1, p.clips.len()),
            None => format!("Clip {} of {}  ·  {title}", p.selected_clip + 1, p.clips.len()),
        };
        text(ui, left, media_y, usable - 54.0, &caption, false);
        button(ui, Rect::new(right - 50.0, media_y - 2.0, 22.0, 20.0), "‹", Act::Clip(-1), active && p.selected_clip > 0);
        button(
            ui,
            Rect::new(right - 23.0, media_y - 2.0, 22.0, 20.0),
            "›",
            Act::Clip(1),
            active && p.selected_clip + 1 < p.clips.len(),
        );
        media_y += 25.0;
    }
    if let Some(result) = &p.result {
        if let Some(audio) = result.audio.get(p.selected_audio) {
            let y = media_y;
            text(
                ui,
                left,
                y,
                usable - 54.0,
                &format!("{} of {}  ·  {}", p.selected_audio + 1, result.audio.len(), audio.title),
                false,
            );
            button(ui, Rect::new(right - 50.0, y - 2.0, 22.0, 20.0), "‹", Act::Audio(-1), p.selected_audio > 0);
            button(
                ui,
                Rect::new(right - 23.0, y - 2.0, 22.0, 20.0),
                "›",
                Act::Audio(1),
                p.selected_audio + 1 < result.audio.len(),
            );
            let y = y + 25.0;
            if p.downloaded.get(p.selected_audio).is_some_and(Option::is_some) {
                button(ui, Rect::new(left, y, 74.0, 23.0), "Preview", Act::Preview, true);
                button(ui, Rect::new(left + 81.0, y, 48.0, 23.0), "Stop", Act::StopPreview, true);
                button(ui, Rect::new(left + 136.0, y, 121.0, 23.0), "Add at playhead", Act::Insert, true);
            } else {
                button(ui, Rect::new(left, y, 106.0, 23.0), "Download audio", Act::Download, active && !result.error);
            }
        }
    }
}
