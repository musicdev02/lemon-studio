// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_model::midi_out::{KNOBS_PER_PAGE, Knob, Message};

use crate::app::{App, State};
use crate::control::Command;
use crate::lemon_midi_out::{ControllerEdit, ControllerIn, ControllerKind, row_controller_pages};
use crate::playlist::{Cmd, EditTarget, Mark, PItem, Popup};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Number,
    Velocity,
    Channel,
    Minimum,
    Maximum,
    Position,
    Label,
    Name,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Page(u8),
    Knob(u8, Value),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    Page(u32, u8),
    Kind(u32, u8, ControllerKind),
    Edit(u32, ControllerEdit),
    Text(u32, Field),
}

const TYPES: [(ControllerKind, &str); 5] = [
    (ControllerKind::Cc, "Control change"),
    (ControllerKind::Rpn, "RPN"),
    (ControllerKind::Nrpn, "NRPN"),
    (ControllerKind::ChannelPressure, "Channel pressure"),
    (ControllerKind::Note, "Note"),
];

fn row(s: &State, owner: u32) -> Option<usize> {
    s.session.project.channels.iter().position(|channel| channel.id.0 == owner)
}

fn knob(s: &State, owner: u32, slot: u8) -> Option<ControllerIn> {
    row_controller_pages(&s.session.project, row(s, owner)?)?.knobs.get(&slot).map(ControllerIn::from)
}

fn apply(s: &mut State, owner: u32, edit: ControllerEdit) -> Result<(), String> {
    crate::control_ui::command(s, "Edit MIDI Out controller", None, vec![
        Command::EditMidiOutController { channel: owner, edit }
    ]).map(|_| ())
}

fn item(label: impl Into<std::borrow::Cow<'static, str>>, pick: Pick) -> PItem {
    PItem::new(label, Cmd::MidiController(pick))
}

fn popup(app: &mut App, items: Vec<PItem>) {
    let (x, y) = app.mouse;
    app.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
    app.invalidate();
}

impl App {
    pub(crate) fn show_midi_controllers(&mut self, row: usize) {
        crate::control_ui::settle_ids(&mut self.state);
        let p = &self.state.session.project;
        let Some(owner) = p.channels.get(row).filter(|c| crate::lemon_midi_out::is_midi_out(c)).map(|c| c.id.0) else { return };
        self.state.midi_controller_page = if self.state.midi_controller_page.is_some_and(|(id, _)| id == owner) {
            None
        } else {
            Some((owner, 0))
        };
        self.invalidate();
    }

    pub(crate) fn midi_controller_page_menu(&mut self, row: usize) {
        let p = &self.state.session.project;
        let Some(pages) = row_controller_pages(p, row) else { return };
        let owner = p.channels[row].id.0;
        let Some((_, active)) = self.state.midi_controller_page.filter(|(id, _)| *id == owner) else { return };
        let mut items: Vec<_> = pages.page_names.iter().enumerate().map(|(i, title)| {
            let label = if title.is_empty() { format!("Page {}", i + 1) } else { title.clone() };
            item(label, Pick::Page(owner, i as u8)).mark(Mark::Radio(i == usize::from(active)))
        }).collect();
        items.extend([PItem::sep(), item("Rename page…", Pick::Text(owner, Field::Page(active)))]);
        popup(self, items);
    }

