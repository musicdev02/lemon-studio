// Copyright (C) 2026 thacer13
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Opening and saving, the session's half: a project file read into the session, and the project as playback and the
//! hosted plugins have it written to a file. The interface adds what is its own (the views, Lemon Studio's state, the
//! time spent: `App::open`, `App::write_project`).

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)

use os_model::Project;
use std::path::Path;

use crate::session::Session;

/// Sampler channels keep their sample and settings in Lemon Sampler: copied to the channel so the FLP stores them.
pub fn store_samplers(ses: &mut Session) {
    // Save can run before the next host tick, including immediately after Undo or Redo.
    crate::control::host::sample_loads(ses);
    for row in ses.hosted_rows.clone() {
        if ses.project.channels.get(row).is_some_and(|c| c.kind.is_sampler()) {
            let lemon = ses.plugins.descriptor(row).is_some_and(|d| d.name == crate::plugins::LEMON_SAMPLER);
            if let Some(st) = ses.plugins.state(row).filter(|_| lemon) {
                crate::plugins::store_sampler(&ses.settings, &mut ses.project.get_mut().channels[row], &st);
            }
            if let Some(p) = ses.plugins.sampler_path(row) {
                // A placeholder path that still names the same file is kept as the project wrote it.
                let ch = &mut ses.project.get_mut().channels[row];
                if ch.sample_path.as_deref().is_some_and(|old| crate::plugins::resolve_sample(&ses.settings, old) == p) {
                    continue;
                }
                // An empty path: the sample was taken out (spec: flp/events/channels.md "Loop points (event 251)").
                if !p.is_empty() {
                    ch.sample_path = Some(p);
                } else if ch.sample_path.is_some() {
                    ch.clear_sample();
                }
            }
        }
    }
}

/// The built-in recreations write their settings into the model as the file's own plugin state: Lemon Parametric
/// EQ, Tesla (as Edison), Pulp Filter (as Love Philter) and Press (as Maximus) into their slots, Lemon Trio into its
/// channels.
pub fn store_builtin_states(ses: &mut Session) {
    use crate::plugins::{EDISON_FILE_NAME, EQ_FILE_NAME, LOVE_PHILTER_FILE_NAME, MAXIMUS_FILE_NAME};
    for key in ses.plugins.hosted.keys().copied().filter(|&k| k >= crate::plugins::FX_KEY).collect::<Vec<_>>() {
        let Some((t, k)) = crate::plugins::fx_of(key) else { continue };
        let Some(slot) = ses.project.get_mut().mixer.iter_mut().find(|m| m.index == t).and_then(|m| m.slots[usize::from(k)].as_mut()) else { continue };
        let st = match slot.name.as_str() {
            EQ_FILE_NAME => ses.plugins.eq_file_state(key),
            EDISON_FILE_NAME => ses.plugins.edison_file_state(key),
            LOVE_PHILTER_FILE_NAME => ses.plugins.love_philter_file_state(key),
            MAXIMUS_FILE_NAME => ses.plugins.maximus_file_state(key),
            file => ses.plugins.recreation_file_state(key, file),
        };
        if let Some(st) = st {
            slot.state = st;
        }
    }
    crate::osc3::store(&ses.settings, ses.project.get_mut(), &ses.plugins);
    crate::citrus::store(ses.project.get_mut(), &ses.plugins);
    crate::smith::store(ses.project.get_mut(), &ses.plugins);
    crate::slicer::store(ses.project.get_mut(), &ses.plugins);
    crate::drums::store(ses.project.get_mut(), &ses.plugins);
    crate::soundfont::store(ses.project.get_mut(), &ses.plugins);
}

/// The write's purpose. The ZIP packer supplies its own names for packaged media.
#[derive(Clone, Copy)]
pub enum WriteKind<'a> {
    Project,
    NewProject,
    FolderRename(&'a crate::project_files::FolderMedia),
    Copy,
    Backup,
    Archive,
}

impl WriteKind<'_> {
    pub fn is_project(self) -> bool {
        matches!(self, Self::Project | Self::NewProject | Self::FolderRename(_))
    }
}

