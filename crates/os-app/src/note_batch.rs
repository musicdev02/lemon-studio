// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Apply a JSON command batch to the open piano roll through the control plane's undo transaction.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Value, json};

use crate::app::{Action, App, State, Win};
use crate::control::command::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    number: u16,
    pattern: Option<u32>,
    pub(crate) channel: u32,
    pub(crate) channel_index: u16,
}

impl Target {
    pub(crate) fn pattern_id(self) -> Option<u32> { self.pattern }

    pub fn current(s: &mut State) -> Option<Self> {
        crate::control_ui::settle_ids(s);
        let channel = s.session.project.channels.get(s.selected_channel)?;
        let number = s.pattern();
        let pattern = s.session.project.pattern(number).map(|p| p.id.0);
        Some(Self { number, pattern, channel: channel.id.0, channel_index: channel.index })
    }
}

pub(crate) fn prepare(app: &mut App) -> Option<Target> {
    for win in [Win::PianoDlg, Win::Strum, Win::Arp] {
        if app.state.shown(win) {
            app.act(Action::CloseWin(win));
        }
    }
    let target = Target::current(&mut app.state);
    if target.is_none() {
        app.say("Select a piano roll channel first".into());
    }
    target
}

pub fn choose(app: &mut App) {
    use crate::dialog::Then;
    use crate::filedlg::{FileDlg, Mode};
    let Some(target) = prepare(app) else { return };
    let dialog = FileDlg::new(Mode::Open, "Apply note commands", "note-commands", Then::NoteBatch(target)).filter("JSON", &["json"]);
    app.file_dialog(dialog);
}

pub fn apply_file(s: &mut State, target: Target, path: &Path) -> Result<usize, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    apply(s, target, &bytes)
}

fn apply(s: &mut State, target: Target, bytes: &[u8]) -> Result<usize, String> {
    if Target::current(s) != Some(target) {
        return Err("The piano roll's pattern or channel changed".into());
    }
    let known = crate::piano::notes(&s.session).iter().filter(|n| n.channel == target.channel_index).map(|n| n.id.0).collect();
    let commands = parse(bytes, target, known)?;
    let count = commands.len();
    if commands.is_empty() {
        return Ok(0);
    }
    commit(s, target, "Apply piano note commands", commands)?;
    s.piano.clear_selection();
    Ok(count)
}

pub(crate) fn replace(s: &mut State, target: Target, notes: Vec<crate::control::command::NoteIn>, step: &'static str) -> Result<Vec<u32>, String> {
    let command = Command::SetNotes { pattern: target.pattern.unwrap_or_default(), channel: Some(target.channel), notes };
    let results = commit(s, target, step, vec![command])?;
    let ids = results.last().and_then(|result| result.get("notes")).expect("SetNotes returns note IDs");
    Ok(serde_json::from_value(ids.clone()).expect("SetNotes returns a list of note IDs"))
}

fn commit(s: &mut State, target: Target, step: &'static str, commands: Vec<Command>) -> Result<Vec<Value>, String> {
    if target.pattern.is_some() {
        crate::control_ui::command(s, step, None, commands)
    } else {
        let add = Command::AddPattern { name: None, color: None, number: Some(target.number) };
        crate::control_ui::command_then(s, step, vec![add], |s, _| {
            let pattern = s.session.project.pattern(target.number).expect("AddPattern creates the requested pattern").id.0;
            commands.into_iter().map(|c| match c {
                Command::AddNotes { notes, .. } => Command::AddNotes { pattern, notes },
                Command::SetNotes { channel, notes, .. } => Command::SetNotes { pattern, channel, notes },
                _ => c,
            }).collect()
        })
    }
}

fn parse(bytes: &[u8], target: Target, mut known: HashSet<u32>) -> Result<Vec<Command>, String> {
    let values: Vec<Value> = serde_json::from_slice(bytes).map_err(|e| format!("Expected a JSON array of note commands: {e}"))?;
    values.into_iter().enumerate().map(|(i, value)| {
        parse_command(value, target, &mut known).map_err(|e| format!("Command {}: {e}", i + 1))
    }).collect()
}

