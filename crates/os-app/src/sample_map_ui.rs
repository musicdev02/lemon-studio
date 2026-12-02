// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Edit a local set of sample zones, audition the mapping, and create a playable instrument.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use os_session::instrument_capture::{self as capture, Mapping, Preparation, ZoneTone};

use crate::{app::App, dialog::{Body, Field, Then}, project_forms::Form};

pub const LOAD_TITLE: &str = "Edit SoundFont bank";
pub const TITLE: &str = "Create instrument from samples";
pub const LABELS: [&str; 13] = [
    "Lowest key", "Highest key", "Root key", "Lowest velocity", "Highest velocity", "Preview key", "Preview velocity",
    "Loop start frame", "Loop end (exclusive)", "Cycle group (0–4)",
    "Attenuation (cB)", "Pan (%)", "Fine tuning (cents)",
];
pub const ROWS: usize = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub zones: Vec<Mapping>,
    bank_name: Option<String>,
    pub selected: usize,
    pub fields: [Field; LABELS.len()],
    pub focus: Option<usize>,
    pub status: Option<String>,
    pub auditioning: Option<Instant>,
    pub preparing_preview: bool,
}

impl Default for Draft {
    fn default() -> Self {
        let mut fields = std::array::from_fn(|_| Field::default());
        fields[5].set("60");
        fields[6].set("100");
        Self { zones: Vec::new(), bank_name: None, selected: 0, fields, focus: None, status: None, auditioning: None, preparing_preview: false }
    }
}

impl Draft {
    fn value(&self, i: usize) -> Result<u8, String> {
        self.fields[i].text.trim().parse::<u8>().ok().filter(|v| *v <= 127)
            .ok_or_else(|| format!("Enter a MIDI value in 0–127 for {}", LABELS[i]))
    }

    fn edited(&self) -> Result<Mapping, String> {
        let mut zone = self.zones.get(self.selected).ok_or("Add an audio sample to map")?.clone();
        (zone.low, zone.high, zone.root) = (self.value(0)?, self.value(1)?, self.value(2)?);
        zone.velocity = [self.value(3)?, self.value(4)?];
        let start = self.fields[7].text.trim();
        let end = self.fields[8].text.trim();
        zone.loop_frames = match (start, end) {
            ("", "") => None,
            _ => {
                let error = "Enter both loop frames as whole numbers, or clear both to disable looping";
                Some([start.parse::<u32>().map_err(|_| error)?, end.parse::<u32>().map_err(|_| error)?])
            }
        };
        zone.cycle_group = self.value(9)?;
        zone.tone = ZoneTone {
            attenuation_cb: self.fields[10].text.trim().parse().map_err(|_| format!("Enter attenuation in 0–{} cB", ZoneTone::MAX_ATTENUATION))?,
            pan: self.fields[11].text.trim().parse().map_err(|_| "Enter pan in −100–100 percent")?,
            fine_cents: self.fields[12].text.trim().parse().map_err(|_| "Enter fine tuning in −99–99 cents")?,
        };
        zone.validate()?;
        Ok(zone)
    }

    pub fn mappings(&self) -> Result<Vec<Mapping>, String> {
        let edited = self.edited()?;
        let mut zones = self.zones.clone();
        zones[self.selected] = edited;
        capture::validate_mappings(&zones)?;
        Ok(zones)
    }

    pub fn visible(&self) -> usize {
        (self.selected / ROWS) * ROWS
    }

    fn load_fields(&mut self) {
        if let Some(zone) = self.zones.get(self.selected) {
            let [low, high] = zone.velocity;
            let key = zone.root.clamp(zone.low, zone.high);
            let velocity = 100u8.clamp(low.max(1), high.max(1));
            let values = [zone.low, zone.high, zone.root, low, high, key, velocity];
            for (field, value) in self.fields.iter_mut().zip(values) {
                field.set(&value.to_string());
            }
            for (i, field) in self.fields[7..9].iter_mut().enumerate() {
                field.set(&zone.loop_frames.map_or_else(String::new, |frames| frames[i].to_string()));
            }
            self.fields[9].set(&zone.cycle_group.to_string());
            self.fields[10].set(&zone.tone.attenuation_cb.to_string());
            self.fields[11].set(&zone.tone.pan.to_string());
            self.fields[12].set(&zone.tone.fine_cents.to_string());
        }
        self.focus = None;
    }