/// Writes the project to `target`; `before` is the project before the interface stored its part, `extra` Lemon
/// Studio's own events (`lemon_state::events`) and `edit` the interface's change to the copy written. Returns the size
/// written, or why not, and what the status bar says.
pub fn write_in(ses: &mut Session, target: &Path, before: os_model::Project, mut extra: Vec<os_flp::Event>, kind: WriteKind<'_>, edit: &mut dyn FnMut(&mut os_model::Project)) -> (Result<u64, String>, String) {
    store_builtin_states(ses);
    let tempo = ses.tempo();
    ses.project.write_if(|p| p.tempo.replace(tempo) != Some(tempo));
    // Kept as the project says, or pattern mode, as a new project's (an unsaved change of none).
    ses.project.write_if(|p| {
        let unset = p.song_mode.is_none();
        p.song_mode.get_or_insert(false);
        unset
    });
    if ses.project != before {
        ses.dirty = true;
    }
    // A project that was not opened from a file gets a new FLP built from the model.
    let mut file = if let Some(file) = &ses.file {
        file.clone()
    } else {
        // The new file's blocks are the model's channels and mixer tracks in order.
        crate::project_io::settle_origins(ses.project.get_mut());
        // FL's files always have a playlist, and the mixer is stored after it (spec: flp/events/mixer.md).
        if ses.project.arrangements.is_empty() {
            ses.project.get_mut().arrangements.push(os_flp::project::default_arrangement());
        }
        let mut first = ses.project.clone();
        crate::edit::rack::as_saved(&mut first);
        crate::project_plugins::store_hosted(&mut first, &ses.plugins);
        match os_flp::project::create(&first) {
            Ok(f) => f,
            Err(e) => return (Err(e.to_string()), format!("Save failed: {e}")),
        }
    };
    // Deleted, cloned and moved channels are written by `apply` (os-flp `restructure`); it edits a copy so a failed
    // save leaves the loaded file as it was.
    // Hosted CLAP / VST3 plugins are written as wrapped plugins with their current state (spec: flp/events/plugins.md).
    let control = &mut ses.control;
    ses.project.write_if(|p| control.settle(p));
    let mut proj = ses.project.clone();
    crate::edit::rack::as_saved(&mut proj);
    let mut programs = crate::vst2_programs::Programs::read(ses.file.as_ref());
    let previous_plugin_states = crate::project_plugins::store_hosted_for_save(&mut proj, &ses.plugins, &mut programs);
    let relocated = match kind {
        WriteKind::Archive => Ok(Vec::new()),
        WriteKind::FolderRename(media) => media.apply(&mut proj).map_err(str::to_owned),
        WriteKind::Project | WriteKind::NewProject | WriteKind::Copy | WriteKind::Backup => rebase_package_media(
            &mut proj, &ses.settings, ses.path.as_deref().or(ses.template_source.as_deref()), target,
            !matches!(kind, WriteKind::Backup) || ses.path.is_none(),
        ),
    };
    let relocated = match relocated {
        Ok(relocated) => relocated,
        Err(e) => return (Err(e.clone()), format!("Save failed: {e}")),
    };
    edit(&mut proj);
    programs.retain_for(&proj);
    if let Err(e) = os_flp::project::complete_layout(&proj, &mut file) {
        return (Err(e.to_string()), format!("Save failed: {e}"));
    }
    let mut lost = os_flp::project::unsaved_parts(&proj, &file);
    if crate::project_files::is_flp(target) && proj.channels.iter().any(|channel| channel.misc.arp.template.is_some()) {
        lost.push("arpeggiator sequence templates");
    }
    if crate::project_files::is_flp(target) && !proj.effect_outputs.is_empty() {
        lost.push("hosted effect output routes");
    }
    if crate::project_files::is_flp(target) && crate::remote::project_links(ses).next().is_some() {
        lost.push("project MIDI links");
    }
    if crate::project_files::is_flp(target) && proj.automations.iter().any(|a| a.tempo_range != os_model::TempoRange::LEGACY) {
        lost.push("automation clip Tempo ranges");
    }
    if crate::project_files::is_flp(target) && programs.has_programs() {
        lost.push("active programs of VST2 parameter-only plugins");
    }
    if crate::project_files::is_flp(target) && proj.channels.iter().any(|c| c.misc.pitch_range != 2) {
        lost.push("channel pitch ranges");
    }
    if crate::project_files::is_flp(target) && proj.channels.iter().any(|c| {
        os_model::midi_out::is_midi_out(c) && c.midi_out_controllers.is_some()
    }) {
        lost.push("MIDI Out controller pages");
    }
    if crate::project_files::is_flp(target) && crate::lemon_state::uses_automation_lfo_continuation(&proj) {
        lost.push("automation LFO continuation");
    }
    let mut backup_error = None;
    // Added mixer tracks are written before the hidden last track (spec: flp/events/mixer.md "Adding tracks").
    let result = os_flp::project::apply(&proj, &mut file)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            if !crate::project_files::is_flp(target) {
                let written = os_flp::project::load(&file).map_err(|e| e.to_string())?;
                let ids = crate::lemon_state::object_ids(&proj, &written);
                let at = extra.iter().position(|event| event.id > ids.id).unwrap_or(extra.len());
                extra.insert(at, ids);
                extra.insert(at + 1, crate::lemon_state::recording_takes(&proj));
                extra.push(crate::lemon_state::clip_timeline_lengths(&proj));
                extra.push(os_flp::lemon::arp_templates_event(&proj));
                extra.push(crate::lemon_state::effect_outputs(&proj));
                extra.extend(crate::lemon_state::project_midi_links(ses));
                extra.push(os_flp::lemon::automation_tempo_ranges_event(&proj));
                extra.extend(programs.event());
                extra.push(os_flp::lemon::channel_pitch_ranges_event(&proj));
                extra.push(os_flp::lemon::midi_out_controllers_event(&proj));
                extra.push(crate::lemon_state::automation_lfo_continuation(&proj));
            }
            crate::project_io::lemon_or_flp(&mut file, target, extra)
        })
        .and_then(|()| file.to_bytes().map_err(|e| e.to_string()))
        .and_then(|b| {
            if matches!(kind, WriteKind::NewProject | WriteKind::Backup) {
                return crate::replace_file::create_new(target, &b)
                    .map(|()| b.len() as u64).map_err(|e| format!("{}: {e}", target.display()));
            }
            crate::replace_file::replace_checked(target, &b, |destination| {
                if !crate::project_files::is_flp(target) && crate::project_files::is_flp(destination) {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,
                        format!("{} is an FLP. Choose a new Lemon Studio project file.", destination.display())));
                }
                if !matches!(kind, WriteKind::Archive) {
                    backup_error = crate::backup::keep_overwritten(
                        target, crate::data_folder::backup_folder_for(&ses.settings, &proj, Some(target)),
                    ).err();
                }
                Ok(())
            }).map(|()| b.len() as u64).map_err(|e| e.to_string())
        });
    let mut message = match &result {
        Ok(_) if lost.is_empty() => format!("Saved {}", target.display()),
        Ok(_) => format!("Saved {} (not stored yet: {})", target.display(), lost.join(", ")),
        Err(e) => format!("Save failed: {e}"),
    };
    if result.is_ok() {
        if let Some(names) = previous_plugin_states {
            message.push_str(&format!(". Kept previous settings for {names} because the current plugin state was unavailable"));
        }
        if let Some(error) = backup_error {
            message.push_str(&format!(". Could not keep the previous version ({error})"));
        }
        if kind.is_project() {
            ses.backup.clear_recovery();
            ses.template_source = None;
        }
        crate::history::protect_recorded_files(ses);
        // The saved file now holds the channels and mixer tracks in model order, and the plugins as written.
        crate::project_io::settle_origins(ses.project.get_mut());
        for (row, path) in relocated {
            ses.project.get_mut().channels[row].sample_path = Some(path);
        }
        crate::project_plugins::adopt_saved(ses.project.get_mut(), &proj);
        ses.file = Some(file);
        ses.path = Some(target.to_path_buf());
    }
    (result, message)
}