    pub(crate) fn midi_controller_options(&mut self, row: usize, slot: u8) {
        let p = &self.state.session.project;
        let Some(pages) = row_controller_pages(p, row) else { return };
        let owner = p.channels[row].id.0;
        let assigned = pages.knobs.get(&slot).map(ControllerIn::from);
        let kinds = TYPES.into_iter().map(|(kind, title)| {
            item(title, Pick::Kind(owner, slot, kind))
                .mark(Mark::Radio(assigned.as_ref().is_some_and(|c| c.kind == kind)))
        }).collect();
        let mut items = vec![PItem::sub("Control type", kinds)];
        if let Some(c) = assigned {
            items.insert(0, item("Enabled", Pick::Edit(owner, ControllerEdit::Enabled { slot, enabled: !c.enabled })).mark(Mark::Check(c.enabled)));
            if matches!(c.kind, ControllerKind::Cc | ControllerKind::Rpn | ControllerKind::Nrpn) {
                items.push(item(format!("Controller number ({})…", c.number), Pick::Text(owner, Field::Knob(slot, Value::Number))));
            }
            if c.kind == ControllerKind::Note {
                items.push(item(format!("Velocity ({})…", c.velocity), Pick::Text(owner, Field::Knob(slot, Value::Velocity))));
            }
            let channel = c.channel.map_or_else(|| "Inherit".into(), |channel| (channel + 1).to_string());
            let fields = [
                (format!("MIDI channel ({channel})…"), Value::Channel),
                (format!("Minimum ({})…", c.low), Value::Minimum),
                (format!("Maximum ({})…", c.high), Value::Maximum),
                (format!("Position ({})…", c.position), Value::Position),
                ("Short name…".into(), Value::Label),
                ("Full name…".into(), Value::Name),
            ];
            items.extend(fields.into_iter().map(|(label, field)| item(label, Pick::Text(owner, Field::Knob(slot, field)))));
            items.extend([PItem::sep(), item("Clear assignment", Pick::Edit(owner, ControllerEdit::Clear { slot }))]);
        }
        popup(self, items);
    }

    pub(crate) fn midi_controller_pick(&mut self, pick: Pick) -> Option<String> {
        let s = &mut self.state;
        let result = match pick {
            Pick::Page(owner, page) => {
                s.midi_controller_page = Some((owner, page));
                Ok(())
            }
            Pick::Kind(owner, slot, kind) => {
                let old = knob(s, owner, slot);
                if old.as_ref().is_some_and(|old| old.kind == kind) {
                    return None;
                }
                let message = match kind {
                    ControllerKind::Cc => Message::Cc(1),
                    ControllerKind::Rpn => Message::Rpn(0),
                    ControllerKind::Nrpn => Message::Nrpn(0),
                    ControllerKind::ChannelPressure => Message::ChannelPressure,
                    ControllerKind::Note => Message::Note { velocity: 100 },
                };
                let mut control = ControllerIn::from(&Knob::new(message));
                if let Some(old) = old {
                    control.channel = old.channel;
                    control.position = old.position;
                    control.enabled = old.enabled;
                    control.label = old.label;
                    control.name = old.name;
                }
                apply(s, owner, ControllerEdit::Assignment { slot, control })
            }
            Pick::Edit(owner, edit) => apply(s, owner, edit),
            Pick::Text(owner, field) => {
                crate::playlist::start_edit(s, EditTarget::MidiController(owner, field), self.mouse);
                if let Some(edit) = &mut s.playlist.edit {
                    edit.sel = true;
                }
                Ok(())
            }
        };
        self.invalidate();
        result.err()
    }
}

pub(crate) fn edit_text(s: &State, owner: u32, field: Field) -> String {
    let Field::Knob(slot, field) = field else {
        let Field::Page(page) = field else { unreachable!() };
        return row(s, owner).and_then(|row| row_controller_pages(&s.session.project, row))
            .and_then(|pages| pages.page_names.get(usize::from(page))).cloned().unwrap_or_default();
    };
    let Some(c) = knob(s, owner, slot) else { return String::new() };
    match field {
        Value::Number => c.number.to_string(),
        Value::Velocity => c.velocity.to_string(),
        Value::Channel => c.channel.map_or_else(|| "Inherit".into(), |channel| (channel + 1).to_string()),
        Value::Minimum => c.low.to_string(),
        Value::Maximum => c.high.to_string(),
        Value::Position => c.position.to_string(),
        Value::Label => c.label,
        Value::Name => c.name,
    }
}

pub(crate) fn accept(s: &mut State, owner: u32, field: Field, text: &str) -> Result<(), String> {
    let Field::Knob(slot, field) = field else {
        let Field::Page(page) = field else { unreachable!() };
        return apply(s, owner, ControllerEdit::PageName { page, name: text.to_owned() });
    };
    let mut c = knob(s, owner, slot).ok_or("Choose a controller type first")?;
    let number = || text.parse::<u16>().map_err(|_| "Enter a whole number");
    match field {
        Value::Number => c.number = number()?,
        Value::Velocity => c.velocity = u8::try_from(number()?).map_err(|_| "Velocity is 1–127")?,
        Value::Channel if text.is_empty() || text.eq_ignore_ascii_case("inherit") => c.channel = None,
        Value::Channel => {
            let channel = number()?;
            if !(1..=16).contains(&channel) {
                return Err("MIDI channel is 1–16 or Inherit".into());
            }
            c.channel = Some(channel as u8 - 1);
        }
        Value::Minimum => c.low = number()?,
        Value::Maximum => c.high = number()?,
        Value::Position => c.position = number()?,
        Value::Label => c.label = text.to_owned(),
        Value::Name => c.name = text.to_owned(),
    }
    apply(s, owner, ControllerEdit::Assignment { slot, control: c })
}

