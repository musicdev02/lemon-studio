// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The project's forms (`crate::project_forms`), painted as dialogs in the message boxes' frame: Rename project (Save as
//! and New project: `views::save_form`).
// spec: ui/data-folder.md §6

use os_ui::{kit, Font, Rect};

use super::dialog::{button, field, frame, hit, panel, place, BTN_H, BTN_W};
use crate::app::{Action, State, Ui};
use crate::dialog::{DHit, Field, Modal};
use crate::project_forms::{ClipProperties, FHit, Form, Rename};

/// Paints form `f` of dialog `m`.
pub fn paint(ui: &mut Ui, s: &State, m: &Modal, f: &Form) {
    match f {
        Form::Rename(f) => rename(ui, s, m, f),
        Form::Clip(f) => clip(ui, s, m, f),
        Form::Save(f) => super::save_form::paint(ui, s, m, f),
        Form::Export(f) => super::export_form::paint(ui, s, m, f),
        Form::Midi(f) => super::midi_form::paint(ui, s, m, f),
        Form::LoopStarter(f) => loop_starter(ui, s, m, f),
        #[cfg(feature = "stock-soundfont")]
        Form::Capture(f) => capture(ui, s, m, f),
        #[cfg(feature = "stock-soundfont")]
        Form::SampleMap(draft) => sample_map(ui, s, m, draft),
        #[cfg(feature = "stock-soundfont")]
        Form::SampleMapLoading => sample_map_loading(ui, s, m),
        #[cfg(feature = "stock-soundfont")]
        Form::CaptureProgress { done, total } => capture_progress(ui, s, m, *done, *total),
    }
}

#[cfg(feature = "stock-soundfont")]
fn sample_map(ui: &mut Ui, s: &State, m: &Modal, draft: &crate::sample_map_ui::Draft) {
    use crate::sample_map_ui::{LABELS, ROWS, TITLE};
    let r = place(s, m, 480.0, 453.0);
    frame(ui, r, TITLE);
    let list = Rect::new(r.x + 12.0, r.y + 34.0, r.w - 24.0, 104.0);
    panel(ui, list);
    if draft.zones.is_empty() {
        label(ui, list.x + 10.0, list.y + 12.0, "Drop local samples here or choose Add audio", true);
    }
    for (i, zone) in draft.zones.iter().enumerate().skip(draft.visible()).take(ROWS) {
        let row = Rect::new(list.x + 2.0, list.y + 2.0 + (i - draft.visible()) as f32 * 20.0, list.w - 4.0, 20.0);
        let hovered = hit(ui, row, DHit::Form(FHit::Tile(i as u8)), "Edit the sample's zone");
        if i == draft.selected || hovered {
            ui.c.fill_rect(row, ui.t.button_hi);
        }
        let name = if zone.cycle_group != 0 { format!("{} · cycle {}", zone.label(), zone.cycle_group) } else { zone.label() };
        ui.c.push_clip(Rect::new(row.x + 6.0, row.y, row.w - 104.0, row.h));
        label(ui, row.x + 6.0, row.y + 2.0, &name, true);
        ui.c.pop_clip();
        label(ui, row.right() - 90.0, row.y + 2.0, &format!("Zone {} of {}", i + 1, draft.zones.len()), true);
    }
    let y = list.bottom() + 7.0;
    for (i, (text, h, enabled)) in [
        ("Add audio…", FHit::Folder, true),
        ("Remove", FHit::Check(0), !draft.zones.is_empty()),
        (if draft.preparing_preview || draft.auditioning.is_some() { "Stop" } else { "Preview" }, FHit::Auto, !draft.zones.is_empty()),
        ("Previous zone", FHit::Tile(draft.selected.saturating_sub(1) as u8), draft.selected > 0),
        ("Next zone", FHit::Tile(draft.selected.saturating_add(1) as u8), draft.selected + 1 < draft.zones.len()),
    ].into_iter().enumerate() {
        let rect = Rect::new(list.x + 90.0 * i as f32, y, 86.0, BTN_H);
        let action = Action::Dlg(DHit::Form(h));
        let down = enabled && ui.down(rect, &action);
        let hovered = enabled && ui.hit(rect, action, text);
        button(ui, rect, text, false, hovered, down, false);
        if !enabled { ui.veil(rect, ui.t.sunken); }
    }
    for (i, caption) in LABELS.into_iter().enumerate() {
        let x = list.x + (i % 2) as f32 * 224.0;
        let y = y + 32.0 + (i / 2) as f32 * 25.0;
        label(ui, x, y + 3.0, caption, !draft.zones.is_empty());
        let rect = Rect::new(x + 130.0, y, 77.0, 21.0);
        if draft.zones.is_empty() {
            field_off(ui, rect, "");
        } else {
            let hint = match i {
                10 => "SoundFont initial attenuation, 0–1440 centibels. Higher values lower the level.",
                11 => "Stereo pan from −100 (left) to 100 (right)",
                12 => "Fine tuning in cents from −99 to 99",
                _ => caption,
            };
            field(ui, rect, &draft.fields[i], draft.focus == Some(i), DHit::Form(FHit::Field(i as u8)), hint);
        }
    }
    for (i, (text, enabled)) in [
        ("Move earlier", draft.selected > 0),
        ("Move later", draft.selected + 1 < draft.zones.len()),
    ].into_iter().enumerate() {
        let rect = Rect::new(list.x + 96.0 * i as f32, r.y + 364.0, 90.0, BTN_H);
        let action = Action::Dlg(DHit::Form(FHit::Seg(0, i as u8)));
        let down = enabled && ui.down(rect, &action);
        let hovered = enabled && ui.hit(rect, action, text);
        button(ui, rect, text, false, hovered, down, false);
        if !enabled { ui.veil(rect, ui.t.sunken); }
    }
    label(ui, list.x + 192.0, r.y + 367.0, "Groups play in list order. 0 layers normally.", !draft.zones.is_empty());
    if let Some(status) = draft.preparing_preview.then_some("Preparing preview…").or(draft.status.as_deref()) {
        ui.c.push_clip(Rect::new(list.x, r.y + 393.0, list.w, 22.0));
        label(ui, list.x, r.y + 395.0, status, true);
        ui.c.pop_clip();
    }
    buttons(ui, r, "Choose file…", "Choose a destination for the mapped SoundFont");
}