/// A project moved outside its package still refers to the source audio. A save in the same folder leaves package
/// references relative. ZIP exports resolve the source paths and generate their own archive-relative names.
fn rebase_package_media(
    project: &mut Project,
    settings: &crate::settings_file::SettingsStore,
    old_project: Option<&Path>,
    target: &Path,
    check_destination: bool,
) -> Result<Vec<(usize, String)>, String> {
    let Some(old_project) = old_project else { return Ok(Vec::new()) };
    let absolute = |path: &Path| std::path::absolute(crate::project_files::physical_project_path(path)).ok();
    let Some(source) = absolute(old_project).and_then(|p| p.parent().map(Path::to_path_buf)) else { return Ok(Vec::new()) };
    let Some(target) = absolute(target) else { return Ok(Vec::new()) };
    let Some(destination) = target.parent().filter(|dir| *dir != source.as_path()) else { return Ok(Vec::new()) };
    // The recovery UI opens a named project's backup in the original project's media folders.
    let destination_folders = if check_destination {
        let data = crate::data_folder::resolve(project, Some(&target));
        let samples = data.as_ref().map(|dir| dir.join(crate::data_folder::SAMPLES_DIR));
        std::iter::once(destination.to_path_buf()).chain(data).chain(samples).collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut relocated = Vec::new();
    for (row, channel) in project.channels.iter_mut().enumerate() {
        let previous = channel.sample_path.clone();
        let mut non_unicode = false;
        let mut conflict = None;
        crate::project_files::visit_media(channel, |stored, _| {
            let relative = os_engine::sample::project_relative_path(stored)?;
            let sibling = source.join(&relative);
            let actual = if sibling.is_file() {
                sibling
            } else {
                let resolved = std::path::absolute(crate::plugins::resolve_sample(settings, stored)).ok()?;
                if !resolved.is_file() {
                    if let Some(found) = os_engine::sample::in_search_folders(&destination_folders, &relative) {
                        conflict.get_or_insert_with(|| format!(
                            "Saving here would use {} for the missing sample {stored}. Relink it or pick another folder.", found.display()
                        ));
                    }
                    return None;
                }
                resolved
            };
            let path = actual.into_os_string().into_string();
            non_unicode |= path.is_err();
            path.ok()
        })?;
        if let Some(error) = conflict {
            return Err(error);
        }
        if non_unicode {
            return Err("A package media path cannot be stored as Unicode".into());
        }
        if let Some(path) = &channel.sample_path && previous.as_ref() != Some(path) {
            relocated.push((row, path.clone()));
        }
    }
    Ok(relocated)
}

/// Every hosted instance goes and nothing is loading (a project opens, the program ends).
pub fn reset_hosted(ses: &mut Session) {
    ses.plugins.clear();
    ses.loading = None;
    ses.samples.wait = false;
    ses.fx_requests.clear();
    ses.hosted_rows.clear();
    ses.plugins.sampler_failed.clear();
    ses.plugins.fx_failed.clear();
    ses.plugins.wrap_failed.clear();
    ses.plugins.native_failed.clear();
    ses.plugins.not_found.clear();
    ses.transport.set_instruments(Vec::new());
    ses.transport.set_effects(Vec::new());
}

/// Another project replaces the session's (open, New, a MIDI file opened as a project): playback and the hosted
/// plugins stop, and what the session remembers of the old project goes: a recording take (unwritten), what
/// performance mode launched, the playback positions, the history and the control plane.
pub fn leave_in(ses: &mut Session) {
    // A pending ZIP import can no longer choose the active project after another project has taken its place.
    if ses.zipping.as_ref().is_some_and(|zip| zip.job == crate::zipped::Job::Import) {
        ses.zipping = None;
    }
    crate::one_click::finish_without_placing(ses);
    crate::track_rec::finish_without_placing(ses);
    ses.transport.silence();
    reset_hosted(ses);
    ses.rec.forget();
    ses.perform = crate::perform::Perform::default();
    ses.pat_pos = 0;
    ses.song_pos = 0;
    ses.history.reset();
    ses.template_source = None;
    ses.project_midi_links.clear();
    ses.control.reset();
    ses.backup = Default::default();
    ses.soundfont_quality.clear();
    ses.vocoder_contour.clear();
}

/// `project`, read from `file` at `path`, becomes the session's, after `leave_in`. The interface then sets its views
/// (`App::open`) and starts the loading (`start_loading`).
pub fn open_in(ses: &mut Session, file: os_flp::FlpFile, mut project: os_model::Project, path: std::path::PathBuf) {
    leave_in(ses);
    // As saved (event 9); a file without it opens in song mode, as in FL 26 (spec: flp/engine-events.md "Project").
    project.song_mode = Some(project.song_mode.unwrap_or(true));
    project.current_pattern = Some(project.current_pattern.unwrap_or(1).max(1));
    project.tempo = Some(project.tempo.unwrap_or(130.0));
    ses.project = crate::locked::Locked::new(project);
    // Opening in song mode sets the initial values, as FL 26 does (spec: flp/engine-events.md "Event 216"); the project
    // is opened with them, not changed.
    crate::init::apply(ses);
    // One whose file has no start is started now, as a writer creating a project does (spec:
    // flp/events/project-info.md "Writer notes").
    ses.project.get_mut().work_time.get_or_insert_with(crate::project_info::work_time_now);
    ses.file = Some(file);
    ses.path = Some(path);
    ses.control.event(&crate::control::By::User, "opened", ses.path.as_ref().map_or(String::new(), |p| p.display().to_string()), Vec::new());
    // Live notes use the new project.
    ses.dirty = true;
    // Ids for what the file holds, before Lemon Studio's own state (which names channels by position) is applied.
    ses.control.settle(ses.project.get_mut());
}

/// The opened project's samples start decoding and its plugins starting (`loading::tick`).
pub fn start_loading(ses: &mut Session) {
    ses.missing.unreadable_samples.clear();
    ses.plugins.set_resampling(&ses.settings);
    ses.loading = Some(crate::loading::Loading::start(&ses.settings, &ses.project));
    ses.samples.wait = true;
}

/// Reads the project file at `path`: its file and project, and whether it was converted. A project in the layout used
/// before version 24.2 is converted to the current one (spec: flp/layouts.md "Converting to the newer layout"); one the
/// conversion cannot handle is refused with the version it was saved by (the second part of the error).
pub fn read(path: &Path) -> Result<(os_flp::FlpFile, os_model::Project, bool), (String, Option<String>)> {
    let mut f = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| os_flp::FlpFile::parse(&b).map_err(|e| e.to_string())).map_err(|e| (e, None))?;
    if let Some(format) = f.header().and_then(os_flp::Header::format).filter(|&format| format != 0) {
        return Err((format!("unsupported project format {format:#x} in FLhd header"), None));
    }
    // The raw parser keeps Lemon Studio's extension chunks opaque. Reject a malformed extension
    // here so the session never opens with missing settings or discovers the error on save.
    if os_flp::lemon::is_lemon(&f) {
        if os_flp::lemon::version(&f).is_none() {
            return Err(("truncated LMhd project header".into(), None));
        }
        os_flp::lemon::events(&f).map_err(|e| (format!("invalid Lemon Studio project data: {e}"), None))?;
    }
    match os_flp::project::upgrade(&mut f).and_then(|converted| Ok((os_flp::project::load(&f)?, converted))) {
        Ok((p, converted)) => Ok((f, p, converted)),
        Err(os_flp::project::ProjectError::LegacyLayout(v)) => Err((os_flp::project::ProjectError::LegacyLayout(v.clone()).to_string(), Some(v))),
        Err(e) => Err((e.to_string(), None)),
    }
}

/// Describes what was opened, including any layout conversion the reader performed.
pub fn opened_message(path: &Path, converted: bool) -> String {
    let note = if converted { " (converted the older FLP layout)" } else { "" };
    format!("Opened {}{note}", path.display())
}

/// The plugin host's work on one tick without an interface (`--render`, `--serve`): the opened project's loading, the
/// stock plugins kept in step with the project, the mixer's effects and containers, the commands' plugins, samples into
/// the samplers, and the instances' housekeeping. What it would show is dropped.
pub fn host_tick(ses: &mut Session) {
    // Follow channel IDs before loading. Mixer requests move their instances before slot IDs reconcile
    // the result, in the same order as the window's tick.
    let plan = crate::control::host::follow_plan(ses, true, false);
    crate::control::host::follow_apply(ses, plan);
    if crate::loading::tick(ses, false) == Some(true) {
        if !ses.plugins.not_found.is_empty() {
            eprintln!("Unavailable plugins (kept in the project): {}", ses.plugins.not_found.join(", "));
        }
        for error in std::mem::take(&mut ses.missing.unreadable_samples) {
            eprintln!("Could not read project sample {error}");
        }
    }
    crate::lemon_midi_out::sync_midi_outs(ses);
    let _ = crate::edit::mixer::fx_requests_in(ses);
    let plan = crate::control::host::follow_plan(ses, false, true);
    crate::control::host::follow_apply(ses, plan);
    let _ = crate::container::sync_containers_in(ses);
    if ses.loading.is_none() {
        crate::project_plugins::sync_effects(ses);
        crate::project_plugins::sync_wrapped(ses);
        crate::osc3::sync_osc3(ses);
        crate::citrus::sync_citrus(ses);
        crate::smith::sync_smith(ses);
        crate::slicer::sync_slicer(ses);
        crate::drums::sync_drums(ses);
        crate::soundfont::sync_soundfont(ses);
        if crate::native::enabled() {
            crate::project_plugins::host_native(ses, false);
        }
    }
    crate::control::host::host_commands(ses);
    crate::control::host::sample_loads(ses);
    let _ = ses.plugins.idle_headless();
    ses.touched = Default::default();
}

