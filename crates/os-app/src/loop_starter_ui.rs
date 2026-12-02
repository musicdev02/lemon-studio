// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Loop Starter's local draft and its single Arranger edit.

use std::path::Path;

use os_session::loop_starter::{self as loops, Layout, Plan, Settings, Source};

use crate::{app::{App, Win}, dialog::{self, Body, Field, Kind, Then}, project_forms};

pub const TITLE: &str = "Loop Starter";

#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub(crate) sources: Vec<Source>,
    pub(crate) selected: Option<usize>,
    pub(crate) fallback: Field,
    pub(crate) focus: bool,
    pub(crate) layout: Layout,
    pub(crate) status: Option<String>,
    pub(crate) auditioning: bool,
    pub(crate) target_root: Option<u8>,
    pub(crate) tempo: Option<f64>,
}

impl Draft {
    pub(crate) fn fallback(&self) -> Result<f64, &'static str> {
        if self.sources.is_empty() {
            return Err("Add at least one local audio loop");
        }
        if self.sources.iter().all(|source| source.quarters.is_some()) {
            return Ok(4.0);
        }
        self.fallback.text.trim().parse::<f64>().ok().filter(|v| (0.25..=128.0).contains(v))
            .ok_or("Enter 0.25–128 quarter notes for untagged loops")
    }

    fn settings(&self, fallback_quarters: f64) -> Settings {
        Settings { fallback_quarters, layout: self.layout, target_root: self.target_root, tempo: self.tempo }
    }

    pub(crate) fn selected_tempo(&self, project: &os_model::Project) -> Option<f64> {
        self.selected.and_then(|index| self.sources.get(index))?.tempo(project)
    }

    pub(crate) fn remove(&mut self) {
        if let Some(index) = self.selected {
            self.sources.remove(index);
            self.selected = self.sources.len().checked_sub(1).map(|last| index.min(last));
            self.status = None;
        }
    }

    fn add(&mut self, result: Result<Source, String>) {
        self.status = match result {
            Err(problem) => Some(problem),
            Ok(source) if self.sources.iter().any(|old| old.same_file(&source)) => Some(format!("{} is already in the draft", source.name)),
            Ok(_) if self.sources.len() == loops::MAX_LOOPS => Some(format!("This draft holds up to {} loops", loops::MAX_LOOPS)),
            Ok(source) => {
                self.selected = Some(self.sources.len());
                self.sources.push(source);
                None
            }
        };
    }
}

pub fn open(app: &mut App) {
    let s = &app.state;
    let mut fallback = Field::default();
    fallback.set(&loops::default_quarters(&s.session).to_string());
    let mut draft = Draft {
        sources: Vec::new(), selected: None, fallback, focus: false, layout: s.rack.loop_starter_layout,
        status: None, auditioning: false, target_root: None, tempo: None,
    };
    for path in s.rack.sel.iter().filter_map(|&i| s.session.project.channels.get(i).and_then(|c| c.sample_path.as_deref())) {
        draft.add(Source::open(&s.session, path));
    }
    app.show_form(Body::Project(project_forms::Form::LoopStarter(draft)));
}

pub fn draft_top(app: &App) -> bool {
    matches!(app.state.dialogs.last().map(|modal| &modal.body), Some(Body::Project(project_forms::Form::LoopStarter(_))))
}

fn draft_mut(app: &mut App) -> Option<&mut Draft> {
    match &mut app.state.dialogs.last_mut()?.body {
        Body::Project(project_forms::Form::LoopStarter(draft)) => Some(draft),
        _ => None,
    }
}

pub fn stop(app: &mut App) {
    if draft_mut(app).is_some_and(|draft| std::mem::take(&mut draft.auditioning)) {
        app.state.session.transport.stop_preview();
    }
}

pub fn audition(app: &mut App) {
    let Some((source, settings)) = draft_mut(app).and_then(|draft| {
        let source = draft.sources.get(draft.selected?)?.clone();
        let fallback = draft.fallback.text.trim().parse::<f64>().unwrap_or(f64::NAN);
        Some((source, draft.settings(fallback)))
    }) else { return };
    stop(app);
    match loops::audition(&app.state.session, &source, settings) {
        Ok(project) => {
            app.state.browser_play = None;
            app.state.session.transport.preview_song(project);
            if let Some(draft) = draft_mut(app) {
                draft.auditioning = true;
                draft.status = None;
            }
        }
        Err(problem) => {
            if let Some(draft) = draft_mut(app) {
                draft.status = Some(problem);
            }
        }
    }
}

pub fn use_selected_tempo(app: &mut App) {
    let Some(Body::Project(project_forms::Form::LoopStarter(draft))) = app.state.dialogs.last().map(|modal| &modal.body) else { return };
    let tempo = draft.selected_tempo(&app.state.session.project);
    if let Some(draft) = draft_mut(app) {
        draft.tempo = tempo;
    }
    stop(app);
}