#[cfg(feature = "stock-soundfont")]
fn sample_map_loading(ui: &mut Ui, s: &State, m: &Modal) {
    let r = place(s, m, 344.0, 111.0);
    frame(ui, r, crate::sample_map_ui::LOAD_TITLE);
    label(ui, r.x + 16.0, r.y + 39.0, "Reading sample zones…", true);
    let cancel = Rect::new(r.right() - BTN_W - 12.0, r.bottom() - BTN_H - 12.0, BTN_W, BTN_H);
    let action = Action::Dlg(DHit::Cancel);
    let down = ui.down(cancel, &action);
    let hovered = ui.hit(cancel, action, "Cancel opening the bank (Esc)");
    button(ui, cancel, "Cancel", false, hovered, down, false);
}

/// A label at (x, y).
pub(super) fn label(ui: &mut Ui, x: f32, y: f32, text: &str, enabled: bool) {
    let t = ui.t;
    ui.c.text(Font::new(13), x, y, if enabled { t.text } else { t.text_faint }, text);
}

/// A check at left edge `x`, centred on `cy`: a small box, ticked when `on`, and its label; greyed when not `enabled`.
pub(super) fn check(ui: &mut Ui, x: f32, cy: f32, text: &str, on: bool, enabled: bool, h: FHit, hint: &'static str) {
    let t = ui.t;
    let f = Font::new(13);
    let w = 20.0 + ui.c.text_width(f, text);
    let hov = enabled && hit(ui, Rect::new(x, cy - 10.0, w, 20.0), DHit::Form(h), hint);
    let b = Rect::new(x, (cy - 6.5).round(), 13.0, 13.0);
    ui.c.fill_rrect(b, 2.0, t.s(0x141516));
    ui.c.stroke_rrect(b, 2.0, 1.0, if hov { t.glyph_dim } else { t.text_dim });
    if on {
        kit::tick(ui.c, b, if enabled { t.glyph } else { t.text_faint });
    }
    let lh = ui.c.line_height(f);
    ui.c.text(f, x + 20.0, (cy - lh / 2.0).round(), if !enabled { t.text_faint } else if hov { t.glyph } else { t.text }, text);
}

/// A text field that cannot be typed in now: its text, greyed.
fn field_off(ui: &mut Ui, r: Rect, text: &str) {
    let mut fl = Field::default();
    fl.set(text);
    field(ui, r, &fl, false, DHit::Body, "");
    let bg = ui.t.s(0x282c2d);
    ui.veil(r, bg);
}