/// Saves the project to `target` without an interface (a client of `--serve`): what a `.lemon` file keeps of the
/// interface's choices is what a new interface starts with (`lemon_state::Looks::none`), and the time spent is the
/// project's. On success the project counts as saved. Returns the size written, or why not, and what was said.
pub fn save(ses: &mut Session, target: &Path) -> (Result<u64, String>, String) {
    let kept = Kept::of(ses);
    store_samplers(ses);
    let before = ses.project.clone();
    let looks = crate::lemon_state::Looks::none();
    let extra = crate::lemon_state::events_in(ses, &ses.plugins, &looks);
    let (result, message) = write_in(ses, target, before, extra, WriteKind::Project, &mut |_| {});
    if result.is_ok() {
        mark_saved(ses, &looks);
    } else {
        kept.put(ses);
    }
    (result, message)
}

/// The project as it is now counts as saved (or opened, or made), with the interface's choices `looks`: what unsaved
/// changes are measured against (`App::unsaved`).
pub fn mark_saved(ses: &mut Session, looks: &crate::lemon_state::Looks) {
    // New things get their ids before the copy, so ids alone are no unsaved change.
    let control = &mut ses.control;
    ses.project.write_if(|p| control.settle(p));
    ses.saved = (ses.project.clone(), ses.tempo(), crate::lemon_state::saved_form_in(ses, &ses.plugins, looks));
    ses.plugin_edited = false;
}

/// Opens the project file at `path` without an interface (`--render`, `--serve`): read, made the session's with what a
/// `.lemon` file keeps of the project, Patcher slots as containers, counted as saved, and loading. Returns what an
/// interface would say, or why it could not open.
pub fn open_headless(ses: &mut Session, path: &Path) -> Result<String, String> {
    let (file, project, converted) = read(path).map_err(|(e, _)| format!("Could not open {}: {e}", path.display()))?;
    open_in(ses, file, project, path.to_path_buf());
    let origin = crate::project_files::physical_project_path(path);
    let parent = origin.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let data = crate::data_folder::resolve(&ses.project, Some(&origin));
    let samples = data.as_ref().map(|d| d.join(crate::data_folder::SAMPLES_DIR));
    os_engine::sample::set_search_folders(std::iter::once(parent.to_path_buf()).chain(data).chain(samples).collect());
    if let Some(f) = ses.file.take() {
        crate::lemon_state::apply_session(ses, &f);
        ses.file = Some(f);
    }
    let effects = ses.plugins.effects.clone();
    let patchers = crate::container::open_patchers(ses, &effects);
    mark_saved(ses, &crate::lemon_state::Looks::none());
    start_loading(ses);
    let mut message = opened_message(path, converted);
    if let Some(patchers) = patchers {
        message.push_str(&format!(". {patchers}"));
    }
    Ok(message)
}

/// The plugins the program offers without an interface: the built-in ones and those the last scan found.
pub fn last_scan() -> crate::plugins::Plugins {
    let mut p = crate::plugins::Plugins::builtins();
    if let Some(cache) = crate::plugin_db::Cache::load() {
        p.merge(&cache);
    }
    p
}

/// What a failed save or a copy leaves as it was: the live model, file association, saved point and pending playback
/// synchronization.
pub struct Kept {
    project: os_model::Project,
    written: Option<&'static std::panic::Location<'static>>,
    path: Option<std::path::PathBuf>,
    file: Option<os_flp::FlpFile>,
    saved: (os_model::Project, f64, Vec<u8>),
    plugin_edited: bool,
    dirty: bool,
}

impl Kept {
    pub fn of(ses: &Session) -> Kept {
        Kept {
            project: ses.project.clone(),
            written: ses.project.written_at(),
            path: ses.path.clone(),
            file: ses.file.clone(),
            saved: ses.saved.clone(),
            plugin_edited: ses.plugin_edited,
            dirty: ses.dirty,
        }
    }

    pub fn put(self, ses: &mut Session) {
        (ses.path, ses.file, ses.saved, ses.plugin_edited) = (self.path, self.file, self.saved, self.plugin_edited);
        ses.project = crate::locked::Locked::restored(self.project, self.written);
        ses.dirty = self.dirty;
    }
}

/// Writes a copy of the project to `target` without an interface (a backup of a served session): as `save`, but the
/// project keeps its file, name and saved point.
pub fn copy(ses: &mut Session, target: &Path) -> Result<(), String> {
    let kept = Kept::of(ses);
    store_samplers(ses);
    let before = ses.project.clone();
    let extra = crate::lemon_state::events_in(ses, &ses.plugins, &crate::lemon_state::Looks::none());
    let (result, message) = write_in(ses, target, before, extra, WriteKind::Backup, &mut |_| {});
    kept.put(ses);
    result.map(|_| ()).map_err(|_| message.trim_start_matches("Save failed: ").to_string())
}

/// Whether the project changed since it was last opened, saved or made, with the interface's choices `looks`: the
/// session's half of `App::unsaved`.
pub fn unsaved(ses: &Session, looks: &crate::lemon_state::Looks) -> bool {
    !crate::projects::same_as_saved(&ses.saved.0, &ses.project)
        || ses.saved.1 != ses.tempo()
        || ses.saved.2 != crate::lemon_state::saved_form_in(ses, &ses.plugins, looks)
        || ses.plugin_edited
}

/// The file just written holds the model's channels and mixer tracks in order: each one's file block is its position
/// (os-flp `apply` follows moved channels and the effect slots of moved mixer tracks by these).
/// Makes the file written to `target` a `.lemon` file (Lemon Studio's chunks around the FLP's, saved by this version,
/// with `extra`: Lemon Studio's own state, `crate::lemon_state`), or a plain FLP for a target named `.flp`, which has no
/// place for `extra` (spec: flp/lemon-format.md).
pub fn lemon_or_flp(file: &mut os_flp::FlpFile, target: &std::path::Path, mut extra: Vec<os_flp::Event>) -> Result<(), String> {
    if crate::project_files::is_flp(target) {
        os_flp::lemon::to_flp(file);
        return Ok(());
    }
    extra.insert(0, os_flp::lemon::saved_by(&format!("Lemon Studio {}", crate::version::VERSION)));
    os_flp::lemon::to_lemon(file, &extra).map_err(|e| e.to_string())
}