pub fn choose_audio(app: &mut App) {
    stop(app);
    let dir = app.state.session.path.as_deref().and_then(Path::parent);
    let dlg = crate::filedlg::FileDlg::new(crate::filedlg::Mode::Open, "Add local audio loop", "audio", Then::LoopStarterSample)
        .filter("Audio", &["wav", "flac", "mp3", "ogg", "aif", "aiff", "m4a", "wv"])
        .start(dir);
    app.file_dialog(dlg);
}

pub fn add_path(app: &mut App, path: &Path) {
    if !draft_top(app) {
        return;
    }
    stop(app);
    let source = path.to_str().ok_or_else(|| "The audio path needs to be valid Unicode".to_string())
        .and_then(|path| Source::open(&app.state.session, path));
    if let Some(draft) = draft_mut(app) {
        draft.add(source);
    }
    app.invalidate();
}

pub fn send(app: &mut App, draft: Draft) {
    let planned = draft.fallback().map_err(str::to_owned)
        .and_then(|quarters| Plan::prepare(&app.state.session, &draft.sources, draft.settings(quarters)));
    match planned {
        Ok(plan) => {
            app.finish_rack_graph();
            crate::piano_dlg::cancel_tool(&mut app.state);
            let count = crate::control_ui::edit_app(app, loops::STEP, crate::control::command::Region::Project, |app| {
                plan.apply(&mut app.state.session)
            });
            app.state.rack.loop_starter_layout = draft.layout;
            app.state.raise(Win::Playlist);
            app.state.message = Some(format!("Sent {count} {} to the Arranger", if count == 1 { "loop" } else { "loops" }));
        }
        Err(problem) => {
            app.show_form(Body::Project(project_forms::Form::LoopStarter(draft)));
            app.tell(Kind::Warning, TITLE, dialog::spans(&[&problem]));
        }
    }
    app.invalidate();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{keys::{Key, NamedKey}, rack::RCmd};

    #[test]
    fn local_loop_starter_cancels_and_sends_one_undoable_group() {
        let dir = std::env::temp_dir().join(format!("lemon-app-loop-starter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("First.wav");
        let b = dir.join("Second.wav");
        let tone: Vec<_> = (0..4800).flat_map(|i| [(i as f32 * 0.07).sin() * 0.2; 2]).collect();
        for path in [&a, &b] {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 48000, &tone).unwrap();
        }
        let mut app = App::new(None);
        let s = &mut app.state.session;
        s.project.get_mut().channels[0].sample_path = Some(a.to_str().unwrap().into());
        let before = s.project.clone();
        let history = s.history.done;
        let open = |app: &mut App| crate::rack::run(app, RCmd::LoopStarter);
        let key = |app: &mut App, key| app.dialog_key(&Key::Named(key), false, false);

        open(&mut app);
        app.dialog_drop(b.clone());
        let Some(Body::Project(project_forms::Form::LoopStarter(draft))) = app.state.dialogs.last().map(|d| &d.body) else {
            panic!("expected a local loop draft");
        };
        assert_eq!(draft.sources.iter().map(|source| source.name.as_str()).collect::<Vec<_>>(), ["First", "Second"]);
        key(&mut app, NamedKey::Space);
        assert!(draft_mut(&mut app).unwrap().auditioning);
        app.form_click(crate::project_forms::FHit::Tile(0));
        assert!(!draft_mut(&mut app).unwrap().auditioning);
        key(&mut app, NamedKey::Space);
        key(&mut app, NamedKey::Escape);
        assert!(!app.modal_open());
        assert_eq!(app.state.session.project, before);
        assert_eq!(app.state.session.history.done, history);

        crate::rack::run(&mut app, RCmd::LoopStarterLayout(Layout::Group));
        open(&mut app);
        app.dialog_done(Then::LoopStarterSample, dialog::Reply::File(Some(b)));
        key(&mut app, NamedKey::Enter);
        assert!(!app.modal_open());
        let s = &app.state.session;
        let arr = s.project.arrangement().unwrap();
        assert_eq!(s.history.done, history + 1);
        assert_eq!(arr.clips.len(), 2);
        assert_eq!((arr.tracks[0].grouped, arr.tracks[1].grouped), (false, true));
        assert!(arr.clips.iter().all(|clip| clip.position == 0 && clip.length == 384));
        assert_eq!(s.project.channels.len(), before.channels.len() + 2);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(loops::STEP));
        assert_eq!(app.state.session.project.channels.len(), before.channels.len());
        assert!(crate::playlist::clips(&app.state.session).is_empty());
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(loops::STEP));
        assert_eq!(crate::playlist::clips(&app.state.session).len(), 2);
        drop(app);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