pub(crate) fn first_slot(page: u8) -> u8 {
    (usize::from(page) * KNOBS_PER_PAGE) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use crate::app::Action;
    use crate::keys::{Key, NamedKey};
    use crate::knobs::KnobId;
    use crate::lemon_midi_out::{Live, MidiOutInstrument, Settings, set_row_settings};

    #[test]
    fn midi_out_controller_pages_from_the_window_save_and_send() {
        let dir = std::env::temp_dir().join(format!("lemon-midi-controller-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Expression controls.lemon");
        let mut app = App::new(None);
        assert!(app.add_midi_out().is_some());
        let row = app.state.plugin_channel;
        let p = app.state.session.project.get_mut();
        assert!(set_row_settings(p, row, &Settings { port: 23, channel: 2, ..Settings::default() }));
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let instance = MidiOutInstrument::new(Live::of(&p.channels[row]), queue.clone());
        app.state.session.plugins.midi_outs.insert(row, Arc::new(Mutex::new(instance)));

        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let click = |app: &mut App, canvas: &mut os_ui::Canvas, action: Action| {
            app.paint(canvas, None);
            let hit = app.hits.iter().rev().find(|h| h.action == action).unwrap().rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
        };
        let pick = |app: &mut App, canvas: &mut os_ui::Canvas, label: &str| {
            let items = &app.state.playlist.popup.as_ref().unwrap().items;
            let index = items.iter().position(|item| item.label.starts_with(label)).unwrap();
            click(app, canvas, Action::PlPopup(index));
        };
        let type_text = |app: &mut App, text: &str| {
            app.key(&Key::Character(text.into()), false, false);
            app.key(&Key::Named(NamedKey::Enter), false, false);
        };
        click(&mut app, &mut canvas, Action::MidiControllers(row));
        click(&mut app, &mut canvas, Action::MidiControllerPages(row));
        pick(&mut app, &mut canvas, "Rename page");
        type_text(&mut app, "Expression ♫");
        for (label, text) in [
            ("Controller number", "11"),
            ("MIDI channel", "7"),
            ("Position", "8192"),
            ("Short name", "Expr"),
            ("Full name", "Expression send"),
        ] {
            click(&mut app, &mut canvas, Action::MidiControllerOptions(row, 0));
            pick(&mut app, &mut canvas, label);
            type_text(&mut app, text);
        }
        app.sync_midi_outs();
        assert!(queue.pop().is_none());
        click(&mut app, &mut canvas, Action::MidiControllerOptions(row, 0));
        pick(&mut app, &mut canvas, "Enabled");
        app.sync_midi_outs();
        assert_eq!(queue.pop().map(|out| (out.port, out.bytes)), Some((23, [0xb6, 11, 64])));
        assert!(queue.pop().is_none());
        let page = |app: &App| row_controller_pages(&app.state.session.project, row).unwrap().clone();
        let expected = page(&app);
        assert_eq!(expected.page_names[0], "Expression ♫");
        assert!(expected.knobs[&0].enabled);

        app.undo_key(false);
        assert!(!page(&app).knobs[&0].enabled);
        app.undo_key(true);
        assert_eq!(page(&app), expected);
        let action = Action::Knob(KnobId::MidiController(row, 0));
        let (target, name, value) = app.automation_target(&action).unwrap();
        assert_eq!(target, os_model::target::channel_param(app.state.session.project.channels[row].index, 0));
        assert!(name.ends_with("Expression send"));
        assert!((value - 8192.0 / 16383.0).abs() < 1e-6);

        assert!(app.save_to_result(path.clone()), "{:?}", app.state.message);
        let mut reopened = App::new(None);
        reopened.open(path.clone());
        assert_eq!(reopened.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(page(&reopened), expected);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
