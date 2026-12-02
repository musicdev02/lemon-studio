// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Active programs for VST2 plug-ins that save parameters without a chunk. The FL wrapper keeps its usual parameter
//! list. Lemon projects store the program separately and supply it before the list when reopening the plug-in.

use std::borrow::Cow;
use std::collections::BTreeMap;

use os_flp::{lemon, Event, FlpFile, Value};
use os_model::{PluginRef, Project};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Owner {
    Channel(u32),
    Slot(u32),
}

#[derive(Default)]
pub(crate) struct Programs {
    entries: BTreeMap<Owner, (u32, i32)>,
    had_event: bool,
    unknown: bool,
}

impl Programs {
    pub(crate) fn read(file: Option<&FlpFile>) -> Self {
        let Some(data) = file.and_then(|f| lemon::data(f, lemon::VST2_PROGRAMS)) else { return Self::default() };
        let mut programs = Self { had_event: true, ..Self::default() };
        // Version, count, then owner type (0 channel / 1 slot), stable ID, class ID, program.
        let [1, a, b, c, d, rest @ ..] = data.as_slice() else {
            programs.unknown = true;
            return programs;
        };
        let count = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
        let records = rest.chunks_exact(13);
        if !records.remainder().is_empty() || records.len() != count {
            programs.unknown = true;
            return programs;
        }
        for record in records {
            let id = u32::from_le_bytes(record[1..5].try_into().unwrap());
            let class = u32::from_le_bytes(record[5..9].try_into().unwrap());
            let program = i32::from_le_bytes(record[9..13].try_into().unwrap());
            let owner = match record[0] {
                0 => Owner::Channel(id),
                1 => Owner::Slot(id),
                _ => continue,
            };
            if id != 0 && program >= 0 {
                programs.entries.insert(owner, (class, program));
            }
        }
        programs
    }

    #[cfg_attr(not(feature = "vst2"), allow(unused_variables))]
    pub(crate) fn capture(&mut self, owner: Owner, desc: &os_host::Descriptor, state: &[u8]) {
        self.entries.remove(&owner);
        #[cfg(feature = "vst2")]
        if !self.unknown
            && !matches!(owner, Owner::Channel(0) | Owner::Slot(0))
            && desc.format == os_host::Format::Vst2
            && let Ok(class) = u32::from_str_radix(&desc.id, 16)
            && let Some((program, _)) = os_vst2::state::Saved::program_snapshot(state)
            && program >= 0
        {
            self.entries.insert(owner, (class, program));
        }
    }

    pub(crate) fn retain_for(&mut self, project: &Project) {
        self.entries.retain(|owner, (class, _)| {
            let wrapper = match *owner {
                Owner::Channel(id) => project.channels.iter().find(|c| c.id.0 == id).and_then(crate::project_plugins::wrapped_channel),
                Owner::Slot(id) => project.mixer.iter().flat_map(|t| t.slots.iter().flatten()).find(|s| s.id.0 == id)
                    .and_then(crate::project_plugins::wrapped_slot),
            };
            wrapper.as_ref().and_then(class_of) == Some(*class)
        });
    }

    pub(crate) fn has_programs(&self) -> bool {
        !self.entries.is_empty()
    }

    pub(crate) fn event(&self) -> Option<Event> {
        if self.unknown || (!self.had_event && self.entries.is_empty()) {
            return None;
        }
        let mut payload = vec![1];
        payload.extend((self.entries.len() as u32).to_le_bytes());
        for (owner, (class, program)) in &self.entries {
            let (kind, id) = match *owner {
                Owner::Channel(id) => (0, id),
                Owner::Slot(id) => (1, id),
            };
            payload.push(kind);
            payload.extend(id.to_le_bytes());
            payload.extend(class.to_le_bytes());
            payload.extend(program.to_le_bytes());
        }
        Some(Event::new(lemon::VST2_PROGRAMS, Value::var(payload)))
    }

    #[cfg_attr(not(feature = "vst2"), allow(unused_variables))]
    pub(crate) fn startup<'a>(&self, owner: Owner, plugin: &'a PluginRef, actual: &os_host::Descriptor) -> Cow<'a, [u8]> {
        #[cfg(feature = "vst2")]
        if let Some(&(class, program)) = self.entries.get(&owner)
            && class_of(plugin) == Some(class)
            && actual.format == os_host::Format::Vst2
            && u32::from_str_radix(&actual.id, 16).ok() == Some(class)
            && let Some(os_vst2::state::Saved::Params { program: None, values }) = os_vst2::state::Saved::parse(&plugin.state, false)
        {
            return Cow::Owned(os_vst2::state::Saved::Params { program: Some(program), values }.to_lemon_bytes());
        }
        Cow::Borrowed(&plugin.state)
    }
}

fn class_of(plugin: &PluginRef) -> Option<u32> {
    plugin.format.eq_ignore_ascii_case("vst2").then(|| u32::from_str_radix(&plugin.id, 16).ok()).flatten()
}

