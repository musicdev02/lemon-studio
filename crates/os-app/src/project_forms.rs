// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The project's forms, shown as dialogs (`dialog::Body::Project`): Rename project (Settings ▸ Project ▸ Data folder ▸
//! Rename), and the Save as and New project forms (`crate::save_form`). What Rename does once answered:
//! `crate::data_folder`. `views::project_forms` and `views::save_form` paint them.
// spec: ui/data-folder.md §6, §7

use crate::keys::{Key, NamedKey};

use crate::app::App;
use crate::data_folder::{self as df, DThen};
use crate::dialog::{spans, Answer, Body, Field, Kind, Msg, Reply, Then};

/// A form on the dialog stack.
#[derive(Debug, Clone, PartialEq)]
pub enum Form {
    Rename(Rename),
    Clip(ClipProperties),
    /// Save as or New project.
    Save(Box<crate::save_form::SaveForm>),
    /// FILE > Export audio (`crate::export_form`).
    Export(Box<crate::export_form::ExportForm>),
    /// Import MIDI data (`crate::midi_file`).
    Midi(Box<crate::midi_file::MidiForm>),
    /// Rack > Create instrument.
    #[cfg(feature = "stock-soundfont")]
    Capture(crate::instrument_capture_ui::Form),
    #[cfg(feature = "stock-soundfont")]
    SampleMap(crate::sample_map_ui::Draft),
    #[cfg(feature = "stock-soundfont")]
    SampleMapLoading,
    #[cfg(feature = "stock-soundfont")]
    CaptureProgress { done: usize, total: usize },
    /// The rack's local Loop Starter draft.
    LoopStarter(crate::loop_starter_ui::Draft),
}

/// The parts of a form that take clicks (`dialog::DHit::Form`); Cancel and the caption's × are the dialog's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FHit {
    /// A text field, by its place in the form (`Rename::FIELDS`; Save as: the name, then the Information fields).
    Field(u8),
    /// A check, by its place in the form (`Rename::CHECKS`, `save_form::CHECKS`).
    Check(u8),
    /// The main button: Rename, Save or Create.
    Main,
    /// Save as and New project: Skip, Auto, the folder button, a combo's box (`save_form::SaveForm::list`), an entry of
    /// the open list, the Information group's fold, and a click anywhere but the open list (it closes).
    Skip,
    Auto,
    Folder,
    Combo(u8),
    Item(u8),
    Fold,
    Shut,
    /// Export: a segment (row, segment) of a segmented row, a format's tile (Import MIDI data: a MIDI channel's).
    Seg(u8, u8),
    Tile(u8),
}

/// Rename project (spec: ui/data-folder.md §6): the project's name; Rename data folder, with the folder's name; Use
/// the project name, which makes the folder's name follow the project's.
#[derive(Debug, Clone, PartialEq)]
pub struct Rename {
    pub name: Field,
    pub folder: Field,
    pub rename_folder: bool,
    pub use_name: bool,
    /// The focused field: 0 the project name, 1 the folder name.
    pub focus: u8,
}