    pub fn select(&mut self, index: usize) {
        if index < self.zones.len() && index != self.selected {
            match self.edited() {
                Ok(edited) => {
                    self.zones[self.selected] = edited;
                    self.selected = index;
                    self.load_fields();
                    self.status = None;
                }
                Err(error) => self.status = Some(error),
            }
        }
    }

    pub fn remove(&mut self) {
        if self.selected < self.zones.len() {
            self.zones.remove(self.selected);
            self.selected = self.selected.min(self.zones.len().saturating_sub(1));
            self.load_fields();
            self.status = None;
        }
    }

    pub fn move_zone(&mut self, by: isize) {
        let Some(index) = self.selected.checked_add_signed(by).filter(|index| *index < self.zones.len()) else { return };
        match self.edited() {
            Ok(edited) => {
                self.zones[self.selected] = edited;
                self.zones.swap(self.selected, index);
                self.selected = index;
                self.load_fields();
                self.status = None;
            }
            Err(error) => self.status = Some(error),
        }
    }

    pub fn focus(&mut self, i: usize) {
        if i < self.fields.len() && !self.zones.is_empty() {
            self.focus = Some(i);
            self.fields[i].select_all();
        }
    }

    fn add(&mut self, mapping: Mapping) -> Result<(), String> {
        if self.zones.len() == capture::MAX_MAPPED_ZONES {
            return Err(format!("Use up to {} zones per instrument", capture::MAX_MAPPED_ZONES));
        }
        mapping.validate()?;
        if !self.zones.is_empty() {
            self.zones[self.selected] = self.edited()?;
        }
        self.selected = self.zones.len();
        self.zones.push(mapping);
        self.load_fields();
        Ok(())
    }
}

pub fn open(app: &mut App) {
    if app.instrument_capture.is_some() {
        app.say("Finishing the current instrument".into());
        return;
    }
    let mut draft = Draft::default();
    let s = &app.state.session;
    for &row in &app.state.rack.sel {
        let Some(channel) = s.project.channels.get(row) else { continue };
        let Some(path) = channel.sample_path.as_deref() else { continue };
        let path = crate::plugins::resolve_sample(&s.settings, path);
        if let Err(error) = draft.add(Mapping::from_sample(path.into(), channel.misc.root.min(127))) {
            draft.status = Some(error);
        }
    }
    if !draft.zones.is_empty() {
        draft.select(0);
    }
    app.show_form(Body::Project(Form::SampleMap(draft)));
}

pub fn open_bank(app: &mut App) {
    if app.instrument_capture.is_some() {
        app.say("Finishing the current instrument".into());
        return;
    }
    tick(app);
    if app.sample_map_work.is_some() {
        app.say("Finishing the previous SoundFont task".into());
        return;
    }
    let dir = app.state.session.path.as_deref().and_then(Path::parent);
    let dialog = crate::filedlg::FileDlg::new(crate::filedlg::Mode::Open, LOAD_TITLE, "mapped instrument", Then::OpenSampleMap)
        .filter("SoundFont bank", &["sf2"]).start(dir);
    app.file_dialog(dialog);
}

pub(crate) enum Pending {
    Load { bank_name: Option<String>, job: Preparation<Vec<Mapping>> },
    Preview(Preparation<os_engine::sample::Sample>),
}

impl Pending {
    fn load(&self) -> bool {
        matches!(self, Self::Load { .. })
    }

    fn cancel(&self) {
        match self {
            Self::Load { job, .. } => job.cancel(),
            Self::Preview(job) => job.cancel(),
        }
    }

    fn ready(&self) -> bool {
        match self {
            Self::Load { job, .. } => job.ready(),
            Self::Preview(job) => job.ready(),
        }
    }

    fn owns(&self, body: &Body) -> bool {
        if self.load() {
            matches!(body, Body::Project(Form::SampleMapLoading))
        } else {
            matches!(body, Body::Project(Form::SampleMap(draft)) if draft.preparing_preview)
        }
    }
}

pub fn read_bank(app: &mut App, path: PathBuf) {
    tick(app);
    if app.sample_map_work.is_some() {
        app.say("Finishing the previous SoundFont task".into());
        return;
    }
    let bank_name = path.file_stem().map(|name| format!("{} Edit.sf2", name.to_string_lossy()));
    match capture::prepare_map(path) {
        Ok(job) => {
            app.sample_map_work = Some(Pending::Load { bank_name, job });
            app.show_form(Body::Project(Form::SampleMapLoading));
        }
        Err(error) => app.tell(crate::dialog::Kind::Warning, LOAD_TITLE, crate::dialog::spans(&[&error])),
    }
}