#[cfg_attr(not(feature = "vst2"), allow(unused_variables))]
pub(crate) fn fl_state(format: os_host::Format, state: Vec<u8>) -> Vec<u8> {
    #[cfg(feature = "vst2")]
    if format == os_host::Format::Vst2 && let Some((_, program)) = os_vst2::state::Saved::program_snapshot(&state) {
        return program.to_bytes();
    }
    state
}

#[cfg(all(test, feature = "vst2"))]
mod tests {
    use super::*;
    use crate::plugins::Available;
    use crate::project_io;
    use crate::session::Session;
    use crate::settings_file::SettingsStore;
    use std::path::{Path, PathBuf};

    #[test]
    fn native_vst2_program_survives_save_reopen_and_an_unavailable_plugin_copy() {
        let Some(binary) = std::env::var_os("OS_VST2_ACTIVE_PROGRAM_FIXTURE") else { return };
        let library = crate::plugins::load_file(Path::new(&binary), os_host::Format::Vst2).unwrap();
        let desc = library.plugins()[0].clone();
        let session = |project, installed| {
            let mut session = Session::new(project, crate::transport::Transport::new(None), SettingsStore::memory());
            session.plugins.set_rate(48_000);
            session.plugins.available = if installed { vec![Available { lib: library.clone(), desc: desc.clone() }] } else { Vec::new() };
            session
        };
        let render = |session: &Session, program_change: bool| {
            let mut plugin = session.plugins.hosted[&0].plugin.lock().unwrap();
            if program_change { plugin.midi(0, [0xc0, 2, 0]); }
            plugin.note_on(1, 62, 1.0);
            let (mut left, mut right) = ([0.0; 32], [0.0; 32]);
            plugin.process(48_000, &mut left, &mut right);
            assert_eq!(left, right);
            left[1]
        };
        let root = tempfile::tempdir().unwrap();
        let native = root.path().join("Programs.lemon");
        let stock = root.path().join("Programs.flp");
        let mut model = crate::projects::test_project();
        let channel = &mut model.channels[0];
        channel.kind = os_model::ChannelKind::Plugin;
        channel.sample_path = None;
        channel.plugin = Some(desc.name.clone());
        let mut running = session(model, true);
        running.plugins.create(0, 0).unwrap();
        assert_eq!(render(&running, true), 0.75);

        let (saved, status) = project_io::save(&mut running, &native);
        assert!(saved.is_ok(), "{status}");
        project_io::copy(&mut running, &stock).unwrap();
        let (file, saved, _) = project_io::read(&native).unwrap();
        let (stock_file, stock_saved, _) = project_io::read(&stock).unwrap();
        let wrapper = |project: &Project| crate::project_plugins::wrapped_channel(&project.channels[0]).unwrap().state;
        let ordinary = os_vst2::state::Saved::Params { program: None, values: vec![0.5] }.to_bytes();
        assert_eq!(wrapper(&saved), ordinary);
        assert_eq!(wrapper(&stock_saved), ordinary);
        assert!(lemon::data(&stock_file, lemon::VST2_PROGRAMS).is_none());
        let metadata = lemon::data(&file, lemon::VST2_PROGRAMS).unwrap();
        assert_eq!(&metadata[..6], &[1, 1, 0, 0, 0, 0], "layout, count, and channel owner tag");
        let saved_plugin = crate::project_plugins::wrapped_channel(&saved.channels[0]).unwrap();
        let different_class = os_host::Descriptor { id: "87654321".into(), ..desc.clone() };
        let owner = Owner::Channel(running.project.channels[0].id.0);
        assert!(matches!(Programs::read(Some(&file)).startup(owner, &saved_plugin, &different_class), Cow::Borrowed(_)));

        let reopen = |path: &PathBuf| {
            let mut reopened = session(Project::default(), true);
            project_io::open_headless(&mut reopened, path).unwrap();
            crate::project_plugins::sync_wrapped(&mut reopened);
            render(&reopened, false)
        };
        let native_gain = reopen(&native);
        let stock_gain = reopen(&stock);
        eprintln!("VST2 program audio after native reopen {native_gain}, stock wrapper reopen {stock_gain}");
        assert_eq!((native_gain, stock_gain), (0.75, 0.5));

        let mut unavailable = session(Project::default(), false);
        project_io::open_headless(&mut unavailable, &native).unwrap();
        crate::project_plugins::sync_wrapped(&mut unavailable);
        let copy = root.path().join("Offline copy.lemon");
        project_io::copy(&mut unavailable, &copy).unwrap();
        let (copied, _, _) = project_io::read(&copy).unwrap();
        assert_eq!(lemon::data(&copied, lemon::VST2_PROGRAMS).as_deref(), Some(metadata.as_slice()));
        assert_eq!(reopen(&copy), 0.75);

        for (case, index) in [("wrong-owner", 5), ("wrong-class", 10)] {
            let mut changed = metadata.clone();
            changed[index] ^= 1;
            let mut rewritten = file.clone();
            lemon::to_lemon(&mut rewritten, &[Event::new(lemon::VST2_PROGRAMS, Value::var(changed))]).unwrap();
            let path = root.path().join(format!("{case}.lemon"));
            std::fs::write(&path, rewritten.to_bytes().unwrap()).unwrap();
            assert_eq!(reopen(&path), 0.5);
        }
    }
}
