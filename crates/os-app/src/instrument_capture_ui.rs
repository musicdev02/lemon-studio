// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Create instrument's settings, output chooser, and grouped rack insertion.

use std::path::{Path, PathBuf};

use os_session::instrument_capture::{self as capture, Settings};

use crate::{app::App, dialog::{self, Body, Field, Kind, Then}, project_forms};

pub const TITLE: &str = "Create instrument";
pub const FIELDS: [&str; 7] = ["Low key (MIDI)", "High key (MIDI)", "Keys per zone", "Max velocity", "Velocity layers", "Hold (ms)", "Release tail (ms)"];

#[derive(Debug, Clone, PartialEq)]
pub struct Form {
    channel: u32,
    pub(crate) fields: [Field; FIELDS.len()],
    pub(crate) focus: usize,
}

impl Form {
    fn new(channel: u32, settings: Settings) -> Self {
        let values = [
            u32::from(settings.low), u32::from(settings.high), u32::from(settings.width), u32::from(settings.velocity),
            u32::from(settings.layers), settings.hold_ms, settings.tail_ms,
        ];
        let mut fields = values.map(|value| {
            let mut field = Field::default();
            field.set(&value.to_string());
            field
        });
        fields[0].select_all();
        Self { channel, fields, focus: 0 }
    }

    pub(crate) fn settings(&self) -> Result<Settings, String> {
        use std::str::FromStr;
        let text = |i: usize| self.fields[i].text.trim();
        let problem = |i| format!("Enter a whole number for {}", FIELDS[i]);
        let settings = Settings {
            low: u8::from_str(text(0)).map_err(|_| problem(0))?,
            high: u8::from_str(text(1)).map_err(|_| problem(1))?,
            width: u8::from_str(text(2)).map_err(|_| problem(2))?,
            velocity: u8::from_str(text(3)).map_err(|_| problem(3))?,
            layers: u8::from_str(text(4)).map_err(|_| problem(4))?,
            hold_ms: u32::from_str(text(5)).map_err(|_| problem(5))?,
            tail_ms: u32::from_str(text(6)).map_err(|_| problem(6))?,
        };
        settings.validate()?;
        Ok(settings)
    }

    pub(crate) fn focus(&mut self, index: usize) {
        if index < self.fields.len() {
            self.focus = index;
            self.fields[index].select_all();
        }
    }

    fn row(&self, app: &App) -> Option<usize> {
        app.state.session.project.channels.iter().position(|c| c.id.0 == self.channel)
    }
}

pub fn open(app: &mut App, row: usize) {
    if capture::available(&app.state.session, row) {
        crate::control_ui::settle_ids(&mut app.state);
        let id = app.state.session.project.channels[row].id.0;
        app.show_form(Body::Project(project_forms::Form::Capture(Form::new(id, Settings::default()))));
    }
}

pub fn choose_file(app: &mut App, form: Form) {
    let Some(row) = form.row(app) else {
        app.tell(Kind::Warning, TITLE, dialog::spans(&["The source channel was removed"]));
        return;
    };
    let s = &app.state.session;
    let name = crate::presets::folder_name(&crate::edit::rack::channel_name(s, row));
    let dir = s.path.as_deref().and_then(Path::parent);
    let dlg = crate::filedlg::FileDlg::new(crate::filedlg::Mode::Save, "Save captured SoundFont", "captured instrument", Then::CaptureInstrument(form))
        .filter("SoundFont bank", &["sf2"])
        .new_file()
        .start(dir)
        .name(&format!("{name} Capture.sf2"));
    app.file_dialog(dlg);
}

pub fn save_chosen(app: &mut App, form: Form, target: PathBuf) {
    match add(app, &form, &target) {
        Ok(()) => {
            app.state.message = Some(format!("Created {}", target.display()));
            app.state.browser_dirs.borrow_mut().clear();
        }
        Err(problem) => {
            app.show_form(Body::Project(project_forms::Form::Capture(form)));
            app.tell(Kind::Warning, TITLE, dialog::spans(&[&problem]));
        }
    }
    app.invalidate();
}

fn add(app: &mut App, form: &Form, target: &Path) -> Result<(), String> {
    if !target.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("sf2")) {
        return Err("Choose a file ending in .sf2".into());
    }
    let source = form.row(app).ok_or("The source channel was removed")?;
    let settings = form.settings()?;
    let name = target.file_stem().and_then(|name| name.to_str()).filter(|name| !name.is_empty()).ok_or("Choose a name for the SoundFont")?;
    let state = capture::export(&app.state.session, source, name, target, settings)?;
    app.finish_rack_graph();
    crate::piano_dlg::cancel_tool(&mut app.state);
    crate::control_ui::edit_app(app, TITLE, crate::control::command::Region::Project, |app| {
        let s = &mut app.state;
        let row = crate::projects::add_plugin_channel_in(&mut s.session, crate::soundfont::FILE_NAME, name.into(), state);
        s.selected_channel = row;
        s.rack.select_only(row);
        crate::rack::autosize(s);
    });
    app.sync_soundfont();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dialog::Reply, rack::RCmd};

    #[test]
    fn rack_capture_failure_retries_and_insertion_undoes_as_one_step() {
        let dir = std::env::temp_dir().join(format!("lemon-rack-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Source.wav");
        let audio: Vec<_> = (0..4800).flat_map(|i| {
            let sample = (i as f32 * 0.05).sin() * 0.4;
            [sample, sample]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), 48000, &audio).unwrap();
        let mut app = App::new(None);
        let s = &mut app.state.session;
        s.plugins = crate::plugins::Plugins::builtins();
        s.plugins.set_rate(48000);
        s.project.write_if(|project| {
            project.channels[0].sample_path = Some(path.to_str().unwrap().into());
            project.groups = vec!["Instrument sources".into(), os_model::UNSORTED_GROUP.into()];
            project.current_group = Some(0);
            project.channels[0].rack.group = Some(0);
            true
        });
        let original = s.project.clone();
        let steps = s.history.done;

        crate::rack::run(&mut app, RCmd::CreateInstrument(0));
        let mut form = match app.state.dialogs.pop().unwrap().body {
            Body::Project(project_forms::Form::Capture(form)) => form,
            _ => panic!("rack did not open the capture form"),
        };
        for (field, value) in form.fields.iter_mut().zip(["48", "71", "12", "100", "2", "40", "30"]) {
            field.set(value);
        }
        let broken = dir.join("missing").join("Bank.sf2");
        app.dialog_done(Then::CaptureInstrument(form.clone()), Reply::File(Some(broken)));
        assert_eq!(app.state.session.project, original);
        assert_eq!(app.state.session.history.done, steps);
        assert!(matches!(app.state.dialogs.last().map(|modal| &modal.body), Some(Body::Msg(_))));
        app.state.dialogs.clear();

        let output = dir.join("Bank.sf2");
        app.dialog_done(Then::CaptureInstrument(form), Reply::File(Some(output.clone())));
        let s = &app.state.session;
        assert_eq!(s.history.done, steps + 1);
        assert_eq!(s.project.channels.len(), original.channels.len() + 1);
        let created = s.project.channels.last().unwrap();
        assert!(crate::soundfont::is_soundfont(created));
        assert_eq!(created.rack.group, Some(0));
        assert_eq!(app.state.selected_channel, s.project.channels.len() - 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(TITLE));
        assert_eq!(app.state.session.project.channels.len(), original.channels.len());
        assert!(output.is_file());
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(TITLE));
        assert_eq!(app.state.session.project.channels.len(), original.channels.len() + 1);
        drop(app);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