pub fn cancel_work(app: &mut App) {
    if let Some(pending) = &app.sample_map_work {
        pending.cancel();
    }
}

pub fn forget_project(app: &mut App) {
    cancel_work(app);
    let had_preview = app.state.dialogs.iter().any(|modal| {
        matches!(&modal.body, Body::Project(Form::SampleMap(draft)) if draft.auditioning.is_some())
    });
    if had_preview {
        app.state.session.transport.stop_preview();
    }
    let len = app.state.dialogs.len();
    app.state.dialogs.retain(|modal| match &modal.body {
        Body::Project(Form::SampleMap(_) | Form::SampleMapLoading) => false,
        Body::File(dialog) => !matches!(dialog.then, Then::OpenSampleMap | Then::MapSample | Then::SaveSampleMap(_)),
        _ => true,
    });
    if len != app.state.dialogs.len() {
        app.modal_changed();
    }
}

fn top(app: &mut App) -> Option<&mut Draft> {
    match &mut app.state.dialogs.last_mut()?.body {
        Body::Project(Form::SampleMap(draft)) => Some(draft),
        _ => None,
    }
}

pub fn add_path(app: &mut App, path: PathBuf) -> bool {
    let Some(draft) = top(app) else { return false };
    let key = (60 + draft.zones.len()).min(127) as u8;
    draft.status = draft.add(Mapping::from_sample(path, key)).err();
    app.invalidate();
    true
}

pub fn browse(app: &mut App) {
    stop(app);
    app.file_dialog(crate::filedlg::FileDlg::new(crate::filedlg::Mode::Open, "Add sample zone", "audio", Then::MapSample)
        .filter("Audio", &["wav", "flac", "aif", "aiff", "ogg", "mp3", "m4a", "wv"]));
}

pub fn stop(app: &mut App) {
    if let Some(draft) = top(app) {
        let was_preparing = std::mem::take(&mut draft.preparing_preview);
        let was_playing = draft.auditioning.take().is_some();
        if was_preparing {
            cancel_work(app);
        }
        if was_playing {
            app.state.session.transport.stop_preview();
        }
        if was_preparing || was_playing {
            app.invalidate();
        }
    }
}

pub fn tick(app: &mut App) {
    if let Some(draft) = top(app)
        && draft.auditioning.is_some_and(|until| Instant::now() >= until)
    {
        draft.auditioning = None;
        app.invalidate();
    }
    let Some(work) = &app.sample_map_work else { return };
    let top_owns = app.state.dialogs.last().is_some_and(|modal| work.owns(&modal.body));
    if !top_owns {
        if app.state.dialogs.iter().any(|modal| work.owns(&modal.body)) {
            return;
        }
        work.cancel();
    }
    if !work.ready() {
        return;
    }
    match app.sample_map_work.take().expect("checked") {
        Pending::Load { bank_name, job } => {
            let result = job.finish();
            if top_owns {
                app.state.dialogs.pop();
                app.modal_changed();
                match result {
                    Ok(Some(zones)) => {
                        let mut draft = Draft { zones, bank_name, ..Draft::default() };
                        draft.load_fields();
                        app.show_form(Body::Project(Form::SampleMap(draft)));
                    }
                    Ok(None) => {}
                    Err(error) => app.tell(crate::dialog::Kind::Warning, LOAD_TITLE, crate::dialog::spans(&[&error])),
                }
            }
        }
        Pending::Preview(job) => {
            let result = job.finish();
            if top_owns {
                let draft = top(app).expect("preview form");
                draft.preparing_preview = false;
                match result {
                    Ok(Some(sample)) => {
                        let duration = Duration::from_secs_f64(sample.frames() as f64 / f64::from(sample.rate));
                        draft.auditioning = Some(Instant::now() + duration);
                        draft.status = None;
                        app.state.browser_play = None;
                        app.state.session.transport.preview_sample(sample);
                    }
                    Ok(None) => {}
                    Err(error) => draft.status = Some(error),
                }
                app.invalidate();
            }
        }
    }
}

