// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Open and save a single Piano Roll channel as a reusable score.

use std::{collections::HashSet, path::Path};

use os_flp::score::Score;
use os_model::Note;

use crate::app::{App, State, Win};
use crate::control::command::NoteIn;
use crate::dialog::Then;
use crate::filedlg::{FileDlg, Mode};
use crate::note_batch::{self, Target};
use crate::piano;

const EXT: &str = "fsc";

pub fn choose_open(app: &mut App) {
    let Some(target) = Target::current(&mut app.state) else {
        app.say("Select a Piano Roll channel first".into());
        return;
    };
    app.file_dialog(FileDlg::new(Mode::Open, "Open piano score", "piano-score", Then::OpenPianoScore(target)).filter("Score", &[EXT]));
}

fn committed_notes(s: &State) -> &[Note] {
    let pattern = s.pattern();
    let mut notes = piano::notes(&s.session);
    for &win in s.z.iter().rev() {
        let base = match win {
            Win::PianoDlg => s.piano_dlg.notes_before_preview(pattern, notes),
            Win::Arp => s.arp.notes_before_preview(pattern, notes),
            Win::Strum => s.strum.notes_before_preview(pattern, notes),
            _ => None,
        };
        notes = base.unwrap_or(notes);
    }
    notes
}

pub fn choose_save(app: &mut App) {
    let s = &app.state;
    let Some(ch) = piano::channel(s) else {
        app.say("Select a Piano Roll channel first".into());
        return;
    };
    let notes: Vec<_> = committed_notes(s).iter().filter(|n| n.channel == ch).copied().collect();
    if notes.is_empty() {
        app.say("The Piano Roll channel has no notes to save".into());
        return;
    }
    let score = Score { notes, ppq: s.session.project.ppq };
    app.file_dialog(FileDlg::new(Mode::Save, "Save piano score", "piano-score", Then::SavePianoScore(score))
        .filter("Score", &[EXT]).name("Piano score"));
}

pub fn save(score: &Score, path: &Path) -> Result<(), String> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXT)) {
        return Err("Use the .fsc file extension".into());
    }
    os_session::replace_file::replace(path, &score.encode()?).map_err(|e| e.to_string())
}

pub fn open(app: &mut App, target: Target, path: &Path) -> Result<usize, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let Score { ppq, mut notes } = Score::decode(&bytes)?;
    if Target::current(&mut app.state) != Some(target) {
        return Err("The Piano Roll pattern or channel changed".into());
    }
    let ppq_to = app.state.session.project.ppq;
    for note in &mut notes {
        note.rescale(ppq, ppq_to);
        if u64::from(note.position) + u64::from(note.length) > 1 << 30 || note.key > piano::TOP_KEY as u16
            || note.velocity > 128 || note.pan > 128 || note.release > 128 || note.fine_pitch > 240 || note.repeat > 14
        {
            return Err("The score has a note outside the Piano Roll ranges".into());
        }
    }
    let target = note_batch::prepare(app).ok_or("Select a Piano Roll channel first")?;
    let s = &mut app.state;
    let inputs = notes.iter().map(|n| NoteIn::of(n, target.channel)).collect();
    let ids: HashSet<_> = note_batch::replace(s, target, inputs, "Open piano score")?.into_iter().collect();
    let selected = piano::notes(&s.session).iter().enumerate().filter(|(_, n)| ids.contains(&n.id.0)).map(|(i, _)| i).collect();
    s.piano.select(s.pattern(), target.channel_index, selected);
    Ok(notes.len())
}