/// The bottom right buttons: the main one (`main`), then Cancel.
fn buttons(ui: &mut Ui, r: Rect, main: &str, main_hint: &'static str) {
    let f = Font::new(13);
    let mw = (ui.c.text_width(f, main) + 28.0).max(BTN_W).round();
    let cw = (ui.c.text_width(f, "Cancel") + 28.0).max(BTN_W).round();
    let by = r.bottom() - 12.0 - BTN_H;
    let b = Rect::new(r.right() - 12.0 - cw - 6.0 - mw, by, mw, BTN_H);
    let act = Action::Dlg(DHit::Form(FHit::Main));
    let down = ui.down(b, &act);
    let hov = ui.hit(b, act, main_hint);
    button(ui, b, main, true, hov, down, false);
    let c = Rect::new(b.right() + 6.0, by, cw, BTN_H);
    let act = Action::Dlg(DHit::Cancel);
    let down = ui.down(c, &act);
    let hov = ui.hit(c, act, "Cancel (Esc)");
    button(ui, c, "Cancel", false, hov, down, false);
}

/// Rename project, FL's 469 x 246 (spec: ui/data-folder.md §6).
fn rename(ui: &mut Ui, s: &State, m: &Modal, f: &Rename) {
    let r = place(s, m, 469.0, 246.0);
    frame(ui, r, Rename::TITLE);
    panel(ui, Rect::new(r.x + 5.0, r.y + 28.0, r.w - 10.0, r.h - 28.0 - 55.0));
    let (x, w) = (r.x + 16.0, r.w - 32.0);
    label(ui, x, r.y + 38.0, Rename::FIELDS[0], true);
    field(ui, Rect::new(x, r.y + 56.0, w, 24.0), &f.name, f.focus == 0, DHit::Form(FHit::Field(0)), "The project's new name");
    check(ui, x, r.y + 100.0, Rename::CHECKS[0], f.rename_folder, true, FHit::Check(0), "Rename the data folder too");
    let fr = Rect::new(x + 20.0, r.y + 114.0, w - 20.0, 24.0);
    if f.folder_editable() {
        field(ui, fr, &f.folder, f.focus == 1, DHit::Form(FHit::Field(1)), "The data folder's new name");
    } else {
        field_off(ui, fr, if f.rename_folder { f.folder_name() } else { &f.folder.text });
    }
    check(ui, x + 20.0, r.y + 152.0, Rename::CHECKS[1], f.use_name, f.rename_folder, FHit::Check(1), "Name the data folder as the project");
    buttons(ui, r, Rename::MAIN, "Rename the project (Enter)");
}

fn clip(ui: &mut Ui, s: &State, m: &Modal, f: &ClipProperties) {
    let r = place(s, m, 332.0, 166.0);
    frame(ui, r, ClipProperties::TITLE);
    panel(ui, Rect::new(r.x + 5.0, r.y + 29.0, r.w - 10.0, 94.0));
    for (i, (name, hint)) in [
        ("Pitch (cents)", "Shift pitch in cents (100 cents per semitone)"),
        ("Pan (%)", "Negative pans left, positive pans right"),
    ].into_iter().enumerate() {
        let y = r.y + 39.0 + i as f32 * 26.0;
        label(ui, r.x + 16.0, y + 3.0, name, true);
        field(ui, Rect::new(r.x + 119.0, y, r.w - 135.0, 22.0), &f.fields[i], i == f.focus, DHit::Form(FHit::Field(i as u8)), hint);
    }
    check(ui, r.x + 16.0, r.y + 105.0, "Reverse", f.reversed, true, FHit::Check(0), "Play this clip backward");
    buttons(ui, r, "Apply", "Apply clip properties (Enter)");
}

#[cfg(feature = "stock-soundfont")]
fn capture(ui: &mut Ui, s: &State, m: &Modal, f: &crate::instrument_capture_ui::Form) {
    use crate::instrument_capture_ui::{FIELDS, TITLE};
    let r = place(s, m, 370.0, 231.0);
    frame(ui, r, TITLE);
    panel(ui, Rect::new(r.x + 5.0, r.y + 29.0, r.w - 10.0, 155.0));
    label(ui, r.x + 16.0, r.y + 39.0, "Stereo capture before the mixer", true);
    for (i, name) in FIELDS.into_iter().enumerate() {
        let x = r.x + 16.0 + (i % 2) as f32 * 176.0;
        let y = r.y + 64.0 + (i / 2) as f32 * 27.0;
        label(ui, x, y + 3.0, name, true);
        field(ui, Rect::new(x + 110.0, y, 49.0, 22.0), &f.fields[i], i == f.focus, DHit::Form(FHit::Field(i as u8)), name);
    }
    buttons(ui, r, "Choose file…", "Choose the SoundFont destination (Enter)");
}