pub fn audition(app: &mut App) {
    let Some(draft) = top(app) else { return };
    if draft.preparing_preview || draft.auditioning.is_some_and(|until| Instant::now() < until) {
        stop(app);
        return;
    }
    tick(app);
    if app.sample_map_work.is_some() {
        app.say("Finishing the previous SoundFont task".into());
        return;
    }
    let draft = top(app).expect("preview form");
    let result = (|| {
        capture::prepare_preview(draft.mappings()?, draft.value(5)?, draft.value(6)?)
    })();
    match result {
        Ok(job) => {
            draft.preparing_preview = true;
            draft.status = None;
            app.sample_map_work = Some(Pending::Preview(job));
        }
        Err(error) => draft.status = Some(error),
    }
    app.invalidate();
}

pub fn choose_bank(app: &mut App, draft: Draft) {
    let dir = app.state.session.path.as_deref().and_then(Path::parent);
    let name = draft.bank_name.clone().unwrap_or_else(|| "Mapped Instrument.sf2".into());
    let dlg = crate::filedlg::FileDlg::new(crate::filedlg::Mode::Save, "Save mapped SoundFont", "mapped instrument", Then::SaveSampleMap(draft))
        .filter("SoundFont bank", &["sf2"]).new_file().start(dir).name(&name);
    app.file_dialog(dlg);
}

