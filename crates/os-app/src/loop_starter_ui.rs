// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Loop Starter's local draft and its single Arranger edit.

use std::{collections::BTreeSet, path::Path};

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
    pub(crate) locked: BTreeSet<String>,
}

impl Draft {
    pub(crate) fn fallback(&self) -> Result<f64, &'static str> {
        if self.sources.is_empty() {
            return Err("Add at least one local sound");
        }
        if self.sources.iter().all(|source| source.one_shot || source.quarters.is_some()) {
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
            self.locked.remove(self.sources.remove(index).path());
            self.selected = self.sources.len().checked_sub(1).map(|last| index.min(last));
            self.status = None;
        }
    }

    pub(crate) fn toggle_lock(&mut self) {
        let Some(source) = self.selected.and_then(|index| self.sources.get(index)) else { return };
        if !self.locked.remove(source.path()) {
            self.locked.insert(source.path().to_owned());
        }
    }

    pub(crate) fn toggle_one_shot(&mut self) {
        if let Some(source) = self.selected.and_then(|index| self.sources.get_mut(index)) {
            source.one_shot = !source.one_shot;
        }
    }

    fn add(&mut self, result: Result<Source, String>) {
        self.status = match result {
            Err(problem) => Some(problem),
            Ok(source) if self.sources.iter().any(|old| old.same_file(&source)) => Some(format!("{} is already in the draft", source.name)),
            Ok(_) if self.sources.len() == loops::MAX_LOOPS => Some(format!("This draft holds up to {} sounds", loops::MAX_LOOPS)),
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
        status: None, auditioning: false, target_root: None, tempo: None, locked: BTreeSet::new(),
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

pub fn shuffle(app: &mut App, selection_only: bool) {
    stop(app);
    let s = &mut app.state;
    let Some(Body::Project(project_forms::Form::LoopStarter(draft))) = s.dialogs.last_mut().map(|modal| &mut modal.body) else { return };
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |time| time.as_nanos() as u64).max(1);
    let count = shuffle_draft(&s.session, draft, selection_only, &mut os_session::perform::Rng(seed));
    draft.status = Some(match count {
        0 => "No alternatives in the source folders".into(),
        1 => "Replaced 1 sound".into(),
        n => format!("Replaced {n} sounds"),
    });
}

/// Alternatives come from a source's immediate folder. A tagged slot keeps its musical length.
fn shuffle_draft(s: &crate::session::Session, draft: &mut Draft, selection_only: bool, rng: &mut os_session::perform::Rng) -> usize {
    let mut used: BTreeSet<_> = draft.sources.iter().map(|source| source.path().to_owned()).collect();
    let mut count = 0;
    for (i, source) in draft.sources.iter_mut().enumerate() {
        if draft.locked.contains(source.path()) || (selection_only && draft.selected != Some(i)) {
            continue;
        }
        let Some(folder) = Path::new(source.path()).parent() else { continue };
        let Ok(entries) = std::fs::read_dir(folder) else { continue };
        let mut alternatives: Vec<_> = entries.filter_map(Result::ok).filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if !crate::browser_index::is_audio_file(name) || !path.is_file() {
                return None;
            }
            let path = path.into_os_string().into_string().ok()?;
            (!used.contains(&path)).then_some(path)
        }).collect();
        alternatives.sort_unstable();
        let start = rng.below(alternatives.len());
        let candidate = alternatives.iter().cycle().skip(start).take(alternatives.len()).find_map(|path| {
            let tagged = os_engine::sample::wav_tags(Path::new(path)).beats;
            if (source.one_shot && tagged.is_some()) || (!source.one_shot && source.quarters.is_some() && tagged != source.quarters) {
                return None;
            }
            Source::open(s, path).ok().filter(|new| !used.contains(new.path()))
        });
        if let Some(mut new) = candidate {
            used.insert(new.path().into());
            new.one_shot = source.one_shot;
            *source = new;
            count += 1;
        }
    }
    count
}

pub fn choose_audio(app: &mut App) {
    stop(app);
    let dir = app.state.session.path.as_deref().and_then(Path::parent);
    let dlg = crate::filedlg::FileDlg::new(crate::filedlg::Mode::Open, "Add local sound", "audio", Then::LoopStarterSample)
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
            let (loops, one_shots) = crate::control_ui::edit_app(app, loops::STEP, crate::control::command::Region::Project, |app| {
                plan.apply(&mut app.state.session)
            });
            app.state.rack.loop_starter_layout = draft.layout;
            app.state.raise(Win::Playlist);
            let clips = if loops == 1 { "1 loop".into() } else { format!("{loops} loops") };
            let shots = if one_shots == 1 { "1 one-shot".into() } else { format!("{one_shots} one-shots") };
            let sent = match (loops, one_shots) {
                (0, _) => shots,
                (_, 0) => clips,
                _ => format!("{clips} and {shots}"),
            };
            app.state.message = Some(format!("Sent {sent} to the Arranger"));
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
        let c = dir.join("Third.wav");
        let tone: Vec<_> = (0..4800).flat_map(|i| [(i as f32 * 0.07).sin() * 0.2; 2]).collect();
        for path in [&a, &b, &c] {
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
        app.form_click(crate::project_forms::FHit::Check(5));
        app.form_click(crate::project_forms::FHit::Check(7));
        assert_eq!(draft_mut(&mut app).unwrap().sources[0].name, "First");
        app.form_click(crate::project_forms::FHit::Check(6));
        let names: Vec<_> = draft_mut(&mut app).unwrap().sources.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(names, ["First", "Third"]);
        key(&mut app, NamedKey::Space);
        key(&mut app, NamedKey::Escape);
        assert!(!app.modal_open());
        assert_eq!(app.state.session.project, before);
        assert_eq!(app.state.session.history.done, history);

        crate::rack::run(&mut app, RCmd::LoopStarterLayout(Layout::Group));
        open(&mut app);
        app.dialog_done(Then::LoopStarterSample, dialog::Reply::File(Some(b)));
        app.form_click(crate::project_forms::FHit::Check(8));
        key(&mut app, NamedKey::Enter);
        assert!(!app.modal_open());
        let s = &app.state.session;
        let arr = s.project.arrangement().unwrap();
        assert_eq!(s.history.done, history + 1);
        assert_eq!(arr.clips.len(), 2);
        let os_model::ClipSource::Pattern(pattern) = arr.clips[1].source else { panic!("expected the editable one-shot pattern") };
        assert_eq!(s.project.pattern(pattern).unwrap().notes.len(), 4);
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