impl Rename {
    pub const TITLE: &'static str = "Rename project";
    /// The fields' labels and the checks', by their places.
    pub const FIELDS: [&'static str; 2] = ["Project name", "Data folder name"];
    pub const CHECKS: [&'static str; 2] = ["Rename data folder", "Use the project name"];
    pub const MAIN: &'static str = "Rename";

    /// The form for a project named `name` whose data folder is named `folder`: the name selected, Rename data folder
    /// ticked, Use the project name not (open question in the report: its default was not seen).
    pub fn new(name: &str, folder: &str) -> Rename {
        let mut f = Rename { name: Field::default(), folder: Field::default(), rename_folder: true, use_name: false, focus: 0 };
        f.name.set(name);
        f.name.select_all();
        f.folder.set(folder);
        f
    }

    /// The folder's new name: the project's while Use the project name is ticked.
    pub fn folder_name(&self) -> &str {
        if self.use_name { &self.name.text } else { &self.folder.text }
    }

    /// Whether the folder's field can be typed in.
    pub fn folder_editable(&self) -> bool {
        self.rename_folder && !self.use_name
    }

    /// What is wrong with the names, if anything.
    fn problem(&self) -> Option<&'static str> {
        if !df::valid_name(&self.name.text) {
            return Some("Type a project name (without \\ / : * ? \" < > |).");
        }
        (self.rename_folder && !df::valid_name(self.folder_name())).then_some("Type a data folder name (without \\ / : * ? \" < > |).")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClipProperties {
    clip: u32,
    pub(crate) fields: [Field; 2],
    pub(crate) reversed: bool,
    pub(crate) focus: usize,
}

impl ClipProperties {
    pub const TITLE: &'static str = "Audio clip properties";

    pub fn new(clip: u32, playback: crate::playlist::AudioClipPlayback) -> Self {
        let mut fields = [Field::default(), Field::default()];
        fields[0].set(&playback.pitch.to_string());
        fields[0].select_all();
        fields[1].set(&(playback.pan * 100.0).to_string());
        Self { clip, fields, reversed: playback.reversed, focus: 0 }
    }

    fn playback(&self) -> Result<crate::playlist::AudioClipPlayback, &'static str> {
        let pitch = self.fields[0].text.trim().parse::<i32>().ok().filter(|p| (-4800..=4800).contains(p))
            .ok_or("Enter a pitch between −4800 and 4800 cents.")?;
        let pan = self.fields[1].text.trim().trim_end_matches('%').trim().parse::<f64>().ok()
            .filter(|p| (-100.0..=100.0).contains(p)).ok_or("Enter a pan between −100% and 100%.")?;
        Ok(crate::playlist::AudioClipPlayback { pitch, pan: pan / 100.0, reversed: self.reversed })
    }
}

/// The top dialog's form.
fn top(app: &mut App) -> Option<&mut Form> {
    match &mut app.state.dialogs.last_mut()?.body {
        Body::Project(f) => Some(f),
        _ => None,
    }
}

impl App {
    /// Settings ▸ Project ▸ Data folder ▸ Rename: the Rename project form (spec: ui/data-folder.md §6).
    pub fn open_rename(&mut self) {
        if !crate::data_folder_ui::can_rename(&self.state) {
            return;
        }
        let name = crate::backup::project_name(self.state.session.path.as_deref());
        let folder = crate::data_folder_ui::folder(&self.state).and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
        self.show_form(Body::Project(Form::Rename(Rename::new(&name, &folder))));
    }

    /// A click on a part of the top form; `Some` closes it with that answer.
    pub fn form_click(&mut self, h: FHit) -> Option<Reply> {
        #[cfg(feature = "stock-soundfont")]
        if let Some(Form::SampleMap(draft)) = top(self) {
            match h {
                FHit::Folder => crate::sample_map_ui::browse(self),
                FHit::Auto => crate::sample_map_ui::audition(self),
                FHit::Check(0) => draft.remove(),
                FHit::Seg(0, 0) => draft.move_zone(-1),
                FHit::Seg(0, 1) => draft.move_zone(1),
                FHit::Tile(i) => draft.select(usize::from(i)),
                FHit::Field(i) => draft.focus(usize::from(i)),
                FHit::Main => return self.form_accept(),
                _ => {}
            }
            self.invalidate();
            return None;
        }
        if matches!(top(self), Some(Form::Save(_))) {
            return self.save_form_click(h);
        }
        if matches!(top(self), Some(Form::Export(_))) {
            return self.export_form_click(h);
        }
        if matches!(top(self), Some(Form::Midi(_))) {
            return self.midi_form_click(h);
        }
        if let Some(Form::LoopStarter(draft)) = top(self) {
            use os_session::loop_starter::Layout;
            match h {
                FHit::Folder => crate::loop_starter_ui::choose_audio(self),
                FHit::Tile(i) if usize::from(i) < draft.sources.len() => {
                    draft.selected = Some(usize::from(i));
                    draft.focus = false;
                    crate::loop_starter_ui::stop(self);
                }
                FHit::Field(0) => {
                    draft.focus = true;
                    draft.fallback.select_all();
                    crate::loop_starter_ui::stop(self);
                }
                FHit::Check(0) => {
                    draft.remove();
                    crate::loop_starter_ui::stop(self);
                }
                FHit::Check(1) => crate::loop_starter_ui::audition(self),
                FHit::Check(2) => crate::loop_starter_ui::stop(self),
                FHit::Check(3) => crate::loop_starter_ui::use_selected_tempo(self),
                FHit::Check(4) => {
                    draft.tempo = None;
                    crate::loop_starter_ui::stop(self);
                }
                FHit::Check(5) => draft.toggle_lock(),
                FHit::Check(6) => crate::loop_starter_ui::shuffle(self, false),
                FHit::Check(7) => crate::loop_starter_ui::shuffle(self, true),
                FHit::Check(8) => {
                    draft.toggle_one_shot();
                    crate::loop_starter_ui::stop(self);
                }
                FHit::Seg(0, i) if let Some(&layout) = Layout::ALL.get(usize::from(i)) => draft.layout = layout,
                FHit::Seg(1, i) if i <= 12 => {
                    draft.target_root = i.checked_sub(1);
                    crate::loop_starter_ui::stop(self);
                }
                FHit::Main => return self.form_accept(),
                _ => {}
            }
            self.invalidate();
            return None;
        }
        #[cfg(feature = "stock-soundfont")]
        if let Some(Form::Capture(f)) = top(self) {
            match h {
                FHit::Field(i) => f.focus(usize::from(i)),
                FHit::Main => return self.form_accept(),
                _ => {}
            }
            self.invalidate();
            return None;
        }
        if let Some(Form::Clip(f)) = top(self) {
            match h {
                FHit::Field(i) if usize::from(i) < f.fields.len() => {
                    f.focus = usize::from(i);
                    f.fields[f.focus].select_all();
                }
                FHit::Check(0) => f.reversed = !f.reversed,
                FHit::Main => return self.form_accept(),
                _ => {}
            }
            self.invalidate();
            return None;
        }
        let Some(Form::Rename(f)) = top(self) else { return None };
        match h {
            FHit::Field(0) => f.focus = 0,
            FHit::Field(_) if f.folder_editable() => f.focus = 1,
            FHit::Field(_) => {}
            FHit::Check(0) => {
                f.rename_folder = !f.rename_folder;
                if !f.folder_editable() {
                    f.focus = 0;
                }
            }
            FHit::Check(_) if f.rename_folder => {
                f.use_name = !f.use_name;
                if !f.folder_editable() {
                    f.focus = 0;
                }
            }
            FHit::Check(_) | FHit::Skip | FHit::Auto | FHit::Folder | FHit::Combo(_) | FHit::Item(_) | FHit::Fold | FHit::Shut | FHit::Seg(..) | FHit::Tile(_) => {}
            FHit::Main => return self.form_accept(),
        }
        self.invalidate();
        None
    }

    /// The form's main button (or Enter): its answer once its fields are right, else a message over it.
    fn form_accept(&mut self) -> Option<Reply> {
        #[cfg(feature = "stock-soundfont")]
        if let Some(Form::SampleMap(draft)) = top(self) {
            return match draft.mappings() {
                Ok(_) => Some(Reply::Button(Answer::Ok)),
                Err(problem) => {
                    draft.status = Some(problem);
                    self.invalidate();
                    None
                }
            };
        }
        if let Some(Form::LoopStarter(draft)) = top(self) {
            return match draft.fallback() {
                Ok(_) => Some(Reply::Button(Answer::Ok)),
                Err(problem) => {
                    self.tell(Kind::Warning, crate::loop_starter_ui::TITLE, spans(&[problem]));
                    None
                }
            };
        }
        #[cfg(feature = "stock-soundfont")]
        if let Some(Form::Capture(f)) = top(self) {
            return match f.settings() {
                Ok(_) => Some(Reply::Button(Answer::Ok)),
                Err(problem) => {
                    self.tell(Kind::Warning, crate::instrument_capture_ui::TITLE, spans(&[&problem]));
                    None
                }
            };
        }
        if let Some(Form::Clip(f)) = top(self) {
            return match f.playback() {
                Ok(_) => Some(Reply::Button(Answer::Ok)),
                Err(problem) => {
                    self.tell(Kind::Warning, ClipProperties::TITLE, spans(&[problem]));
                    None
                }
            };
        }
        let Some(Form::Rename(f)) = top(self) else { return None };
        match f.problem() {
            None => Some(Reply::Button(Answer::Ok)),
            Some(p) => {
                self.tell(Kind::Warning, Rename::TITLE, spans(&[p]));
                None
            }
        }
    }

    /// A key while a form is on top; `Some` closes it with that answer.
    pub fn form_key(&mut self, key: &Key, ctrl: bool, alt: bool) -> Option<Reply> {
        if matches!(top(self), Some(Form::Save(_))) {
            return self.save_form_key(key, ctrl, alt);
        }
        if matches!(top(self), Some(Form::Export(_))) {
            return self.export_form_key(key, ctrl, alt);
        }
        if matches!(top(self), Some(Form::Midi(_))) {
            return self.midi_form_key(key);
        }
        match key {
            Key::Named(NamedKey::Escape) => return Some(Reply::Button(Answer::Cancel)),
            Key::Named(NamedKey::Enter) => return self.form_accept(),
            _ => {}
        }
        #[cfg(feature = "stock-soundfont")]
        if let Some(Form::SampleMap(draft)) = top(self) {
            match (key, draft.focus) {
                (Key::Named(NamedKey::Tab), focus) => draft.focus(focus.map_or(0, |i| (i + 1) % draft.fields.len())),
                (key, Some(i)) => { draft.fields[i].key(key, ctrl, alt); }
                (Key::Named(NamedKey::ArrowUp), None) => draft.select(draft.selected.saturating_sub(1)),
                (Key::Named(NamedKey::ArrowDown), None) => draft.select(draft.selected.saturating_add(1)),
                _ => {}
            }
            self.invalidate();
            return None;
        }
        if let Some(Form::LoopStarter(draft)) = top(self) {
            if *key == Key::Named(NamedKey::Tab) {
                draft.focus = true;
                draft.fallback.select_all();
            } else if draft.focus {
                if draft.fallback.key(key, ctrl, alt) {
                    crate::loop_starter_ui::stop(self);
                }
            } else if *key == Key::Named(NamedKey::Delete) {
                draft.remove();
                crate::loop_starter_ui::stop(self);
            } else if *key == Key::Named(NamedKey::Space) {
                if draft.auditioning { crate::loop_starter_ui::stop(self) } else { crate::loop_starter_ui::audition(self) }
            }
            self.invalidate();
            return None;
        }
        #[cfg(feature = "stock-soundfont")]
        if let Some(Form::Capture(f)) = top(self) {
            if *key == Key::Named(NamedKey::Tab) {
                f.focus((f.focus + 1) % f.fields.len());
            } else {
                f.fields[f.focus].key(key, ctrl, alt);
            }
            self.invalidate();
            return None;
        }
        if let Some(Form::Clip(f)) = top(self) {
            if *key == Key::Named(NamedKey::Tab) {
                f.focus = (f.focus + 1) % f.fields.len();
                f.fields[f.focus].select_all();
            } else {
                f.fields[f.focus].key(key, ctrl, alt);
            }
            self.invalidate();
            return None;
        }
        let Some(Form::Rename(f)) = top(self) else { return None };
        match key {
            Key::Named(NamedKey::Tab) => {
                f.focus = if f.focus == 0 && f.folder_editable() { 1 } else { 0 };
                let fl = if f.focus == 0 { &mut f.name } else { &mut f.folder };
                fl.select_all();
            }
            _ => {
                let fl = if f.focus == 0 { &mut f.name } else { &mut f.folder };
                fl.key(key, ctrl, alt);
            }
        }
        self.invalidate();
        None
    }

    /// The top form closed with `reply`: Rename asks for confirmation (spec: ui/data-folder.md §6); Save as and New
    /// project: `App::save_form_closed`.
    pub fn form_closed(&mut self, f: Form, reply: Reply) {
        match f {
            Form::Save(f) => self.save_form_closed(*f, reply),
            Form::Export(f) => self.export_form_closed(*f, reply),
            Form::Midi(f) => self.midi_form_closed(*f, reply),
            Form::LoopStarter(mut draft) => {
                if std::mem::take(&mut draft.auditioning) {
                    self.state.session.transport.stop_preview();
                }
                if reply == Reply::Button(Answer::Ok) {
                    crate::loop_starter_ui::send(self, draft);
                }
            }
            #[cfg(feature = "stock-soundfont")]
            Form::Capture(f) => {
                if reply == Reply::Button(Answer::Ok) {
                    crate::instrument_capture_ui::choose_file(self, f);
                }
            }
            #[cfg(feature = "stock-soundfont")]
            Form::SampleMap(mut draft) => {
                crate::sample_map_ui::cancel_work(self);
                draft.preparing_preview = false;
                if draft.auditioning.take().is_some() {
                    self.state.session.transport.stop_preview();
                }
                if reply == Reply::Button(Answer::Ok) {
                    crate::sample_map_ui::choose_bank(self, draft);
                }
            }
            #[cfg(feature = "stock-soundfont")]
            Form::SampleMapLoading => crate::sample_map_ui::cancel_work(self),
            #[cfg(feature = "stock-soundfont")]
            Form::CaptureProgress { .. } => crate::instrument_capture_ui::cancel(self, true),
            Form::Clip(f) => {
                if reply == Reply::Button(Answer::Ok) && let Ok(playback) = f.playback() {
                    if let Err(e) = crate::playlist::edit_clip_playback(&mut self.state, f.clip, playback) {
                        self.show_form(Body::Project(Form::Clip(f)));
                        self.tell(Kind::Warning, ClipProperties::TITLE, spans(&[&e]));
                    }
                }
            }
            Form::Rename(f) => {
                if reply != Reply::Button(Answer::Ok) {
                    return;
                }
                let folder = f.rename_folder.then(|| f.folder_name().trim().to_string());
                let text = if folder.is_some() {
                    "Are you sure you want to rename this project and its data folder?"
                } else {
                    "Are you sure you want to rename this project?"
                };
                let then = Then::DataFolder(DThen::Rename { name: f.name.text.trim().to_string(), folder });
                self.show_msg(Msg::new(Kind::Question, "Confirmation", spans(&[text]), &[Answer::Yes, Answer::No], then));
            }
        }
        self.invalidate();
    }
}