pub fn save(app: &mut App, draft: Draft, target: PathBuf) {
    let result = (|| -> Result<_, String> {
        if app.instrument_capture.is_some() {
            return Err("Wait for the current instrument to finish".into());
        }
        if !target.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("sf2")) {
            return Err("Choose a file ending in .sf2".into());
        }
        let name = target.file_stem().and_then(|name| name.to_str()).filter(|name| !name.is_empty()).ok_or("Choose a name for the SoundFont")?;
        let job = capture::Job::map(name, &target, draft.mappings()?)?;
        Ok((job, name.to_owned()))
    })();
    match result {
        Ok((job, name)) => crate::instrument_capture_ui::start(app, job, name, target, Form::SampleMap(draft)),
        Err(error) => crate::instrument_capture_ui::retry(app, Form::SampleMap(draft), &error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{keys::{Key, NamedKey}, rack::RCmd};

    fn finish(app: &mut App) {
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.instrument_capture.is_some() {
            assert!(std::time::Instant::now() < limit, "zone export did not finish");
            crate::instrument_capture_ui::tick(app);
            std::thread::yield_now();
        }
    }

    fn finish_preparation(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.sample_map_work.is_some() {
            assert!(Instant::now() < deadline, "SoundFont preparation did not finish");
            app.export_tick();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn rack_sample_map_cancels_late_open_preview_and_export_then_retries_once() {
        use crate::project_forms::FHit;

        let dir = std::env::temp_dir().join(format!("lemon-rack-map-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Source.wav");
        let audio: Vec<_> = (0..4800).flat_map(|i| [(i as f32 * 0.05).sin() * 0.4; 2]).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&source).unwrap(), 48000, &audio).unwrap();
        let bank = dir.join("Original.sf2");
        capture::Job::map("Original", &bank, vec![Mapping::from_sample(source.clone(), 60)])
            .unwrap().finish().unwrap().unwrap().publish().unwrap();
        let source_bytes = std::fs::read(&source).unwrap();
        let bank_bytes = std::fs::read(&bank).unwrap();

        let mut app = App::new(None);
        app.state.session.plugins = crate::plugins::Plugins::builtins();
        app.state.session.plugins.set_rate(48000);
        let steps = app.state.session.history.done;
        let channels = app.state.session.project.channels.len();
        let escape = Key::Named(NamedKey::Escape);
        let enter = Key::Named(NamedKey::Enter);

        crate::dialog::fake::answer(Some(bank.clone()));
        crate::rack::run(&mut app, RCmd::OpenSampleMap);
        assert!(matches!(app.state.dialogs.last().map(|m| &m.body), Some(Body::Project(Form::SampleMapLoading))));
        // Give the worker a result without pumping the App tick. Escape still owns the outcome.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.sample_map_work.as_ref().unwrap().ready() {
            assert!(Instant::now() < deadline, "SoundFont read did not finish");
            std::thread::yield_now();
        }
        app.dialog_key(&escape, false, false);
        finish_preparation(&mut app);
        assert!(!app.modal_open());

        crate::dialog::fake::answer(Some(bank.clone()));
        crate::rack::run(&mut app, RCmd::OpenSampleMap);
        finish_preparation(&mut app);
        assert_eq!(top(&mut app).unwrap().zones.len(), 1);
        app.form_click(FHit::Auto);
        assert!(top(&mut app).unwrap().preparing_preview);
        app.form_click(FHit::Auto);
        finish_preparation(&mut app);
        assert!(top(&mut app).unwrap().auditioning.is_none());
        app.form_click(FHit::Auto);
        finish_preparation(&mut app);
        assert!(top(&mut app).unwrap().auditioning.is_some());

        top(&mut app).unwrap().fields[12].set("-20");
        let cancelled = dir.join("Cancelled.sf2");
        crate::dialog::fake::answer(Some(cancelled.clone()));
        app.dialog_key(&enter, false, false);
        assert!(app.instrument_capture.is_some());
        app.dialog_key(&escape, false, false);
        finish(&mut app);
        assert!(!cancelled.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(top(&mut app).unwrap().fields[12].text, "-20");
        assert_eq!(app.state.session.history.done, steps);
        assert_eq!(app.state.session.project.channels.len(), channels);

        let edited = dir.join("Edited.sf2");
        crate::dialog::fake::answer(Some(edited.clone()));
        app.dialog_key(&enter, false, false);
        finish(&mut app);
        assert_eq!(capture::read_map(&edited).unwrap()[0].tone.fine_cents, -20);
        assert_eq!(app.state.session.history.done, steps + 1);
        assert_eq!(app.state.session.project.channels.len(), channels + 1);
        assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
        assert_eq!(std::fs::read(&bank).unwrap(), bank_bytes);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);

        crate::dialog::fake::answer(Some(bank));
        crate::rack::run(&mut app, RCmd::OpenSampleMap);
        assert!(app.sample_map_work.is_some());
        app.empty_project();
        finish_preparation(&mut app);
        assert!(!app.modal_open());
        drop(app);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rack_sample_map_reorders_cycle_takes_and_reopens_the_published_groups() {
        let dir = std::env::temp_dir().join(format!("lemon-rack-cycle-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = App::new(None);
        app.state.session.plugins = crate::plugins::Plugins::builtins();
        app.state.session.plugins.set_rate(48000);
        let channels = app.state.session.project.channels.len();
        crate::rack::run(&mut app, RCmd::MapSamples);
        for i in 0..4 {
            let file = dir.join(format!("Take {i}.wav"));
            let frames: Vec<_> = (0..2000).flat_map(|frame| [(frame as f32 * (0.04 + i as f32 * 0.03)).sin() * 0.4; 2]).collect();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&file).unwrap(), 48000, &frames).unwrap();
            app.dialog_drop(file);
            let draft = top(&mut app).unwrap();
            let key = if i % 2 == 0 { "60" } else { "62" };
            draft.fields[0].set(key);
            draft.fields[1].set(key);
            draft.fields[2].set(&(60 + i).to_string());
            draft.fields[9].set(if i % 2 == 0 { "1" } else { "3" });
        }
        let bank = dir.join("Cycle.sf2");
        crate::dialog::fake::answer(Some(bank.clone()));
        app.dialog_key(&Key::Named(NamedKey::Enter), false, false);
        finish(&mut app);
        assert_eq!(app.state.session.project.channels.len(), channels + 1);
        crate::dialog::fake::answer(Some(bank.clone()));
        crate::rack::run(&mut app, RCmd::OpenSampleMap);
        finish_preparation(&mut app);
        let draft = top(&mut app).unwrap();
        assert_eq!(draft.zones.iter().map(|zone| (zone.root, zone.cycle_group)).collect::<Vec<_>>(), [(60, 1), (61, 3), (62, 1), (63, 3)]);

        use crate::project_forms::FHit;
        app.form_click(FHit::Tile(2));
        app.form_click(FHit::Seg(0, 0));
        app.form_click(FHit::Seg(0, 0));
        assert_eq!(top(&mut app).unwrap().selected, 0);
        let edited = dir.join("Reordered.sf2");
        crate::dialog::fake::answer(Some(edited.clone()));
        app.dialog_key(&Key::Named(NamedKey::Enter), false, false);
        finish(&mut app);
        assert_eq!(app.state.session.project.channels.len(), channels + 2);
        assert_eq!(capture::read_map(&edited).unwrap().iter().map(|zone| (zone.root, zone.cycle_group)).collect::<Vec<_>>(), [(62, 1), (60, 1), (61, 3), (63, 3)]);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::instrument_capture_ui::TITLE));
        assert_eq!(app.state.session.project.channels.len(), channels + 1);
        assert!(bank.is_file());
        assert_eq!(capture::read_map(&bank).unwrap()[0].root, 60);
        drop(app);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rack_zone_editor_keeps_edits_through_save_cancel_and_inserts_one_undo_step() {
        let dir = std::env::temp_dir().join(format!("lemon-rack-zone-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("A.wav");
        let b = dir.join("B.wav");
        let audio: Vec<f32> = (0..4800).flat_map(|i| [(i as f32 * 0.05).sin() * 0.4; 2]).collect();
        for path in [&a, &b] {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 48000, &audio).unwrap();
        }
        let mut app = App::new(None);
        app.state.session.plugins = crate::plugins::Plugins::builtins();
        app.state.session.plugins.set_rate(48000);
        let history = app.state.session.history.done;
        let original = app.state.session.project.channels.len();
        crate::rack::run(&mut app, RCmd::MapSamples);
        app.dialog_drop(a);
        top(&mut app).unwrap().fields[0].set("55");
        app.dialog_drop(b);
        let draft = top(&mut app).unwrap();
        assert_eq!(draft.zones[0].low, 55);
        draft.fields[0].set("60");
        draft.fields[3].set("64");
        draft.fields[7].set("32");
        draft.fields[8].set("96");
        draft.fields[10].set("120");
        draft.fields[11].set("-40");
        draft.fields[12].set("-25");
        let enter = Key::Named(NamedKey::Enter);
        app.dialog_key(&enter, false, false);
        let mapping = top(&mut app).unwrap().mappings().unwrap().remove(1);
        assert_eq!((mapping.velocity, mapping.loop_frames), ([64, 127], Some([32, 96])));
        assert_eq!(mapping.tone, ZoneTone { attenuation_cb: 120, pan: -40, fine_cents: -25 });
        assert_eq!(app.state.session.history.done, history);
        let target = dir.join("Mapped.sf2");
        crate::dialog::fake::answer(Some(target.clone()));
        app.dialog_key(&enter, false, false);
        finish(&mut app);
        assert!(target.is_file());
        assert_eq!(app.state.session.history.done, history + 1);
        assert_eq!(app.state.session.project.channels.len(), original + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::instrument_capture_ui::TITLE));
        assert_eq!(app.state.session.project.channels.len(), original);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(crate::instrument_capture_ui::TITLE));
        assert_eq!(app.state.session.project.channels.len(), original + 1);
        crate::dialog::fake::answer(Some(target.clone()));
        crate::rack::run(&mut app, RCmd::OpenSampleMap);
        finish_preparation(&mut app);
        let draft = top(&mut app).unwrap();
        assert_eq!(draft.zones.len(), 2);
        draft.select(1);
        assert_eq!((draft.fields[7].text.as_str(), draft.fields[8].text.as_str()), ("32", "96"));
        assert_eq!(draft.fields[3].text, "64");
        assert_eq!(draft.fields[10].text, "120");
        assert_eq!(draft.fields[11].text, "-40");
        assert_eq!(draft.fields[12].text, "-25");
        app.dialog_key(&Key::Named(NamedKey::Escape), false, false);
        assert_eq!(app.state.session.history.done, history + 1);
        crate::dialog::fake::answer(Some(target.clone()));
        crate::rack::run(&mut app, RCmd::OpenSampleMap);
        finish_preparation(&mut app);
        top(&mut app).unwrap().fields[1].set("64");
        let edited = dir.join("Mapped Edit.sf2");
        crate::dialog::fake::answer(Some(edited.clone()));
        app.dialog_key(&enter, false, false);
        finish(&mut app);
        assert_eq!(capture::read_map(&target).unwrap()[0].high, 60);
        assert_eq!(capture::read_map(&edited).unwrap()[0].high, 64);
        assert_eq!(app.state.session.project.channels.len(), original + 2);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::instrument_capture_ui::TITLE));
        assert_eq!(app.state.session.project.channels.len(), original + 1);
        drop(app);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