fn parse_command(mut value: Value, target: Target, known: &mut HashSet<u32>) -> Result<Command, String> {
    let object = value.as_object_mut().ok_or("Expected a command object")?;
    let set = match object.get("op").and_then(Value::as_str) {
        Some("add_notes") => false,
        Some("set_notes") => true,
        _ => return Err("Use add_notes or set_notes".into()),
    };

    if let Some(value) = object.get("pattern") {
        if value.as_u64() != target.pattern.map(u64::from) || target.pattern.is_none() {
            return Err("Pattern ID must match the open piano roll".into());
        }
    }
    object.insert("pattern".into(), json!(target.pattern.unwrap_or_default()));
    if set {
        bind_channel(object, target.channel)?;
    }
    let notes = object.get_mut("notes").and_then(Value::as_array_mut).ok_or("Expected a notes array")?;
    for note in notes {
        bind_channel(note.as_object_mut().ok_or("Expected a note object")?, target.channel)?;
    }

    let command: Command = serde_json::from_value(value).map_err(|e| e.to_string())?;
    if let Command::SetNotes { notes, .. } = &command {
        let mut retained = HashSet::new();
        for id in notes.iter().filter_map(|n| n.id) {
            if !known.contains(&id) || !retained.insert(id) {
                return Err(format!("Note ID {id} is missing, repeated, or on another channel"));
            }
        }
        *known = retained;
    }
    Ok(command)
}

fn bind_channel(object: &mut serde_json::Map<String, Value>, channel: u32) -> Result<(), String> {
    if object.get("channel").is_some_and(|value| value.as_u64() != Some(u64::from(channel))) {
        return Err("Channel ID must match the open piano roll".into());
    }
    object.insert("channel".into(), json!(channel));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dialog, piano};
    use os_model::Note;

    #[test]
    fn a_note_batch_file_applies_in_one_undo_step_on_the_current_channel() {
        let mut app = App::new(None);
        let ch = piano::channel(&app.state).unwrap();
        let other = app.state.session.project.channels.iter().find(|c| c.index != ch).unwrap().index;
        let old = Note::step(other, 0);
        piano::pattern_mut(&mut app.state.session).notes.push(old);
        let target = Target::current(&mut app.state).unwrap();
        let path = std::env::temp_dir().join(format!("lemon-note-commands-{}.json", std::process::id()));
        std::fs::write(&path, br#"[
            {"op":"set_notes", "notes":[{"position":24,"key":64,"color":3}]},
            {"op":"add_notes", "notes":[{"position":48,"key":67,"release":100}]}
        ]"#).unwrap();
        app.dialog_done(dialog::Then::NoteBatch(target), dialog::Reply::File(Some(path.clone())));
        std::fs::remove_file(path).unwrap();
        let notes = piano::notes(&app.state.session);
        assert_eq!(notes.len(), 3);
        assert_eq!((notes[0].channel, notes[1].key, notes[1].colour(), notes[2].release), (other, 64, 3, 100));
        assert!(app.state.message.as_deref().is_some_and(|message| message.starts_with("Applied 2")));
        app.undo_key(false);
        assert_eq!(piano::notes(&app.state.session), [old]);
    }

    #[test]
    fn a_note_batch_rolls_back_on_bad_values_and_rejects_other_channels() {
        let mut app = App::new(None);
        let ch = piano::channel(&app.state).unwrap();
        let old = Note::step(ch, 0);
        piano::pattern_mut(&mut app.state.session).notes.push(old);
        let s = &mut app.state;
        let target = Target::current(s).unwrap();
        let other = s.session.project.channels.iter().find(|c| c.index != ch).unwrap().id.0;
        let cross = serde_json::to_vec(&json!([{"op":"add_notes", "notes":[{"channel":other,"position":24}]}])).unwrap();
        for invalid in [
            b"[{".as_slice(),
            br#"[{"op":"set_tempo", "bpm":200}]"#,
            br#"[{"op":"add_notes", "notes":[{"position":24}]},{"op":"add_notes", "notes":[{"position":48,"release":200}]}]"#,
            cross.as_slice(),
        ] {
            assert!(apply(s, target, invalid).is_err());
            assert_eq!(piano::notes(&s.session), [old]);
        }
    }

    #[test]
    fn a_note_batch_can_create_the_open_empty_pattern_with_undo() {
        let mut app = App::new(None);
        app.state.set_pattern(620);
        let target = Target::current(&mut app.state).unwrap();
        assert!(target.pattern.is_none());
        let bad = br#"[{"op":"add_notes","notes":[{"position":0,"release":200}]}]"#;
        assert!(apply(&mut app.state, target, bad).is_err());
        assert!(app.state.session.project.pattern(620).is_none());
        let good = br#"[{"op":"add_notes","notes":[{"position":0,"length":24}]}]"#;
        assert_eq!(apply(&mut app.state, target, good), Ok(1));
        assert_eq!(app.state.session.project.pattern(620).unwrap().notes.len(), 1);
        app.undo_key(false);
        assert!(app.state.session.project.pattern(620).is_none());
    }
}