#[cfg(feature = "stock-soundfont")]
fn capture_progress(ui: &mut Ui, s: &State, m: &Modal, done: usize, total: usize) {
    let r = place(s, m, 344.0, 143.0);
    frame(ui, r, crate::instrument_capture_ui::TITLE);
    let bar = Rect::new(r.x + 16.0, r.y + 62.0, r.w - 32.0, 10.0);
    let status = if done == total { "Preparing SoundFont…".into() } else { format!("Processed {done} of {total} samples") };
    label(ui, bar.x, r.y + 39.0, &status, true);
    ui.c.fill_rrect(bar, 3.0, ui.t.sunken);
    if done > 0 {
        let width = bar.w * done.min(total) as f32 / total.max(1) as f32;
        ui.c.fill_rrect(Rect::new(bar.x, bar.y, width, bar.h), 3.0, ui.t.button_hi);
    }
    let cancel = Rect::new(r.right() - BTN_W - 12.0, r.bottom() - BTN_H - 12.0, BTN_W, BTN_H);
    let act = Action::Dlg(DHit::Cancel);
    let down = ui.down(cancel, &act);
    let over = ui.hit(cancel, act, "Cancel instrument creation (Esc)");
    button(ui, cancel, "Cancel", false, over, down, false);
}

fn loop_starter(ui: &mut Ui, s: &State, m: &Modal, draft: &crate::loop_starter_ui::Draft) {
    let r = place(s, m, 488.0, 456.0);
    frame(ui, r, crate::loop_starter_ui::TITLE);
    let list = Rect::new(r.x + 12.0, r.y + 34.0, r.w - 24.0, 160.0);
    panel(ui, list);
    if draft.sources.is_empty() {
        label(ui, list.x + 10.0, list.cy() - 8.0, "Drop local audio files here or choose Add audio", true);
    }
    for (i, source) in draft.sources.iter().enumerate() {
        let row = Rect::new(list.x + 1.0, list.y + i as f32 * 20.0, list.w - 2.0, 20.0);
        let selected = draft.selected == Some(i);
        let over = hit(ui, row, DHit::Form(FHit::Tile(i as u8)), "Select this sound");
        if selected || over {
            ui.c.fill_rect(row, if selected { ui.t.button_hi } else { ui.t.button });
        }
        let name = Rect::new(row.x + 8.0, row.y, row.w - 166.0, row.h);
        ui.c.push_clip(name);
        let shown = if draft.locked.contains(source.path()) { format!("{} · Locked", source.name) } else { source.name.clone() };
        label(ui, name.x, row.y + 3.0, &shown, true);
        ui.c.pop_clip();
        let mut detail = if source.one_shot { "One-shot".into() }
            else { source.quarters.map_or_else(|| "Uses length below".into(), |v| format!("{v} quarter notes")) };
        if let Some(root) = source.root.filter(|_| !source.one_shot) {
            detail.push_str(" · ");
            detail.push_str(os_model::NOTE_NAMES[usize::from(root)]);
        }
        label(ui, row.right() - 153.0, row.y + 3.0, &detail, true);
    }
    let y = list.bottom() + 7.0;
    for (x, text, action, enabled) in [
        (list.x, "Add audio…", FHit::Folder, draft.sources.len() < os_session::loop_starter::MAX_LOOPS),
        (list.x + 100.0, "Remove", FHit::Check(0), draft.selected.is_some()),
        (list.right() - 192.0, "Audition", FHit::Check(1), draft.selected.is_some()),
        (list.right() - 92.0, "Stop", FHit::Check(2), draft.auditioning),
    ] {
        let b = Rect::new(x, y, 92.0, BTN_H);
        let act = Action::Dlg(DHit::Form(action));
        let down = enabled && ui.down(b, &act);
        let over = enabled && ui.hit(b, act, text);
        button(ui, b, text, false, over, down, false);
        if !enabled {
            ui.veil(b, ui.t.sunken);
        }
    }
    let y = y + 32.0;
    let selected = draft.selected.and_then(|index| draft.sources.get(index));
    let selected_locked = selected.is_some_and(|source| draft.locked.contains(source.path()));
    for (i, (text, field, enabled)) in [
        (if selected_locked { "Unlock selected" } else { "Lock selected" }, 5, selected.is_some()),
        ("Shuffle selected", 7, selected.is_some() && !selected_locked),
        ("Shuffle unlocked", 6, draft.sources.iter().any(|source| !draft.locked.contains(source.path()))),
    ].into_iter().enumerate() {
        let b = Rect::new(list.x + i as f32 * 151.0, y, 145.0, BTN_H);
        let act = Action::Dlg(DHit::Form(FHit::Check(field)));
        let down = enabled && ui.down(b, &act);
        let over = enabled && ui.hit(b, act, text);
        button(ui, b, text, false, over, down, false);
        if !enabled {
            ui.veil(b, ui.t.sunken);
        }
    }
    let y = y + 30.0;
    label(ui, list.x, y + 4.0, "Quarter notes for untagged loops", true);
    field(ui, Rect::new(list.x + 211.0, y, 65.0, 22.0), &draft.fallback, draft.focus, DHit::Form(FHit::Field(0)), "Set the length of files without tempo metadata");
    let role = Rect::new(list.right() - 145.0, y, 145.0, BTN_H);
    let act = Action::Dlg(DHit::Form(FHit::Check(8)));
    let down = selected.is_some() && ui.down(role, &act);
    let over = selected.is_some() && ui.hit(role, act, "One-shots go into an editable step pattern");
    let name = if selected.is_some_and(|source| source.one_shot) { "Use as loop" } else { "Use as one-shot" };
    button(ui, role, name, false, over, down, false);
    if selected.is_none() {
        ui.veil(role, ui.t.sunken);
    }
    let y = y + 28.0;
    let layout_labels = ["Separate tracks", "Group tracks", "Group with pattern"];
    for (i, layout) in os_session::loop_starter::Layout::ALL.into_iter().enumerate() {
        let b = Rect::new(list.x + i as f32 * 151.0, y, 145.0, BTN_H);
        let act = Action::Dlg(DHit::Form(FHit::Seg(0, i as u8)));
        let down = ui.down(b, &act);
        let over = ui.hit(b, act, layout.label());
        button(ui, b, layout_labels[i], draft.layout == layout, over, down, false);
    }
    let y = y + 30.0;
    let have_tempo = draft.selected_tempo(&s.session.project).is_some();
    for (x, text, field, enabled) in [
        (list.x, "Tempo from selection", 3, have_tempo),
        (list.x + 158.0, "Keep project tempo", 4, draft.tempo.is_some()),
    ] {
        let b = Rect::new(x, y, 146.0, BTN_H);
        let act = Action::Dlg(DHit::Form(FHit::Check(field)));
        let down = enabled && ui.down(b, &act);
        let over = enabled && ui.hit(b, act, text);
        button(ui, b, text, false, over, down, false);
        if !enabled {
            ui.veil(b, ui.t.sunken);
        }
    }
    label(ui, list.x + 316.0, y + 4.0, &format!("{:.3} BPM", draft.tempo.unwrap_or_else(|| s.tempo())), true);
    let y = y + 28.0;
    label(ui, list.x, y, "Transpose tagged root notes", true);
    let y = y + 17.0;
    for (i, name) in std::iter::once("Original").chain(os_model::NOTE_NAMES).enumerate() {
        let (x, width) = if i == 0 { (list.x, 63.0) } else { (list.x + 67.0 + 33.0 * (i - 1) as f32, 31.0) };
        let b = Rect::new(x, y, width, BTN_H);
        let act = Action::Dlg(DHit::Form(FHit::Seg(1, i as u8)));
        let down = ui.down(b, &act);
        let over = ui.hit(b, act, "Transpose each tagged loop to this root without changing its length");
        button(ui, b, name, draft.target_root == (i as u8).checked_sub(1), over, down, false);
    }
    if let Some(status) = draft.status.as_deref() {
        ui.c.push_clip(Rect::new(list.x, y + 30.0, 214.0, 28.0));
        label(ui, list.x, y + 33.0, status, true);
        ui.c.pop_clip();
    }
    buttons(ui, r, "Send to Arranger", "Place the draft in this arrangement (Enter)");
}