pub fn settle_origins(p: &mut Project) {
    for (i, c) in p.channels.iter_mut().enumerate() {
        c.rack.origin = Some(i as u16);
    }
    for (i, m) in p.mixer.iter_mut().enumerate() {
        m.origin = Some(i as u16);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_headless_save_restores_the_model_and_dirty_flag() {
        let dir = std::env::temp_dir().join(format!("lemon-headless-save-recovery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = crate::settings_file::SettingsStore::memory();
        let mut ses = Session::new(crate::projects::default_project(&st), crate::transport::Transport::new(None), st);
        let target = dir.join("Saved.lemon");
        assert!(save(&mut ses, &target).0.is_ok());
        let bytes = std::fs::read(&target).unwrap();
        let original = ses.file.clone();
        ses.project.get_mut().song_mode = None;
        ses.project.get_mut().info.title = Some("Still edited".into());
        ses.dirty = false;
        let before = ses.project.clone();
        let written = ses.project.written_at();
        let saved = ses.saved.clone();
        let conflict = dir.join("Conflict.lemon");
        std::fs::create_dir(&conflict).unwrap();
        assert!(save(&mut ses, &conflict).0.is_err());
        assert_eq!((ses.path.as_ref(), &ses.file, &ses.saved), (Some(&target), &original, &saved));
        assert_eq!(ses.project, before);
        assert_eq!(ses.project.written_at(), written);
        assert!(!ses.dirty);
        assert!(unsaved(&ses, &crate::lemon_state::Looks::none()));
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert!(save(&mut ses, &target).0.is_ok());
        assert!(!unsaved(&ses, &crate::lemon_state::Looks::none()));
        let (_, reopened, _) = read(&target).unwrap();
        assert_eq!(reopened.info.title.as_deref(), Some("Still edited"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    use os_flp::{Chunk, ChunkBody, Event, Tag, Value, lemon};

    #[test]
    fn headless_replacement_keeps_the_previous_project_bytes() {
        let root = std::env::temp_dir().join(format!("lemon-headless-overwritten-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let backup_root = root.join("Backup");
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = Some(backup_root.clone()));
        let target = root.join("Song.lemon");
        let st = crate::settings_file::SettingsStore::memory();
        let mut ses = Session::new(crate::projects::default_project(&st), crate::transport::Transport::new(None), st);
        assert!(save(&mut ses, &target).0.is_ok());
        let previous = std::fs::read(&target).unwrap();
        ses.project.get_mut().info.title = Some("First edit".into());
        assert!(save(&mut ses, &target).0.is_ok());
        let backup_dir = crate::backup::project_folder(&backup_root, &target);
        let records: Vec<_> = std::fs::read_dir(backup_dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(records.len(), 1);
        assert_eq!(std::fs::read(&records[0]).unwrap(), previous);
        assert_eq!(read(&target).unwrap().1.info.title.as_deref(), Some("First edit"));
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_save_preserves_future_extension_payloads_and_header() {
        let root = std::env::temp_dir().join(format!("lemon-future-native-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let original = root.join("Newer.lemon");
        let output = root.join("Edited.lemon");
        let st = crate::settings_file::SettingsStore::memory();
        let mut ses = Session::new(crate::projects::default_project(&st), crate::transport::Transport::new(None), st);
        ses.project.get_mut().patterns[0].name = Some("Pattern".into());
        let mut file = os_flp::project::create(&ses.project).unwrap();
        let future_height = Event::new(lemon::PLAYLIST_HEIGHTS, Value::var([2, 9, 7, 5]));
        let old_patterns = Event::new(lemon::PATTERN_GROUPS, Value::var([1, 0, 0, 0, 0]));
        let unknown = Event::new(230, Value::var([7, 8, 9, 10]));
        lemon::to_lemon(&mut file, &[future_height.clone(), old_patterns, unknown.clone()]).unwrap();
        let ChunkBody::Raw(header) = &mut file.chunks[0].body else { panic!("raw Lemon header") };
        header[..2].copy_from_slice(&(lemon::VERSION + 1).to_le_bytes());
        header.extend([24, 8, 16]);
        let original_header = header.clone();
        let bytes = file.to_bytes().unwrap();
        std::fs::write(&original, &bytes).unwrap();

        let (file, project, _) = read(&original).unwrap();
        let original_events = lemon::events(&file).unwrap();
        open_in(&mut ses, file, project, original.clone());
        ses.project.get_mut().info.title = Some("Edited in this version".into());
        ses.project.get_mut().patterns[0].group = Some("Current event layout".into());
        assert!(save(&mut ses, &output).0.is_ok());
        let (saved, project, _) = read(&output).unwrap();
        let events = lemon::events(&saved).unwrap();
        for id in [future_height.id, unknown.id] {
            assert_eq!(events.iter().find(|e| e.id == id), original_events.iter().find(|e| e.id == id));
        }
        assert_eq!(saved.chunks[0].body, ChunkBody::Raw(original_header));
        assert_eq!(project.info.title.as_deref(), Some("Edited in this version"));
        assert_eq!(project.patterns[0].group.as_deref(), Some("Current event layout"));
        assert_eq!(std::fs::read(&original).unwrap(), bytes);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_save_as_and_backup_keep_portable_samples_in_the_source_folder() {
        let root = std::env::temp_dir().join(format!("lemon-relocated-media-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        let backups = source.join("Backup");
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::create_dir_all(&backups).unwrap();
        let original = source.join("Kick.wav");
        let duplicate = destination.join("Kick.wav");
        std::fs::write(&original, b"original recording").unwrap();
        std::fs::write(&duplicate, b"unrelated audio").unwrap();
        let first = source.join("Song.lemon");
        let backup = backups.join("Song.lemon");
        let moved = destination.join("Song.lemon");

        let st = crate::settings_file::SettingsStore::memory();
        let mut ses = Session::new(crate::projects::default_project(&st), crate::transport::Transport::new(None), st);
        ses.project.get_mut().channels[0].sample_path = Some("./Kick.wav".into());
        assert!(save(&mut ses, &first).0.is_ok());
        let bytes = std::fs::read(&first).unwrap();
        os_engine::sample::set_thread_search_folders(vec![source]);
        assert!(save(&mut ses, &moved).0.is_ok());
        assert_eq!(ses.path.as_deref(), Some(moved.as_path()));
        let settings = ses.settings.clone();
        let contents = |project_path: &Path| {
            let (_, reopened, _) = read(project_path).unwrap();
            let path = reopened.channels[0].sample_path.as_deref().unwrap();
            os_engine::sample::set_thread_search_folders(vec![project_path.parent().unwrap().to_path_buf()]);
            std::fs::read(crate::plugins::resolve_sample(&settings, path)).unwrap()
        };
        assert_eq!(contents(&moved), b"original recording");
        assert_eq!(ses.project.channels[0].sample_path.as_deref(), original.to_str());

        let (_, kept, _) = read(&first).unwrap();
        assert_eq!(kept.channels[0].sample_path.as_deref(), Some("./Kick.wav"));
        open_in(&mut ses, os_flp::FlpFile::parse(&bytes).unwrap(), kept, first.clone());
        os_engine::sample::set_thread_search_folders(vec![first.parent().unwrap().to_path_buf()]);
        copy(&mut ses, &backup).unwrap();
        assert_eq!(ses.path.as_deref(), Some(first.as_path()));
        assert_eq!(ses.project.channels[0].sample_path.as_deref(), Some("./Kick.wav"));
        assert_eq!(contents(&backup), b"original recording");
        assert_eq!(std::fs::read(&first).unwrap(), bytes);
        assert_eq!(std::fs::read(&duplicate).unwrap(), b"unrelated audio");
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn open_save_as_and_backup_keep_nested_project_audio_with_same_name() {
        let root = std::env::temp_dir().join(format!("lemon-nested-media-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        let backups = source.join("Backup");
        for folder in [source.join("Audio"), destination.join("Audio"), backups.clone()] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let original = source.join("Audio").join("Take.wav");
        let sibling = source.join("Take.wav");
        let other_take = destination.join("Audio").join("Take.wav");
        for (path, signal) in [(&original, 0.25), (&sibling, -0.25), (&other_take, -0.5)] {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 44100, &[signal; 512]).unwrap();
        }
        let first = source.join("Take.lemon");
        let backup = backups.join("Take.lemon");
        let moved = destination.join("Take.lemon");
        let fresh = || {
            let st = crate::settings_file::SettingsStore::memory();
            Session::new(crate::projects::default_project(&st), crate::transport::Transport::new(None), st)
        };
        let mut ses = fresh();
        let reference = ".\\Audio\\Take.wav";
        ses.project.get_mut().channels[0].sample_path = Some(reference.into());
        assert!(save(&mut ses, &first).0.is_ok());
        let first_bytes = std::fs::read(&first).unwrap();

        let assert_audio = |ses: &Session| {
            let path = ses.project.channels[0].sample_path.as_deref().unwrap();
            let resolved = crate::plugins::resolve_sample(&ses.settings, path);
            let decoded = os_engine::sample::load_shared(Path::new(&resolved)).unwrap();
            assert_eq!(decoded.left[0], 0.25, "{path} resolved to {resolved}");
        };
        open_headless(&mut ses, &first).unwrap();
        assert_audio(&ses);
        copy(&mut ses, &backup).unwrap();
        assert_eq!(ses.project.channels[0].sample_path.as_deref(), Some(reference));
        assert!(save(&mut ses, &moved).0.is_ok());
        assert_eq!(ses.project.channels[0].sample_path.as_deref(), original.to_str());
        for file in [&moved, &backup] {
            let mut reopened = fresh();
            open_headless(&mut reopened, file).unwrap();
            assert_audio(&reopened);
        }
        assert_eq!(std::fs::read(&first).unwrap(), first_bytes);

        std::fs::remove_file(&original).unwrap();
        open_headless(&mut ses, &first).unwrap();
        let stored = ses.project.channels[0].sample_path.as_deref().unwrap();
        let resolved = crate::plugins::resolve_sample(&ses.settings, stored);
        assert_eq!(Path::new(&resolved), original);
        assert!(os_engine::sample::load_shared(Path::new(&resolved)).is_err());

        let safe_folder = root.join("unoccupied");
        std::fs::create_dir_all(&safe_folder).unwrap();
        let safe = safe_folder.join("Copy.lemon");
        assert!(save(&mut ses, &safe).0.is_ok());
        open_headless(&mut ses, &safe).unwrap();
        assert_eq!(ses.project.channels[0].sample_path.as_deref(), Some(reference));
        assert!(os_engine::sample::load_shared(&safe_folder.join("Audio/Take.wav")).is_err());

        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn relocating_a_packaged_soundfont_only_changes_its_path_field() {
        let root = std::env::temp_dir().join(format!("lemon-relocated-font-{}", std::process::id()));
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let path = source.join("Piano.sf2");
        std::fs::write(&path, b"font").unwrap();
        let st = crate::settings_file::SettingsStore::memory();
        let mut project = crate::projects::default_project(&st);
        let channel = &mut project.channels[0];
        channel.kind = os_model::ChannelKind::Plugin;
        channel.plugin = Some(crate::soundfont::FILE_NAME.into());
        channel.sample_path = None;
        let mut font = lemon_soundfont::state::State::default();
        font.set_path("./Piano.sf2");
        let opaque = [9, 18, 27];
        let mut raw = font.to_bytes();
        raw.extend(opaque);
        channel.plugin_state = Some(raw);

        let old = source.join("Song.lemon");
        let moved = root.join("Song.lemon");
        assert!(rebase_package_media(&mut project, &st, Some(&old), &moved, true).unwrap().is_empty());
        font.set_path(path.to_str().unwrap());
        let mut expected = font.to_bytes();
        expected.extend(opaque);
        assert_eq!(&project.channels[0].plugin_state, &Some(expected));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "stock-formula-controller")]
    #[test]
    fn hosted_controller_and_automation_survive_save_move_copy_and_replace() {
        use crate::control::command::{Command, PointIn};
        use crate::edit::automation::{controller_output, ControllerSource};
        use crate::edit::mixer::FxReq;
        use crate::plugins::{fx_key, Plugins, LEMON_FORMULA_CONTROLLER};
        use crate::transport::Export;
        use os_engine::PlayMode;
        use os_model::{target, AutoMode, AutoPoint};

        const RATE: u32 = 8000;
        let dir = std::env::temp_dir().join(format!("lemon-controller-reopen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sample = dir.join("tone.wav");
        let tone: Vec<f32> = (0..RATE * 2).flat_map(|i| {
            let v = (i as f32 * 0.25).sin() * 0.5;
            [v, v]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&sample).unwrap(), RATE, &tone).unwrap();

        let new_session = || {
            let st = crate::settings_file::SettingsStore::memory();
            let mut ses = Session::new(crate::projects::empty_project(&st), crate::transport::Transport::new(None), st);
            ses.plugins = Plugins::builtins();
            ses.plugins.set_rate(RATE);
            ses
        };
        let mut ses = new_session();
        ses.control.settle(ses.project.get_mut());
        let mixer = ses.project.mixer[1].id.0;
        let master = target::mixer(0, target::MIXER_VOLUME);
        Command::AddAudioClip { path: sample.display().to_string(), track: 1, position: 0, mixer: Some(mixer) }.apply(&mut ses).unwrap();
        let hold = |beat, value| PointIn::of(&AutoPoint { mode: AutoMode::Hold, ..AutoPoint::new(beat, value) });
        let auto = Command::AddChannel {
            name: Some("Master fader".into()), plugin: None, sample: None, track: None, kind: Some("automation".into()), color: None,
            target: Some(master), points: vec![hold(0.0, 0.8), hold(2.0, 0.2), hold(4.0, 0.2)], children: Vec::new(),
        }.apply(&mut ses).unwrap().result["channel"].as_u64().unwrap() as u32;
        let auto_index = ses.project.channels.iter().find(|ch| ch.id.0 == auto).unwrap().index;
        Command::AddClip { track: 2, position: 0, length: Some(384), pattern: None, channel: Some(auto) }.apply(&mut ses).unwrap();

        let add = |slot| Command::AddEffect { track: mixer, slot: Some(slot), plugin: LEMON_FORMULA_CONTROLLER.into() };
        let original = add(0).apply(&mut ses).unwrap().result["slot"].as_u64().unwrap() as u32;
        host_tick(&mut ses);
        let settings = os_engine::effects::formula_ctrl::Settings { formula: "0.4".into(), ..Default::default() };
        let state = crate::plugins::recreation_state_from_fl(LEMON_FORMULA_CONTROLLER, &settings.to_state()).unwrap();
        assert!(ses.plugins.set_state(fx_key(1, 0), &state));
        let source = |slot| ControllerSource { track: 1, slot, output: 0 };
        let target = target::mixer(1, target::MIXER_VOLUME);
        let link = |slot| Command::SetControllerLink { target, source: Some(source(slot)) };
        link(0).apply(&mut ses).unwrap();

        let path = dir.join("controller.lemon");
        let reopen = |ses: &mut Session| {
            let (saved, message) = save(ses, &path);
            assert!(saved.is_ok(), "{message}");
            let mut reopened = new_session();
            open_headless(&mut reopened, &path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while reopened.loading.is_some() && std::time::Instant::now() < deadline {
                host_tick(&mut reopened);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(reopened.loading.is_none());
            host_tick(&mut reopened);
            reopened
        };
        let mut ses = reopen(&mut ses);
        let key = |slot| fx_key(1, slot);
        let owner = |ses: &Session, slot| ses.plugins.hosted.get(&key(slot)).map(|h| h.owner.0);
        assert_eq!(owner(&ses, 0), Some(original));
        assert_eq!(ses.project.mixer[1].slots[0].as_ref().unwrap().name, os_flp::wrapper::WRAPPER);
        assert_eq!(ses.project.automation(auto_index).unwrap().targets, [master]);
        assert_eq!(ses.project.controller_links[0].source_slot(), Some((1, 0)));
        assert_eq!(controller_output(&ses.project, source(0)).as_deref(), Some("Formula"));
        link(0).apply(&mut ses).unwrap();

        let render = |ses: &mut Session| {
            let output = dir.join("render.wav");
            ses.plugins.set_offline(true);
            let project = crate::edit::rack::play_project_in(ses);
            ses.transport.export(&project, PlayMode::Song, RATE, crate::export::Job::wav(&output));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let result = loop {
                if let Export::Done(result) = ses.transport.export_status() {
                    break result;
                }
                assert!(std::time::Instant::now() < deadline, "export did not finish");
                std::thread::sleep(std::time::Duration::from_millis(2));
            };
            ses.plugins.set_offline(false);
            result.unwrap();
            let audio = os_engine::sample::load(&output).unwrap();
            let peak = |from, to| audio.left[from..to].iter().fold(0.0f32, |peak, n| peak.max(n.abs()));
            (peak(1000, 3000), peak(9000, 11000))
        };
        let (quiet, automated) = render(&mut ses);
        assert!(quiet > 0.01 && (automated / quiet - os_dsp::level::curve(0.25)).abs() < 0.01, "{quiet} -> {automated}");

        let index = ses.plugins.effect_index(LEMON_FORMULA_CONTROLLER).unwrap();
        let copy_state = ses.plugins.state(key(0)).unwrap();
        // The UI's effect-preset path uses an AddEffect command and loads the captured state when hosting.
        let queue_from_state = |ses: &mut Session, slot, state| {
            let done = add(slot).apply(ses).unwrap();
            let id = done.result["slot"].as_u64().unwrap() as u32;
            ses.control.host.retain(|r| !matches!(r, crate::control::HostReq::Effect { slot, .. } if slot.0 == id));
            ses.fx_requests.push(FxReq::Create { owner: os_model::Id(id), index, state: Some(state) });
            (id, done.undo)
        };
        let (copy, _) = queue_from_state(&mut ses, 2, copy_state);
        Command::MoveEffect { track: mixer, slot: 2, to: 1 }.apply(&mut ses).unwrap();
        host_tick(&mut ses);
        assert_eq!(owner(&ses, 2), None);
        assert_eq!(owner(&ses, 1), Some(copy));
        assert_ne!(copy, original);
        assert_eq!(ses.project.controller_links[0].source_slot(), Some((1, 0)));
        let settings = os_engine::effects::formula_ctrl::Settings { formula: "0.8".into(), ..Default::default() };
        let louder = crate::plugins::recreation_state_from_fl(LEMON_FORMULA_CONTROLLER, &settings.to_state()).unwrap();
        assert!(ses.plugins.set_state(key(1), &louder));
        Command::MoveEffect { track: mixer, slot: 0, to: 1 }.apply(&mut ses).unwrap();
        host_tick(&mut ses);
        assert_eq!((owner(&ses, 0), owner(&ses, 1)), (Some(copy), Some(original)));
        assert_eq!(ses.project.controller_links[0].source_slot(), Some((1, 1)));
        assert!((render(&mut ses).0 - quiet).abs() < 0.001);

        let (replacement, undo) = queue_from_state(&mut ses, 1, louder.clone());
        host_tick(&mut ses);
        assert_ne!(replacement, original);
        assert_eq!(owner(&ses, 1), Some(replacement));
        assert!(ses.project.controller_links.is_empty());
        assert!(render(&mut ses).0 > quiet * 1.5);
        undo.apply(&mut ses).unwrap();
        host_tick(&mut ses);
        assert_eq!(owner(&ses, 1), Some(original));
        assert_eq!(ses.project.controller_links[0].source_slot(), Some((1, 1)));
        assert!((render(&mut ses).0 - quiet).abs() < 0.001);
        let mut ses = reopen(&mut ses);
        assert_eq!((owner(&ses, 0), owner(&ses, 1)), (Some(copy), Some(original)));
        assert_eq!(ses.project.controller_links[0].source_slot(), Some((1, 1)));
        assert!((render(&mut ses).0 - quiet).abs() < 0.001);

        // Undo before the UI replacement has ever run. Its other host and the original controller
        // must both remain live. Redo then starts the still-uncreated replacement with its preset.
        let instance = |ses: &Session, slot| ses.plugins.hosted[&key(slot)].plugin.clone();
        let same_instance = std::sync::Arc::ptr_eq;
        let linked = instance(&ses, 1);
        let neighbor = instance(&ses, 0);
        let (pending, undo) = queue_from_state(&mut ses, 1, louder.clone());
        let redo = undo.apply(&mut ses).unwrap().undo;
        host_tick(&mut ses);
        assert!(same_instance(&linked, &instance(&ses, 1)));
        assert!(same_instance(&neighbor, &instance(&ses, 0)));
        assert_eq!(ses.project.controller_links[0].source_slot(), Some((1, 1)));
        assert!((render(&mut ses).0 - quiet).abs() < 0.001);
        let undo = redo.apply(&mut ses).unwrap().undo;
        host_tick(&mut ses);
        assert_eq!(owner(&ses, 1), Some(pending));
        assert_eq!(ses.plugins.state(key(1)).unwrap(), louder);
        assert!(ses.project.controller_links.is_empty());
        undo.apply(&mut ses).unwrap();
        host_tick(&mut ses);

        let linked = instance(&ses, 1);
        let (_, undo) = queue_from_state(&mut ses, 1, louder);
        undo.apply(&mut ses).unwrap();
        Command::MoveEffect { track: mixer, slot: 1, to: 0 }.apply(&mut ses).unwrap();
        host_tick(&mut ses);
        assert!(same_instance(&linked, &instance(&ses, 0)));
        assert!(same_instance(&neighbor, &instance(&ses, 1)));
        assert_eq!(ses.project.controller_links[0].source_slot(), Some((1, 0)));
        assert!((render(&mut ses).0 - quiet).abs() < 0.001);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn editing_clip_targets_keeps_opaque_imported_link_records() {
        use crate::control::{apply_in, By, Command};
        use os_model::{target, ChannelKind};

        const LINK: u8 = 227;
        const OPAQUE: u32 = 0x9abc_1234;
        const OTHER: u32 = 0x9abc_5678;
        let known = target::mixer(1, target::MIXER_VOLUME);
        let added = target::mixer(2, target::MIXER_VOLUME);
        let opaque_targets = [OPAQUE.to_le_bytes(), OTHER.to_le_bytes()];
        let st = crate::settings_file::SettingsStore::memory();
        let mut p = crate::projects::default_project(&st);
        for (index, name, first) in [(1, "Source", OPAQUE), (2, "Destination", OTHER)] {
            p.channels.push(os_model::Channel {
                kind: ChannelKind::Automation,
                ..crate::projects::sampler_channel(index, name, 0)
            });
            p.automations.push(os_flp::project::new_automation(index, first, 0.5, 4.0));
        }
        p.automations[0].targets.extend([known, OPAQUE]);
        p.arrangements.push(os_flp::project::default_arrangement());
        let mut file = os_flp::project::create(&p).unwrap();
        os_flp::project::complete_layout(&p, &mut file).unwrap();
        let events = file.chunks.iter_mut().find_map(|chunk| match &mut chunk.body {
            ChunkBody::Events(events) => Some(events),
            _ => None,
        }).unwrap();
        let is_opaque = |e: &Event| e.id == LINK && e.data().is_some_and(|d| {
            d.get(8..12).is_some_and(|target| opaque_targets.iter().any(|raw| target == raw))
        });
        // Two occurrences of one unknown target carry different raw fields and suffix bytes.
        for (i, event) in events.iter_mut().filter(|event| is_opaque(event)).enumerate() {
            let mut data = event.data().unwrap().to_vec();
            data[4] = 0xa1 + i as u8;
            data[12] = 0xb1 + i as u8;
            data.extend([0xc1 + i as u8, 0xd1 + i as u8]);
            event.value = Value::Var { prefix: Some(vec![0x80 | data.len() as u8, 0]), data };
        }
        let dir = std::env::temp_dir().join(format!("lemon-opaque-automation-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("import.flp");
        let saved = dir.join("edited.lemon");
        std::fs::write(&path, file.to_bytes().unwrap()).unwrap();

        let raw_links = |file: &os_flp::FlpFile| -> Vec<(Vec<u8>, Vec<u8>)> {
            file.chunks.iter().find_map(|chunk| match &chunk.body {
                ChunkBody::Events(events) => Some(events.iter().filter(|event| is_opaque(event))
                    .map(|event| (event.prefix_bytes().unwrap(), event.data().unwrap().to_vec())).collect()),
                _ => None,
            }).unwrap()
        };
        let opaque = raw_links(&file);
        assert_eq!(opaque.len(), 3);
        assert!(opaque.iter().all(|(prefix, data)| prefix.len() == 2 && data.len() == 22));
        let transport = crate::transport::Transport::new(None);
        let mut ses = Session::new(Project::default(), transport, st);
        open_headless(&mut ses, &path).unwrap();
        assert_eq!(raw_links(ses.file.as_ref().unwrap()), opaque);

        let edit = |ses: &Session, channel, targets| Command::SetAutomationTargets {
            channel: ses.project.channel(channel).unwrap().id.0,
            targets,
        };
        let update = |ses: &mut Session, changes, source: &[u32], dest: &[u32]| {
            apply_in(ses, &By::User, Some("Automation clip targets"), changes).unwrap();
            let (result, message) = save(ses, &saved);
            assert!(result.is_ok(), "{message}");
            open_headless(ses, &saved).unwrap();
            let file = ses.file.as_ref().unwrap();
            assert_eq!(raw_links(file), opaque);
            assert_eq!(ses.project.automation(1).unwrap().targets, source);
            assert_eq!(ses.project.automation(2).unwrap().targets, dest);
        };
        let source = vec![OPAQUE, known, OPAQUE, added];
        let add = edit(&ses, 1, source.clone());
        update(&mut ses, vec![add], &source, &[OTHER]);
        let remove_from_source = edit(&ses, 1, vec![OPAQUE, OPAQUE, added]);
        let add_to_destination = edit(&ses, 2, vec![OTHER, known]);
        update(&mut ses, vec![remove_from_source, add_to_destination], &[OPAQUE, OPAQUE, added], &[OTHER, known]);
        let remove = edit(&ses, 1, vec![OPAQUE, OPAQUE]);
        update(&mut ses, vec![remove], &[OPAQUE, OPAQUE], &[OTHER, known]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imported_project_keeps_unknown_data_through_session_save_and_failed_open() {
        let dir = std::env::temp_dir().join(format!("lemon-project-io-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.flp");
        let target = dir.join("target.lemon");
        let corrupt = dir.join("broken.lemon");
        let st = crate::settings_file::SettingsStore::memory();
        let mut file = os_flp::project::create(&crate::projects::default_project(&st)).unwrap();
        let unknown = Chunk { tag: Tag(*b"Xtra"), body: ChunkBody::Raw(vec![0xde, 0xad]) };
        file.chunks.push(unknown.clone());
        let bytes = file.to_bytes().unwrap();
        std::fs::write(&source, &bytes).unwrap();
        let transport = crate::transport::Transport::new(None);
        let mut ses = Session::new(Project::default(), transport, st);
        open_headless(&mut ses, &source).unwrap();
        ses.project.get_mut().arrangements.push(os_flp::project::default_arrangement());
        let (result, message) = save(&mut ses, &target);
        assert!(result.is_ok(), "{message}");
        assert_eq!(std::fs::read(&source).unwrap(), bytes);
        let (mut saved, p, _) = read(&target).unwrap();
        assert!(lemon::is_lemon(&saved));
        assert_eq!(p.arrangements.len(), 1);
        assert!(saved.chunks.contains(&unknown));

        let keep = Event::new(255, Value::var([0xca, 0xfe]));
        lemon::to_lemon(&mut saved, &[keep.clone()]).unwrap();
        std::fs::write(&target, saved.to_bytes().unwrap()).unwrap();
        open_headless(&mut ses, &target).unwrap();
        assert!(save(&mut ses, &target).0.is_ok());
        let (saved, _, _) = read(&target).unwrap();
        assert_eq!(lemon::data(&saved, keep.id).as_deref(), keep.data());

        let mut broken = saved.clone();
        let extra = broken.chunks.iter_mut().find(|c| c.tag == lemon::EXTRA).unwrap();
        extra.body = ChunkBody::Raw(vec![255, 0x80]);
        std::fs::write(&corrupt, broken.to_bytes().unwrap()).unwrap();
        let error = open_headless(&mut ses, &corrupt).unwrap_err();
        assert!(error.contains("invalid Lemon Studio project data"), "{error}");
        assert_eq!(ses.path.as_deref(), Some(target.as_path()));
        assert!(ses.file.as_ref().unwrap().chunks.contains(&unknown));

        let mut unsupported = bytes.clone();
        unsupported[9] = 1;
        std::fs::write(&corrupt, unsupported).unwrap();
        let error = open_headless(&mut ses, &corrupt).unwrap_err();
        assert!(error.contains("unsupported project format 0x100"), "{error}");
        assert_eq!(ses.path.as_deref(), Some(target.as_path()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

