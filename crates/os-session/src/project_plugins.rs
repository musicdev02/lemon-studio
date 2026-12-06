// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// Copyright (C) 2026 thacer13
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Hosted plugins in project files: what a save writes for plugin channels and mixer slots played by third-party
//! plugins (CLAP, VST3, VST2), and which plugin an opened project's wrapped channels and slots get.
//!
//! A third-party plugin is stored the way the project format stores every such plugin: as the wrapper plugin, whose
//! state names the plugin (format, class id, name, vendor, file) and holds the plugin's own saved state. Plugins
//! compiled into Lemon Studio keep their own mapping (Lemon Sampler = sampler channels, Lemon Parametric EQ = the
//! file's parametric EQ). Native plugins keep their own state format: a hosted native instance writes its state into
//! its channel or slot as it is, and native plugins that are not hosted keep the bytes the file had.
//!
// spec: flp/events/plugins.md (§4 the wrapper state, §6 what Lemon Studio writes)

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use os_flp::wrapper::{self, WRAPPER};
use os_host::{Descriptor, Format};
use os_model::{Channel, ChannelKind, PluginRef, Project, SlotPlugin};

use crate::plugins::{format_name, fx_of, Available, Plugins};
use crate::vst2_programs::{Owner as ProgramOwner, Programs};

/// A plugin compiled into Lemon Studio (its library is this program).
pub fn is_builtin(d: &Descriptor) -> bool {
    std::env::current_exe().is_ok_and(|exe| exe == d.path)
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    /// Tests: the built-in Lemon plugins stand in for third-party plugins.
    pub static WRAP_BUILTINS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    /// Tests: the "real native plugins instead of Lemon recreations" preference for this thread, without touching the
    /// process environment other tests read.
    pub static NATIVE_FIRST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether an opened project's native plugins are played by the installed plugins even where a built-in Open
/// recreation would take them (the hidden settings toggle; spec: plugins/fruity-abi.md "Opened projects").
pub fn native_first() -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if let Some(v) = NATIVE_FIRST.with(|n| n.get()) {
        return v;
    }
    crate::native::prefer_native()
}

/// Whether a channel or slot holding file id `id` is one a built-in Lemon recreation plays (3x Osc, Sytrus, Ogun, Fruity Slicer, the
/// parametric EQ, Edison, Love Philter, Maximus, FPC, and the effects of `plugins::FL_RECREATIONS`).
pub fn has_recreation(id: &str) -> bool {
    [crate::osc3::FILE_NAME, crate::citrus::FILE_NAME, crate::smith::FILE_NAME, crate::slicer::FILE_NAME, crate::plugins::EQ_FILE_NAME, crate::plugins::EDISON_FILE_NAME, crate::plugins::LOVE_PHILTER_FILE_NAME, crate::plugins::MAXIMUS_FILE_NAME, crate::drums::FILE_NAME, crate::soundfont::FILE_NAME, crate::soundfont::FILE_NAME_64]
        .iter()
        .any(|n| id.eq_ignore_ascii_case(n))
        || crate::plugins::recreation_of(id).is_some()
}

/// Whether a hosted plugin is saved inside the wrapper: CLAP, VST3 and VST2 plugins from plugin files, and the built-in
/// effects that have no file plugin of their own to be saved as (`plugins::LINKED_EFFECTS`).
pub fn is_wrapped(d: &Descriptor) -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if WRAP_BUILTINS.with(|w| w.get()) {
        return matches!(d.format, Format::Clap | Format::Vst3 | Format::Vst2);
    }
    matches!(d.format, Format::Clap | Format::Vst3 | Format::Vst2) && (!is_builtin(d) || crate::plugins::LINKED_EFFECTS.contains(&d.name.as_str()))
}

/// The project-file identity of a hosted plugin with its saved state. A built-in effect with no file plugin of its own
/// (`plugins::LINKED_EFFECTS`) names its CLAP bundle in the per-user CLAP folder, where `bundle-plugins --install` puts
/// it: the wrapper takes the format from the file's extension, and another host can find the bundle there.
pub fn plugin_ref(d: &Descriptor, state: Vec<u8>) -> PluginRef {
    let path = if is_builtin(d) && crate::plugins::LINKED_EFFECTS.contains(&d.name.as_str()) {
        let file = format!("{}.clap", d.name);
        os_clap::standard_dirs().into_iter().next().map_or_else(|| file.clone().into(), |dir| dir.join(&file))
    } else {
        d.path.clone()
    };
    PluginRef {
        format: d.format.as_str().into(),
        // A CLAP id has no place in the wrapper state (spec §4): such plugins are found by file and name.
        id: if matches!(d.format, Format::Vst3 | Format::Vst2) { d.id.clone() } else { String::new() },
        name: d.name.clone(),
        vendor: d.vendor.clone(),
        path: path.to_string_lossy().into_owned(),
        state: crate::vst2_programs::fl_state(d.format, state),
    }
}

/// Writes every hosted third-party plugin into `proj` (the copy a save writes): its channel or slot becomes a wrapped
/// plugin holding the plugin's identity and current state. A channel or slot the file already held as a wrapped
/// plugin keeps the wrapper records Lemon Studio does not edit. A copy in another format that stands in for the plugin
/// the file names, and that the user has not edited, leaves the file's wrapper as it is ([`untouched_stand_in`]).
pub fn store_hosted(proj: &mut Project, plugins: &Plugins) {
    let _ = store_hosted_for_save(proj, plugins, &mut Programs::default());
}

/// As [`store_hosted`], with the names of plugins whose previous state had to be kept.
pub(crate) fn store_hosted_for_save(proj: &mut Project, plugins: &Plugins, programs: &mut Programs) -> Option<String> {
    // Containers keep their effects' states in their own slot state.
    crate::container::store_members(proj, plugins);
    let mut unavailable = Vec::new();
    for key in plugins.hosted.range(..crate::plugins::MEMBER_KEY).map(|(&k, _)| k).collect::<Vec<_>>() {
        let Some(d) = plugins.descriptor(key) else { continue };
        if d.format == Format::Native {
            // The plugin's own state stream is what the file stores for it (spec §1, event 213). An instance that
            // did not give the file's state back byte for byte leaves the file's bytes alone (`sync_native`).
            if plugins.hosted.get(&key).is_some_and(|h| h.keep_file_state) {
                continue;
            }
            if let Some(state) = plugins.state(key) {
                store_native(proj, key, state);
            }
            continue;
        }
        if !is_wrapped(&d) || plays_fl_slot(proj, key, &d) {
            continue;
        }
        if untouched_stand_in(proj, plugins, key, &d) {
            continue;
        }
        let current = plugins.state(key);
        let encode = |owner, base: Option<&[u8]>| {
            if let (None, Some(raw)) = (&current, base) {
                // Keep the whole wrapper, including the identity the preserved state belongs to.
                if wrapper::Records::parse(raw).is_some_and(|r| r.get(wrapper::rec::STATE).is_some_and(|s| !s.is_empty())) {
                    unavailable.push(d.name);
                }
                return None;
            }
            let state = current.unwrap_or_default();
            programs.capture(owner, &d, &state);
            Some(wrapper::encode(base, &plugin_ref(&d, state)))
        };
        match fx_of(key) {
            None => {
                let Some(ch) = proj.channels.get_mut(key).filter(|c| c.kind == ChannelKind::Plugin) else { continue };
                let base = ch.plugin_state.as_deref().filter(|_| ch.plugin.as_deref() == Some(WRAPPER));
                if let Some(state) = encode(ProgramOwner::Channel(ch.id.0), base) {
                    ch.plugin_state = Some(state);
                    ch.plugin = Some(WRAPPER.into());
                }
            }
            Some((t, k)) => {
                let Some(slot) = proj.mixer.iter_mut().find(|m| m.index == t).and_then(|m| m.slots[usize::from(k)].as_mut()) else { continue };
                let base = (slot.name == WRAPPER).then_some(slot.state.as_slice());
                if let Some(state) = encode(ProgramOwner::Slot(slot.id.0), base) {
                    slot.state = state;
                    slot.name = WRAPPER.into();
                }
            }
        }
    }
    (!unavailable.is_empty()).then(|| name_list(unavailable, 6))
}

/// Whether the built-in effect `d` hosted under `key` plays a slot that `proj` stores as the FL effect it recreates
/// (`plugins::FL_RECREATIONS`): the slot stays that effect, with the state `App::store_builtin_states` gave it.
fn plays_fl_slot(proj: &Project, key: usize, d: &Descriptor) -> bool {
    let Some((t, k)) = fx_of(key) else { return false };
    let slot = proj.mixer.iter().find(|m| m.index == t).and_then(|m| m.slots[usize::from(k)].as_ref());
    is_builtin(d) && slot.and_then(|s| crate::plugins::recreation_of(&s.name)) == Some(d.name.as_str())
}

/// Whether the instance under `key` (descriptor `d`) is a copy in another format standing in for the wrapped plugin its
/// channel or slot names in `proj`, not edited by the user (`Hosted::stand_in`). Its save would replace the named plugin
/// and its saved settings with the copy, so the wrapper keeps the file's bytes. Playback and automation clips moving the
/// copy's parameters do not count. Once the user edits it (in its window, with the parameter menu, by loading a preset),
/// or once a save has written it (the channel or slot then names the copy itself), it is saved as what is hosted.
fn untouched_stand_in(proj: &Project, plugins: &Plugins, key: usize, d: &Descriptor) -> bool {
    if !plugins.hosted.get(&key).is_some_and(|h| h.stand_in) {
        return false;
    }
    let named = match fx_of(key) {
        None => proj.channels.get(key).and_then(wrapped_channel),
        Some((t, k)) => proj.mixer.iter().find(|m| m.index == t).and_then(|m| m.slots[usize::from(k)].as_ref()).and_then(wrapped_slot),
    };
    named.is_some_and(|r| switched_format(d, &r).is_some())
}

/// The file id (event 201) of the plugin channel or filled mixer slot under hosting key `key`.
pub fn id_of_key(project: &Project, key: usize) -> Option<String> {
    match fx_of(key) {
        None => project.channels.get(key).filter(|c| c.kind == ChannelKind::Plugin).and_then(|c| c.plugin.clone()),
        Some((t, k)) => project.mixer.iter().find(|m| m.index == t)?.slots[usize::from(k)].as_ref().map(|s| s.name.clone()),
    }
}

/// A hosted native plugin's state into its channel (a plugin channel) or mixer slot.
/// `store_native` on the session's project.
pub fn store_native_in(s: &mut crate::session::Session, key: usize, state: Vec<u8>) {
    store_native(s.project.get_mut(), key, state);
}

pub fn store_native(proj: &mut Project, key: usize, state: Vec<u8>) {
    match fx_of(key) {
        None => {
            if let Some(ch) = proj.channels.get_mut(key).filter(|c| c.kind == ChannelKind::Plugin) {
                ch.plugin_state = Some(state);
            }
        }
        Some((t, k)) => {
            if let Some(slot) = proj.mixer.iter_mut().find(|m| m.index == t).and_then(|m| m.slots[usize::from(k)].as_mut()) {
                slot.state = state;
            }
        }
    }
}

/// After a save: the model takes the plugin names and states the file now holds (from the saved copy `saved`).
pub fn adopt_saved(model: &mut Project, saved: &Project) {
    for (c, s) in model.channels.iter_mut().zip(&saved.channels) {
        c.plugin.clone_from(&s.plugin);
        c.plugin_state.clone_from(&s.plugin_state);
    }
    for (m, s) in model.mixer.iter_mut().zip(&saved.mixer) {
        m.slots.clone_from(&s.slots);
    }
}

/// The wrapped plugin a channel holds (`None` for other channels).
pub fn wrapped_channel(ch: &Channel) -> Option<PluginRef> {
    if ch.kind != ChannelKind::Plugin || ch.plugin.as_deref() != Some(WRAPPER) {
        return None;
    }
    wrapper::decode(ch.plugin_state.as_deref()?)
}

/// The wrapped plugin a mixer slot holds.
pub fn wrapped_slot(s: &SlotPlugin) -> Option<PluginRef> {
    (s.name == WRAPPER).then(|| wrapper::decode(&s.state)).flatten()
}

/// Whether the slot can select a separate Mixer cable for its main stereo input.
pub fn slot_has_main_input(project: &Project, plugins: &Plugins, track: u16, slot: u8) -> bool {
    let key = crate::plugins::fx_key(track, slot);
    slot_has_wrapped_inputs(project, plugins, track, slot)
        && plugins.hosted.get(&key).and_then(|h| h.plugin.lock().ok()).is_none_or(|p| p.has_main_input())
}

fn slot_has_wrapped_inputs(project: &Project, plugins: &Plugins, track: u16, slot: u8) -> bool {
    let Some(s) = project.mixer.iter().find(|m| m.index == track).and_then(|m| m.slots.get(usize::from(slot))?.as_ref()) else { return false };
    if s.name == crate::container::CONTAINER {
        return crate::container::version(&s.state).is_some();
    }
    if s.name == WRAPPER {
        return wrapper::Records::parse(&s.state).is_some();
    }
    let key = crate::plugins::fx_key(track, slot);
    plugins.descriptor(key).is_some_and(|d| is_wrapped(&d) && !plays_fl_slot(project, key, &d))
}

/// Sets the main input used for effect processing. Port zero takes the effect track's own audio.
pub fn set_slot_main_input(proj: &mut Project, plugins: &Plugins, track: u16, slot: u8, port: usize) -> bool {
    slot_has_main_input(proj, plugins, track, slot) && set_slot_port(proj, plugins, track, slot, 0, port)
}

/// Sets the sidechain port (the first auxiliary input bus) of the hosted plugin in mixer slot `slot` of track `track`:
/// the number of the track's input it listens to, 0 for none. A slot that does not hold a wrapped plugin yet becomes
/// one, as a save makes it. `false` when the slot holds no wrapped plugin (spec: audio/sidechain.md "Hosted plugins'
/// input buses").
pub fn set_slot_sidechain(proj: &mut Project, plugins: &Plugins, track: u16, slot: u8, port: usize) -> bool {
    set_slot_port(proj, plugins, track, slot, 1, port)
}

/// Sets an existing higher auxiliary bus of a hosted effect; zero disconnects it.
pub fn set_slot_aux_input(proj: &mut Project, plugins: &Plugins, track: u16, slot: u8, bus: usize, port: usize) -> bool {
    if !(2..=os_engine::MAX_HOSTED_AUX_INPUTS).contains(&bus) || !slot_has_wrapped_inputs(proj, plugins, track, slot) {
        return false;
    }
    let key = crate::plugins::fx_key(track, slot);
    if port != 0 && !plugins.extra_input_names(key).get(bus - 1).is_some_and(Option::is_some) {
        return false;
    }
    set_slot_port(proj, plugins, track, slot, bus, port)
}

fn set_slot_port(proj: &mut Project, plugins: &Plugins, track: u16, slot: u8, bus: usize, port: usize) -> bool {
    if slot != crate::container::CHANNEL && crate::container::state_in(proj, track, slot).is_some() {
        return crate::container::set_mixer_input(proj, track, slot, bus, port).is_some();
    }
    let key = crate::plugins::fx_key(track, slot);
    let Some(s) = proj.mixer.iter_mut().find(|m| m.index == track).and_then(|m| m.slots.get_mut(usize::from(slot))?.as_mut()) else {
        return false;
    };
    if s.name != WRAPPER {
        let Some(d) = plugins.descriptor(key).filter(is_wrapped) else { return false };
        s.state = wrapper::encode(None, &plugin_ref(&d, plugins.state(key).unwrap_or_default()));
        s.name = WRAPPER.into();
    }
    let Some(state) = wrapper::set_input_port(&s.state, bus, i32::try_from(port).unwrap_or(0)) else { return false };
    s.state = state;
    true
}

/// Sets where the extra outputs of the plugin on channel row `row` play: each `(k, port)` puts extra output `k` (0: the
/// plugin's second output) `port` tracks after the channel's own, 0 for none. A channel not yet saved as a wrapper
/// becomes one, as a slot does for its sidechain input. `false`: the channel hosts no such plugin (spec:
/// audio/multi-output.md).
pub fn set_channel_outputs(proj: &mut Project, plugins: &Plugins, row: usize, ports: &[(usize, usize)]) -> bool {
    let Some(ch) = proj.channels.get_mut(row).filter(|c| c.kind == ChannelKind::Plugin) else { return false };
    if ch.plugin.as_deref() != Some(WRAPPER) {
        let Some(d) = plugins.descriptor(row).filter(is_wrapped) else { return false };
        ch.plugin_state = Some(wrapper::encode(None, &plugin_ref(&d, plugins.state(row).unwrap_or_default())));
        ch.plugin = Some(WRAPPER.into());
    }
    let Some(state) = ch.plugin_state.as_deref() else { return false };
    let mut all = wrapper::output_ports(state);
    for &(k, port) in ports {
        if all.len() < k + 2 {
            all.resize(k + 2, 0);
        }
        all[k + 1] = i32::try_from(port).unwrap_or(0);
    }
    let Some(state) = wrapper::set_output_ports(state, &all) else { return false };
    ch.plugin_state = Some(state);
    true
}

/// A hosted generator can listen on a project's virtual MIDI port.
pub fn channel_accepts_midi_port(proj: &Project, plugins: &Plugins, row: usize) -> bool {
    proj.channels.get(row).is_some_and(|ch| ch.kind == ChannelKind::Plugin
        && (ch.plugin.as_deref() == Some(WRAPPER) || plugins.descriptor(row).is_some_and(|d| is_wrapped(&d))))
}

pub fn set_channel_midi_input(proj: &mut Project, plugins: &Plugins, row: usize, port: Option<u8>) -> bool {
    if !channel_accepts_midi_port(proj, plugins, row) {
        return false;
    }
    let ch = &mut proj.channels[row];
    if ch.misc.midi_input == port {
        return true;
    }
    let base = if ch.plugin.as_deref() == Some(WRAPPER) {
        ch.plugin_state.clone()
    } else {
        plugins.descriptor(row).map(|d| wrapper::encode(None, &plugin_ref(&d, plugins.state(row).unwrap_or_default())))
    };
    let Some(bytes) = base.as_deref().and_then(|raw| wrapper::set_midi_input(raw, port)) else { return false };
    (ch.plugin, ch.plugin_state, ch.misc.midi_input) = (Some(WRAPPER.into()), Some(bytes), port);
    true
}

fn same_file(a: &std::path::Path, b: &str) -> bool {
    let b = b.rsplit(['\\', '/']).next().unwrap_or(b);
    a.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(b))
}

/// The plugin of `list` a wrapped plugin names. A stored VST3 class ID identifies the class, including when the
/// plug-in's file or display name has changed. A VST2 FourCC identifies same-format matches, with the existing
/// default-state stand-ins in other formats still available. Wrappers without an ID use their file and name.
pub fn find(list: &[Available], r: &PluginRef) -> Option<usize> {
    let format = Format::parse(&r.format);
    let same_class = |d: &Descriptor| !r.id.is_empty() && Some(d.format) == format && crate::plugins::same_uid(&d.id, &r.id);
    if format == Some(Format::Vst3) && !r.id.is_empty() {
        return list.iter().position(|available| same_class(&available.desc));
    }
    let tests: [&dyn Fn(&Descriptor) -> bool; 4] = [
        &same_class,
        &|d| !r.path.is_empty() && same_file(&d.path, &r.path) && d.name == r.name,
        &|d| Some(d.format) == format && d.name == r.name,
        &|d| d.name == r.name,
    ];
    let stored_vst2_id = format == Some(Format::Vst2) && !r.id.is_empty();
    tests.iter().find_map(|t| list.iter().position(|a| {
        let d = &a.desc;
        (!stored_vst2_id || d.format != Format::Vst2 || same_class(d)) && t(d)
    }))
}

/// When `d`, found for wrapped plugin `r`, is its copy in another format: what the hint bar says about it ("Kars (VST2
/// as CLAP)"). The saved state is the other format's, which a copy may take without reading it the same way, so the
/// copy starts from its defaults instead. An ID-less wrapper can use the format of the file it names (spec:
/// flp/events/plugins.md §4).
pub fn switched_format(d: &Descriptor, r: &PluginRef) -> Option<String> {
    let saved = Format::parse(&r.format)?;
    let same = saved == d.format || (r.id.is_empty() && !r.path.is_empty() && same_file(&d.path, &r.path));
    (!same).then(|| format!("{} ({} as {})", r.name, format_name(saved), format_name(d.format)))
}

/// The native plugin of `list` that a project names by its file id (event 201 = the plugin's folder name, which is
/// also the native descriptor's id; spec: plugins/fruity-abi.md "Opened projects"). Case does not count: files
/// store ids such as `Fruity slicer` for the `Fruity Slicer` folder.
pub fn find_native(list: &[Available], file_id: &str) -> Option<usize> {
    list.iter().position(|a| a.desc.format == Format::Native && a.desc.id.eq_ignore_ascii_case(file_id))
}

/// A hint-bar list of plugin names: sorted, each once, at most `max` named.
fn name_list(mut names: Vec<String>, max: usize) -> String {
    names.sort();
    names.dedup();
    let more = names.len().saturating_sub(max);
    let mut s = names.iter().take(max).cloned().collect::<Vec<_>>().join(", ");
    if more > 0 {
        s.push_str(&format!(" and {more} more"));
    }
    s
}

/// What a channel's plugin is called on screen: a wrapped plugin's own name, else the plugin name.
pub fn plugin_title(ch: &Channel) -> Option<String> {
    wrapped_channel(ch).map(|r| r.name).filter(|n| !n.is_empty()).or_else(|| ch.plugin.as_deref().map(|n| crate::osc3::label(n).to_string()))
}

/// What a mixer slot shows: a wrapped plugin's own name, else the slot's label (spec: ui/mixer.md §7).
pub fn slot_title(s: &SlotPlugin) -> String {
    match wrapped_slot(s).map(|r| r.name).filter(|n| !n.is_empty()) {
        Some(n) => n,
        None => crate::plugins::slot_label(&s.name).to_string(),
    }
}

/// Lists unavailable FL plugins after the regular hosts have started. The experimental native host
/// reports recognized native plugin IDs itself when it is enabled.
pub(crate) fn report_unavailable(ses: &mut crate::session::Session, native_host: bool) {
    let mut names = Vec::new();
    for (row, ch) in ses.project.channels.iter().enumerate() {
        let Some(name) = ch.plugin.as_deref().filter(|n| !n.is_empty() && ch.kind == ChannelKind::Plugin) else { continue };
        if ses.hosted_rows.contains(&row) || ses.plugins.wrap_failed.contains(&row)
            || crate::lemon_midi_out::is_midi_out(ch) || crate::container::is_container_channel(ch)
        {
            continue;
        }
        if name == WRAPPER || !native_host {
            names.push(name.to_string());
        }
    }
    for m in &ses.project.mixer {
        for (k, s) in m.slots.iter().enumerate() {
            let Some(s) = s else { continue };
            let key = crate::plugins::fx_key(m.index, k as u8);
            if s.name.is_empty() || s.name == crate::container::CONTAINER
                || ses.plugins.hosted.contains_key(&key) || ses.plugins.wrap_failed.contains(&key)
            {
                continue;
            }
            let missing = if s.name == WRAPPER {
                true
            } else {
                !native_host && os_engine::effects::from_slot(&s.name, &s.state, 44_100).is_none()
            };
            if missing {
                names.push(s.name.clone());
            }
        }
    }
    ses.plugins.add_not_found(&names);
}

fn wrapped_label(r: &PluginRef) -> &str {
    if !r.name.trim().is_empty() {
        return &r.name;
    }
    r.path.rsplit(['/', '\\']).find(|n| !n.trim().is_empty()).unwrap_or(WRAPPER)
}

fn unavailable_wrapped(list: &[Available], r: &PluginRef) -> String {
    let name = wrapped_label(r);
    match Format::parse(&r.format) {
        Some(Format::Vst3) if !r.id.is_empty() => format!("{name} (VST3 class {} unavailable)", r.id),
        Some(Format::Vst2) if !r.id.is_empty() && list.iter().any(|entry| entry.desc.format == Format::Vst2 && entry.desc.name == r.name) => {
            format!("{name} (VST2 ID {} unavailable)", r.id)
        }
        _ => name.to_string(),
    }
}

/// `App::host_native` in the session; `scanning`: a plugin scan is running.
pub fn host_native(ses: &mut crate::session::Session, scanning: bool) {
    use crate::plugins::fx_key;
    let pending = ses.pending_plugin.map(|(r, _)| r);
    let mut added = (false, false);
    let (mut hosted, mut kept, mut missing, mut failed) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let rows: Vec<(usize, String, Option<Vec<u8>>)> = (0..ses.project.channels.len())
        .filter(|&r| !ses.hosted_rows.contains(&r) && !ses.plugins.wrap_failed.contains(&r) && !ses.plugins.native_failed.contains(&r) && Some(r) != pending)
        .filter_map(|r| {
            let ch = &ses.project.channels[r];
            // Lemon MIDI Out plays MIDI Out channels (`lemon_midi_out`), a container's chain a container's
            // (`container`).
            if crate::lemon_midi_out::is_midi_out(ch) || crate::container::is_container_channel(ch) {
                return None;
            }
            let name = ch.plugin.as_deref().filter(|n| ch.kind == ChannelKind::Plugin && !n.is_empty() && *n != WRAPPER)?;
            Some((r, name.to_string(), ch.plugin_state.clone()))
        })
        .collect();
    for (row, name, state) in rows {
        if ses.plugins.past_deadline() {
            break;
        }
        let Some(i) = find_native(&ses.plugins.available, &name) else {
            if !scanning {
                ses.plugins.native_failed.push(row);
                missing.push(name);
            }
            continue;
        };
        if !ses.plugins.instrument_ready(i) {
            continue;
        }
        match ses.plugins.create_with(row, i, state.as_deref().filter(|s| !s.is_empty())) {
            Ok(_) => {
                ses.hosted_rows.push(row);
                added.0 = true;
                if !native_round_trips(ses, row, state.as_deref()) {
                    kept.push(name.clone());
                }
                hosted.push(name);
            }
            Err(e) => {
                ses.plugins.native_failed.push(row);
                failed.push(format!("{name} ({e})"));
            }
        }
    }
    let slots: Vec<(u16, u8, String, Vec<u8>)> = ses.project
        .mixer
        .iter()
        .flat_map(|m| m.slots.iter().enumerate().filter_map(move |(k, s)| s.as_ref().map(|s| (m.index, k as u8, s))))
        // Before the states are copied: this runs every tick, and an Edison slot's can be tens of megabytes.
        .filter(|&(t, k, s)| {
            let key = fx_key(t, k);
            !s.name.is_empty() && s.name != WRAPPER && s.name != crate::container::CONTAINER && !ses.plugins.hosted.contains_key(&key) && !ses.plugins.native_failed.contains(&key)
        })
        .map(|(t, k, s)| (t, k, s.name.clone(), s.state.clone()))
        .collect();
    for (t, k, name, state) in slots {
        if ses.plugins.past_deadline() {
            break;
        }
        let key = fx_key(t, k);
        let Some(i) = find_native(&ses.plugins.effects, &name) else {
            if !scanning {
                ses.plugins.native_failed.push(key);
                missing.push(name);
            }
            continue;
        };
        if !ses.plugins.effect_ready(i) {
            continue;
        }
        match ses.plugins.create_effect(t, k, i, (!state.is_empty()).then_some(state.as_slice())) {
            Ok(_) => {
                added.1 = true;
                if !native_round_trips(ses, key, Some(&state)) {
                    kept.push(name.clone());
                }
                hosted.push(name);
            }
            Err(e) => {
                ses.plugins.native_failed.push(key);
                failed.push(format!("{name} ({e})"));
            }
        }
    }
    if added.0 {
        ses.transport.set_instruments(ses.plugins.instruments());
    }
    if added.1 {
        ses.transport.set_effects(ses.plugins.effects());
    }
    let mut parts = Vec::new();
    if !hosted.is_empty() {
        parts.push(format!("Hosted {} of the project's native plugins: {}", hosted.len(), name_list(hosted, 6)));
    }
    if !kept.is_empty() {
        parts.push(format!("saving keeps the file's settings for {}", name_list(kept, 6)));
    }
    ses.plugins.add_not_found(&missing);
    ses.plugins.add_not_found(&failed);
    if !missing.is_empty() {
        parts.push(format!("native plugins not installed (kept in the project): {}", name_list(missing, 6)));
    }
    if !failed.is_empty() {
        parts.push(format!("native plugins that did not start (kept in the project): {}", name_list(failed, 4)));
    }
    if !parts.is_empty() {
        ses.touched.views.push(crate::session::View::Message(parts.join("; ")));
        ses.dirty = true;
        ses.touched.repaint = true;
    }
}

/// Hosts the wrapped plugins of an opened project (spec: flp/events/plugins.md §4): each wrapped channel and slot
/// whose plugin is found starts from the state the file holds, or from its defaults when only a copy in another
/// format is found (the hint bar names those; a save keeps the file's wrapper for them until they are changed,
/// `Hosted::stand_in`). A plugin that is not found keeps its saved data (written back unchanged) and is not looked
/// for again.
pub fn sync_wrapped(ses: &mut crate::session::Session) {
    use crate::plugins::fx_key;
    let mut added = (false, false);
    let (mut missing, mut switched) = (Vec::new(), Vec::new());
    let programs = std::cell::OnceCell::new();
    let file = ses.file.as_ref();
    for row in 0..ses.project.channels.len() {
        if ses.hosted_rows.contains(&row) || ses.plugins.wrap_failed.contains(&row) {
            continue;
        }
        let Some(r) = wrapped_channel(&ses.project.channels[row]) else { continue };
        if ses.plugins.past_deadline() {
            break;
        }
        let made = find(&ses.plugins.available, &r).map(|i| {
            let descriptor = &ses.plugins.available[i].desc;
            let other = switched_format(descriptor, &r);
            let owner = ProgramOwner::Channel(ses.project.channels[row].id.0);
            let state = other.is_none().then(|| programs.get_or_init(|| Programs::read(file)).startup(owner, &r, descriptor));
            (other, ses.plugins.create_with(row, i, state.as_deref()))
        });
        match made {
            Some((other, Ok(_))) => {
                ses.hosted_rows.push(row);
                added.0 = true;
                // Glides reach a plugin without note tuning as pitch bend over the wrapper's range.
                if let Some(n) = ses.project.channels[row].plugin_state.as_deref().and_then(wrapper::bend_range) {
                    ses.plugins.set_bend_range(row, n);
                }
                if other.is_some() {
                    ses.plugins.mark_stand_in(row);
                }
                switched.extend(other);
            }
            Some((_, Err(e))) => {
                ses.plugins.wrap_failed.push(row);
                missing.push(format!("{} ({e})", wrapped_label(&r)));
            }
            None => {
                ses.plugins.wrap_failed.push(row);
                missing.push(unavailable_wrapped(&ses.plugins.available, &r));
            }
        }
    }
    let slots: Vec<(u16, u8, ProgramOwner, PluginRef)> = ses.project
        .mixer
        .iter()
        .flat_map(|m| m.slots.iter().enumerate().filter_map(move |(k, s)| Some((m.index, k as u8, s.as_ref()?))))
        // Hosted and failed slots first: decoding a slot copies its whole saved state, and this runs every tick.
        .filter(|&(t, k, _)| !ses.plugins.hosted.contains_key(&fx_key(t, k)) && !ses.plugins.wrap_failed.contains(&fx_key(t, k)))
        .filter_map(|(t, k, s)| Some((t, k, ProgramOwner::Slot(s.id.0), wrapped_slot(s)?)))
        .collect();
    for (t, k, owner, r) in slots {
        if ses.plugins.past_deadline() {
            break;
        }
        let made = find(&ses.plugins.effects, &r).map(|i| {
            let descriptor = &ses.plugins.effects[i].desc;
            let other = switched_format(descriptor, &r);
            let state = other.is_none().then(|| programs.get_or_init(|| Programs::read(file)).startup(owner, &r, descriptor));
            (other, ses.plugins.create_effect(t, k, i, state.as_deref()))
        });
        match made {
            Some((other, Ok(_))) => {
                added.1 = true;
                if other.is_some() {
                    ses.plugins.mark_stand_in(fx_key(t, k));
                }
                switched.extend(other);
            }
            Some((_, Err(e))) => {
                ses.plugins.wrap_failed.push(fx_key(t, k));
                missing.push(format!("{} ({e})", wrapped_label(&r)));
            }
            None => {
                ses.plugins.wrap_failed.push(fx_key(t, k));
                missing.push(unavailable_wrapped(&ses.plugins.effects, &r));
            }
        }
    }
    if added.0 {
        ses.transport.set_instruments(ses.plugins.instruments());
    }
    if added.1 {
        ses.transport.set_effects(ses.plugins.effects());
    }
    let mut parts = Vec::new();
    if !missing.is_empty() {
        ses.plugins.add_not_found(&missing);
        parts.push(format!("Plugins not found (kept in the project): {}", name_list(ses.plugins.not_found.clone(), 6)));
    }
    if !switched.is_empty() {
        let names = name_list(switched, 4);
        parts.push(format!("Played by a copy in another format, from its default settings (saved as the original until edited): {names}"));
    }
    if !parts.is_empty() {
        ses.touched.views.push(crate::session::View::Message(parts.join("; ")));
    }
    if added.0 || added.1 || !missing.is_empty() {
        ses.dirty = true;
        ses.touched.repaint = true;
    }
}

/// Mixer slots that hold the project file's parametric EQ are played and edited by Lemon Parametric EQ, started
/// from the slot's saved state (spec: plugins/lemon-parametric-eq-2.md §8). Without the plugin the engine's own EQ
/// plays them. Edison's slots are opened as Tesla the same way, with their sample, loop, markers and recording
/// settings (spec: plugins/tesla/README.md "Opening Edison slots"), Love Philter's as Pulp Filter and Maximus's as
/// Press with their state (spec: plugins/lemon-pulp-filter.md §6, plugins/lemon-press.md §6), and the FL effects
/// another Lemon effect recreates (`plugins::FL_RECREATIONS`: Reeverb 2, Balance, Chorus, ...) by that effect.
pub fn sync_effects(ses: &mut crate::session::Session) {
    use crate::plugins::{fx_key, EDISON_FILE_NAME, EQ_FILE_NAME, LEMON_EQ, LOVE_PHILTER_FILE_NAME, MAXIMUS_FILE_NAME, PRESS, PULP_FILTER, TESLA};
    // The installed EQ plays these slots instead (`host_native`).
    if crate::project_plugins::native_first() {
        return;
    }
    // Runs every tick: the slots already hosted are passed over before their states are read, as an Edison slot's
    // can hold tens of megabytes of audio.
    let todo: Vec<(u16, u8, String)> = ses.project
        .mixer
        .iter()
        .flat_map(|m| m.slots.iter().enumerate().map(move |(k, s)| (m.index, k as u8, s)))
        .filter(|&(t, k, _)| !ses.plugins.hosted.contains_key(&fx_key(t, k)) && !ses.plugins.fx_failed.contains(&fx_key(t, k)))
        .filter_map(|(t, k, s)| {
            s.as_ref()
                .filter(|s| {
                    [EQ_FILE_NAME, EDISON_FILE_NAME, LOVE_PHILTER_FILE_NAME, MAXIMUS_FILE_NAME].contains(&s.name.as_str())
                        || crate::plugins::recreation_of(&s.name).is_some()
                })
                .map(|s| (t, k, s.name.clone()))
        })
        .collect();
    let mut made = false;
    for (t, k, file) in todo {
        if ses.plugins.past_deadline() {
            break;
        }
        let recreation = crate::plugins::recreation_of(&file);
        let name = match file.as_str() {
            EQ_FILE_NAME => LEMON_EQ,
            LOVE_PHILTER_FILE_NAME => PULP_FILTER,
            MAXIMUS_FILE_NAME => PRESS,
            _ => recreation.unwrap_or(TESLA),
        };
        let Some(index) = ses.plugins.effect_index(name) else { continue };
        let track = ses.project.mixer.iter().find(|m| m.index == t);
        let Some(slot) = track.and_then(|m| m.slots.get(usize::from(k))?.as_ref()) else { continue };
        let fl = slot.state.as_slice();
        let st = if file == EQ_FILE_NAME {
            crate::plugins::eq_state_from_fl(fl)
        } else if file == LOVE_PHILTER_FILE_NAME {
            // Bytes that are not a Love Philter state open Pulp Filter's starting state.
            crate::plugins::pulp_filter_state_from_fl(fl)
        } else if file == MAXIMUS_FILE_NAME {
            // Bytes that are not a Maximus state open Press's starting state.
            crate::plugins::press_state_from_fl(fl)
        } else if recreation == Some(crate::plugins::LEMON_VOCODER) {
            let contour = ses.vocoder_contour.get(&slot.id.0).copied()
                .and_then(os_engine::effects::vocoder::Contour::from_packed).unwrap_or_default();
            Some(lemon_small_fx::vocoder::plugin_state_with_contour(fl, contour))
        } else if let Some(lemon) = recreation {
            // A state shorter than the original's, or of a later version, opens the defaults (spec:
            // plugins/lemon-small-effects.md §5).
            crate::plugins::recreation_state_from_fl(lemon, fl)
        } else {
            // Bytes that are not an Edison state open an empty Tesla.
            tesla::plugin_state_from_edison(fl)
        };
        made = true;
        if let Err(e) = ses.plugins.create_effect(t, k, index, st.as_deref()) {
            ses.plugins.fx_failed.push(fx_key(t, k));
            ses.touched.views.push(crate::session::View::Message(format!("{name}: {e}")));
        }
    }
    if !made {
        return;
    }
    ses.transport.set_effects(ses.plugins.effects());
    ses.dirty = true;
}

/// `App::remap_rows` in the session: the instances follow rows that moved (`m` gives each row's new row), after the
/// notes held from the keyboard ended.
pub fn remap_rows_in(s: &mut crate::session::Session, m: &dyn Fn(usize) -> Option<usize>) {
    s.plugins.remap(m);
    // The rows hosted are the instances' rows.
    s.hosted_rows = s.plugins.hosted.range(..crate::plugins::FX_KEY).map(|(&r, _)| r).collect();
    s.plugins.sampler_failed = s.plugins.sampler_failed.iter().filter_map(|&r| m(r)).collect();
    s.plugins.wrap_failed = s.plugins.wrap_failed.iter().filter_map(|&k| if k >= crate::plugins::FX_KEY { Some(k) } else { m(k) }).collect();
    s.plugins.native_failed = s.plugins.native_failed.iter().filter_map(|&k| if k >= crate::plugins::FX_KEY { Some(k) } else { m(k) }).collect();
    s.transport.set_instruments(s.plugins.instruments());
    s.dirty = true;
}

/// Row `row`'s instance goes, its state kept by its channel's id (`Plugins::keep`): a replaced instrument, whose channel
/// stays.
pub fn drop_row(s: &mut crate::session::Session, row: usize) {
    s.plugins.keep(row);
    s.plugins.drop_key(row);
    s.hosted_rows.retain(|&r| r != row);
    s.plugins.sampler_failed.retain(|&r| r != row);
    s.plugins.native_failed.retain(|&r| r != row);
    s.plugins.wrap_failed.retain(|&r| r != row);
    s.transport.set_instruments(s.plugins.instruments());
}

/// `App::plugin_paste` in the session: row `row` hosts available plugin `index` from saved state `blob`.
pub fn plugin_paste_in(s: &mut crate::session::Session, row: usize, index: usize, blob: &[u8]) {
    if s.plugins.create_with(row, index, Some(blob)).is_ok() {
        if !s.hosted_rows.contains(&row) {
            s.hosted_rows.push(row);
        }
        s.transport.set_instruments(s.plugins.instruments());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_fl_plugins_are_reported_even_without_native_hosting() {
        use crate::{session::Session, settings_file::SettingsStore, transport::Transport};
        let mut p = crate::projects::test_project();
        p.channels[0].kind = ChannelKind::Plugin;
        p.channels[0].plugin = Some("Example FL instrument".into());
        p.channels[0].plugin_state = Some(vec![0xaa, 0xbb]);
        p.channels[1].kind = ChannelKind::Plugin;
        p.channels[1].plugin = Some(crate::lemon_midi_out::FILE_NAME.into());
        p.channels[2].kind = ChannelKind::Plugin;
        p.channels[2].plugin = Some(WRAPPER.into());
        p.channels[2].plugin_state = Some(vec![0xaa]);
        p.mixer[0].slots[0] = Some(SlotPlugin { id: os_model::Id::NONE, name: "Example FL effect".into(), state: vec![0xcc] });
        p.mixer[0].slots[1] = p.mixer[0].slots[0].clone();

        let mut ses = Session::new(p.clone(), Transport::new(None), SettingsStore::memory());
        report_unavailable(&mut ses, false);
        assert_eq!(ses.plugins.not_found, ["Example FL instrument", WRAPPER, "Example FL effect"]);
        assert_eq!(*ses.project, p);
    }


    /// The enabled Lemon effects are compiled in, in catalogue order.
    #[test]
    fn enabled_lemon_effects_are_built_in() {
        use crate::plugins::{FILE_MAPPED, LINKED_EFFECTS};

        let fx = crate::plugins::builtin_effects();
        let names: Vec<&str> = fx.iter().map(|a| a.desc.name.as_str()).collect();
        let enabled: [bool; FILE_MAPPED.len() + LINKED_EFFECTS.len()] = [
            cfg!(feature = "stock-parametric-eq-2"),
            cfg!(feature = "stock-pulp-filter"),
            cfg!(feature = "stock-press"),
            cfg!(feature = "stock-limiter"),
            cfg!(feature = "stock-reverb"),
            cfg!(feature = "stock-delay"),
            cfg!(feature = "stock-soft-clipper"),
            cfg!(feature = "stock-fast-distortion"),
            cfg!(feature = "stock-balance"),
            cfg!(feature = "stock-stereo-enhancer"),
            cfg!(feature = "stock-transient-processor"),
            cfg!(feature = "stock-chorus"),
            cfg!(feature = "stock-stereo-shaper"),
            cfg!(feature = "stock-filter"),
            true, // Tesla
            cfg!(feature = "stock-flanger"),
            cfg!(feature = "stock-phaser"),
            cfg!(feature = "stock-peak-controller"),
            cfg!(feature = "stock-formula-controller"),
            cfg!(feature = "stock-vocoder"),
            cfg!(feature = "stock-drop"),
            cfg!(feature = "stock-step-gate"),
            true, // Lemon Vocal Harmony
            true, // Lemon Step Repeat
            true, // Lemon Gross Beat
            true, // Lemon Convolver
            true, // Lemon WaveShaper
        ];
        let want: Vec<_> = FILE_MAPPED.into_iter().chain(LINKED_EFFECTS).zip(enabled)
            .filter_map(|(name, enabled)| enabled.then_some(name)).collect();
        assert_eq!(names, want);
        for a in &fx {
            assert!(is_builtin(&a.desc), "{}", a.desc.name);
            assert_eq!(a.desc.kind, os_host::Kind::Effect, "{}", a.desc.name);
        }
    }

    #[test]
    fn vocal_harmony_is_a_latency_reporting_mixer_effect_that_reopens() {
        use crate::control::command::Command;
        use crate::plugins::{fx_key, Plugins};
        use crate::{project_io, projects, settings_file::SettingsStore, transport::Transport};
        use std::time::{Duration, Instant};

        const RATE: u32 = 48_000;
        let name = lemon_small_fx::vocal_harmony::NAME;
        let new = || {
            let settings = SettingsStore::memory();
            let mut ses = crate::session::Session::new(projects::test_project(), Transport::new(None), settings);
            ses.plugins = Plugins::builtins();
            ses.plugins.set_rate(RATE);
            ses
        };
        let path = std::env::temp_dir().join(format!("lemon-vocal-harmony-{}.lemon", std::process::id()));
        let mut session = new();
        session.control.settle(session.project.get_mut());
        let track = session.project.mixer[1].id.0;
        Command::AddEffect { track, slot: Some(0), plugin: name.into() }.apply(&mut session).unwrap();
        project_io::host_tick(&mut session);
        let key = fx_key(1, 0);
        {
            let mut plugin = session.plugins.hosted[&key].plugin.lock().unwrap();
            for (name, displayed, steps) in [
                ("Key", "C", 11), ("Scale", "Major", 2), ("Correction", "100%", 100),
                ("Harmony interval", "+7 st", 24), ("Harmony level", "45%", 100),
            ] {
                let param = (0..plugin.param_count()).filter_map(|i| plugin.param_info(i)).find(|p| p.name == name).unwrap();
                let value = (0..=steps).map(|i| f64::from(i) / f64::from(steps))
                    .find(|&v| plugin.param_text(param.id, v).as_deref() == Some(displayed))
                    .unwrap_or_else(|| panic!("{name} cannot display {displayed}"));
                assert!(plugin.set_param(param.id, value));
            }
            plugin.idle();
        }
        let inspect = |session: &crate::session::Session| {
            let p = &mut session.plugins.hosted[&key].plugin.lock().unwrap();
            let latency = p.reported_delay_fx();
            assert_eq!(latency, RATE / 50, "reported CLAP latency");
            p.reset_fx();
            let mut l: Vec<f32> = (0..RATE * 2)
                .map(|i| 0.34 * (std::f64::consts::TAU * 429.0 * f64::from(i) / f64::from(RATE)).sin() as f32)
                .collect();
            let mut r = l.clone();
            for (left, right) in l.chunks_mut(263).zip(r.chunks_mut(263)) {
                p.process_fx(RATE, left, right);
            }
            assert!(l[..latency as usize].iter().all(|&v| v == 0.0));
            let energy = |hz: f64| {
                let (sine, cosine) = l[48_000..84_000].iter().enumerate().fold((0.0, 0.0), |(s, c), (i, &v)| {
                    let (sn, cs) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
                    (s + sn * f64::from(v), c + cs * f64::from(v))
                });
                sine.hypot(cosine) * 2.0 / 36_000.0
            };
            let (lead, harmony) = (energy(440.0), energy(659.255));
            assert!(lead > 0.15 && harmony > 0.06, "lead={lead}, harmony={harmony}");
            (latency, lead, harmony)
        };
        let before = inspect(&session);
        project_io::save(&mut session, &path).0.unwrap();
        let mut reopened = new();
        project_io::open_headless(&mut reopened, &path).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while reopened.loading.is_some() && Instant::now() < until {
            project_io::host_tick(&mut reopened);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(reopened.loading.is_none());
        assert_eq!(reopened.plugins.descriptor(key).map(|d| d.name), Some(name.into()));
        let after = inspect(&reopened);
        assert_eq!(after.0, before.0);
        assert!((after.1 - before.1).abs() < 0.001 && (after.2 - before.2).abs() < 0.001);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn step_repeat_plays_previous_stereo_input_and_reopens_with_its_direction() {
        use crate::{control::command::Command, plugins, project_io, session::Session, settings_file::SettingsStore, transport::Transport};
        use os_engine::TransportInfo;

        const RATE: u32 = 48_000;
        const STEP: usize = 6000;
        let name = lemon_small_fx::step_repeat::NAME;
        let new = |project| {
            let mut ses = Session::new(project, Transport::new(None), SettingsStore::memory());
            ses.plugins = plugins::Plugins::builtins();
            ses.plugins.set_rate(RATE);
            ses
        };
        let mut session = new(crate::projects::test_project());
        session.control.settle(session.project.get_mut());
        let track = session.project.mixer[1].id.0;
        Command::AddEffect { track, slot: Some(0), plugin: name.into() }.apply(&mut session).unwrap();
        project_io::host_tick(&mut session);
        let key = plugins::fx_key(1, 0);
        {
            let mut plugin = session.plugins.hosted[&key].plugin.lock().unwrap();
            for (name, value) in [("Direction", 1.0), ("Edge fade", 0.0)] {
                let id = (0..plugin.param_count()).filter_map(|i| plugin.param_info(i))
                    .find(|param| param.name == name).unwrap().id;
                assert!(plugin.set_param(id, value));
            }
            plugin.idle();
        }

        let active = 1040..1850;
        let first_left: Vec<_> = (0..STEP).map(|frame| {
            if active.contains(&frame) { (frame + 1) as f32 / 10_000.0 } else { 0.0 }
        }).collect();
        let first_right: Vec<_> = (0..STEP).map(|frame| {
            if active.contains(&frame) { (STEP - frame) as f32 / -20_000.0 } else { 0.0 }
        }).collect();
        let render = |ses: &Session| {
            let mut plugin = ses.plugins.hosted[&key].plugin.lock().unwrap();
            assert_eq!(plugin.reported_delay_fx(), 0);
            assert!(plugin.process_requested_fx(), "the mixer cannot auto-bypass a clocked capture");
            plugin.reset_fx();
            let source = TransportInfo {
                playing: true, tempo: 120.0, frame: 0, beats: 0.0, bar_start: 0.0, bar: 0,
                numerator: 4, denominator: 4, looping: None,
            };
            let mut left = first_left.clone();
            let mut right = first_right.clone();
            left.resize(STEP * 2, 0.0);
            right.resize(STEP * 2, 0.0);
            for (chunk, (left, right)) in left.chunks_mut(293).zip(right.chunks_mut(293)).enumerate() {
                let at = (chunk * 293) as u64;
                plugin.transport_fx(&source.advanced(at, RATE));
                plugin.process_fx(RATE, left, right);
            }
            (left, right)
        };
        let audio = render(&session);
        for (input, rendered) in [(&first_left, &audio.0), (&first_right, &audio.1)] {
            assert_eq!(input, &rendered[..STEP]);
            let error = rendered[STEP..].iter().zip(input.iter().rev())
                .map(|(actual, expected)| (actual - expected).abs()).fold(0.0f32, f32::max);
            assert!(error < 1e-6, "reverse PCM distance: {error}");
        }
        let onset = audio.0[STEP..].iter().position(|sample| sample.abs() > 1e-4).unwrap() + STEP;
        assert_eq!(onset, 2 * STEP - active.end);
        eprintln!("sparse reverse first nonzero frame: {onset}, amplitude: {:.3}", audio.0[onset]);

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Repeat.lemon");
        let (saved, notice) = project_io::save(&mut session, &path);
        assert!(saved.is_ok(), "{notice}");
        let mut reopened = new(Project::default());
        project_io::open_headless(&mut reopened, &path).unwrap();
        sync_wrapped(&mut reopened);
        reopened.plugins.set_offline(true);
        assert!(render(&reopened) == audio, "reopened direction, wet mix and dry signal");
    }

    #[test]
    fn gross_beat_shapes_time_and_volume_and_reopens() {
        use crate::{control::command::Command, plugins, project_io, session::Session, settings_file::SettingsStore, transport::Transport};
        use os_engine::TransportInfo;

        const RATE: u32 = 48_000;
        let name = lemon_small_fx::gross_beat::NAME;
        let new = |project| {
            let mut ses = Session::new(project, Transport::new(None), SettingsStore::memory());
            ses.plugins = plugins::Plugins::builtins();
            ses.plugins.set_rate(RATE);
            ses
        };
        let mut session = new(crate::projects::test_project());
        session.control.settle(session.project.get_mut());
        let track = session.project.mixer[1].id.0;
        Command::AddEffect { track, slot: Some(0), plugin: name.into() }.apply(&mut session).unwrap();
        project_io::host_tick(&mut session);
        let key = plugins::fx_key(1, 0);
        {
            let mut plugin = session.plugins.hosted[&key].plugin.lock().unwrap();
            // Select Half Speed (1/2x) (index 1 of 0..=11) + Sidechain (1/4) (index 1 of 0..=9).
            for (pname, displayed, steps) in [
                ("Time slot", "Half Speed (1/2x)", 11),
                ("Volume slot", "Sidechain (1/4)", 9),
                ("De-click", "1 ms", 29),
            ] {
                let param = (0..plugin.param_count())
                    .filter_map(|i| plugin.param_info(i))
                    .find(|p| p.name == pname)
                    .unwrap();
                let value = (0..=steps)
                    .map(|i| f64::from(i) / f64::from(steps))
                    .find(|&v| plugin.param_text(param.id, v).as_deref() == Some(displayed))
                    .unwrap_or_else(|| panic!("{pname} cannot display {displayed}"));
                assert!(plugin.set_param(param.id, value));
            }
            plugin.idle();
        }

        let render = |ses: &Session| {
            let mut plugin = ses.plugins.hosted[&key].plugin.lock().unwrap();
            assert_eq!(plugin.reported_delay_fx(), 0);
            assert!(plugin.process_requested_fx(), "Gross Beat is a clocked effect");
            plugin.reset_fx();
            let source = TransportInfo {
                playing: true, tempo: 120.0, frame: 0, beats: 0.0, bar_start: 0.0, bar: 0,
                numerator: 4, denominator: 4, looping: None,
            };
            let mut left: Vec<f32> = (0..24_000)
                .map(|i| (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(RATE)).sin() as f32)
                .collect();
            let mut right = left.clone();
            for (chunk, (l, r)) in left.chunks_mut(256).zip(right.chunks_mut(256)).enumerate() {
                let at = (chunk * 256) as u64;
                plugin.transport_fx(&source.advanced(at, RATE));
                plugin.process_fx(RATE, l, r);
            }
            (left, right)
        };

        let audio = render(&session);
        // Sidechain ducks the downbeat and recovers toward end of beat.
        let rms = |slice: &[f32]| (slice.iter().map(|&v| v * v).sum::<f32>() / slice.len() as f32).sqrt();
        assert!(rms(&audio.0[200..1_200]) < rms(&audio.0[18_000..22_000]) * 0.5, "sidechain ducking active");
        // Half Speed shifts 440 Hz down to 220 Hz.
        let energy = |hz: f64| {
            let slice = &audio.0[8_000..22_000];
            let (s, c) = slice.iter().enumerate().fold((0.0, 0.0), |(s, c), (i, &v)| {
                let (sn, cs) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
                (s + sn * f64::from(v), c + cs * f64::from(v))
            });
            s.hypot(c) * 2.0 / slice.len() as f64
        };
        assert!(energy(220.0) > energy(440.0) * 5.0, "Half Speed should shift 440 Hz -> 220 Hz");

        // Save and reopen project, verifying bit-exact state & audio restoration.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("GrossBeat.lemon");
        let (saved, notice) = project_io::save(&mut session, &path);
        assert!(saved.is_ok(), "{notice}");
        let mut reopened = new(Project::default());
        project_io::open_headless(&mut reopened, &path).unwrap();
        sync_wrapped(&mut reopened);
        reopened.plugins.set_offline(true);
        assert_eq!(reopened.plugins.descriptor(key).map(|d| d.name), Some(name.into()));
        assert_eq!(render(&reopened), audio, "reopened Gross Beat matches audio bit-for-bit");
    }

    #[test]
    fn convolver_applies_zero_latency_ir_reverb_and_reopens() {
        use crate::{control::command::Command, plugins, project_io, session::Session, settings_file::SettingsStore, transport::Transport};

        const RATE: u32 = 48_000;
        let name = lemon_small_fx::convolver::NAME;
        let new = |project| {
            let mut ses = Session::new(project, Transport::new(None), SettingsStore::memory());
            ses.plugins = plugins::Plugins::builtins();
            ses.plugins.set_rate(RATE);
            ses
        };
        let mut session = new(crate::projects::test_project());
        session.control.settle(session.project.get_mut());
        let track = session.project.mixer[1].id.0;
        Command::AddEffect { track, slot: Some(0), plugin: name.into() }.apply(&mut session).unwrap();
        project_io::host_tick(&mut session);
        let key = plugins::fx_key(1, 0);
        {
            let mut plugin = session.plugins.hosted[&key].plugin.lock().unwrap();
            for (pname, displayed, steps) in [
                ("IR space", "Studio Plate", 9),
                ("Pre-delay", "0 ms", 250),
                ("Dry", "0%", 100),
                ("Wet", "100%", 100),
            ] {
                let param = (0..plugin.param_count())
                    .filter_map(|i| plugin.param_info(i))
                    .find(|p| p.name == pname)
                    .unwrap();
                let value = (0..=steps)
                    .map(|i| f64::from(i) / f64::from(steps))
                    .find(|&v| plugin.param_text(param.id, v).as_deref() == Some(displayed))
                    .unwrap_or_else(|| panic!("{pname} cannot display {displayed}"));
                assert!(plugin.set_param(param.id, value));
            }
            plugin.idle();
        }

        let render = |ses: &Session| {
            let mut plugin = ses.plugins.hosted[&key].plugin.lock().unwrap();
            assert_eq!(plugin.reported_delay_fx(), 0, "zero-latency partitioned convolver");
            plugin.reset_fx();
            let mut left = vec![0.0_f32; 16_000];
            let mut right = vec![0.0_f32; 16_000];
            left[0] = 1.0;
            right[0] = 1.0;
            for (l, r) in left.chunks_mut(256).zip(right.chunks_mut(256)) {
                plugin.process_fx(RATE, l, r);
            }
            (left, right)
        };

        let audio = render(&session);
        let tail_l: f32 = audio.0[512..].iter().map(|&v| v * v).sum();
        let tail_r: f32 = audio.1[512..].iter().map(|&v| v * v).sum();
        assert!(tail_l > 0.05 && tail_r > 0.05, "convolver reverb tail active: L={tail_l}, R={tail_r}");

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Convolver.lemon");
        let (saved, notice) = project_io::save(&mut session, &path);
        assert!(saved.is_ok(), "{notice}");
        let mut reopened = new(Project::default());
        project_io::open_headless(&mut reopened, &path).unwrap();
        sync_wrapped(&mut reopened);
        reopened.plugins.set_offline(true);
        assert_eq!(reopened.plugins.descriptor(key).map(|d| d.name), Some(name.into()));
        assert_eq!(render(&reopened), audio, "reopened Convolver matches audio bit-for-bit");
    }

    #[test]
    fn waveshaper_saturates_removes_dc_and_reopens() {
        use crate::{control::command::Command, plugins, project_io, session::Session, settings_file::SettingsStore, transport::Transport};

        const RATE: u32 = 48_000;
        let name = lemon_small_fx::waveshaper::NAME;
        let new = |project| {
            let mut ses = Session::new(project, Transport::new(None), SettingsStore::memory());
            ses.plugins = plugins::Plugins::builtins();
            ses.plugins.set_rate(RATE);
            ses
        };
        let mut session = new(crate::projects::test_project());
        session.control.settle(session.project.get_mut());
        let track = session.project.mixer[1].id.0;
        Command::AddEffect { track, slot: Some(0), plugin: name.into() }.apply(&mut session).unwrap();
        project_io::host_tick(&mut session);
        let key = plugins::fx_key(1, 0);
        {
            let mut plugin = session.plugins.hosted[&key].plugin.lock().unwrap();
            for (pname, displayed, steps) in [
                ("Curve", "Warm Tube", 7),
                ("Pre-amp", "+18 dB", 24),
                ("Oversampling", "4x", 2),
                ("Mix", "100%", 100),
            ] {
                let param = (0..plugin.param_count())
                    .filter_map(|i| plugin.param_info(i))
                    .find(|p| p.name == pname)
                    .unwrap();
                let value = (0..=steps)
                    .map(|i| f64::from(i) / f64::from(steps))
                    .find(|&v| plugin.param_text(param.id, v).as_deref() == Some(displayed))
                    .unwrap_or_else(|| panic!("{pname} cannot display {displayed}"));
                assert!(plugin.set_param(param.id, value));
            }
            plugin.idle();
        }

        let render = |ses: &Session| {
            let mut plugin = ses.plugins.hosted[&key].plugin.lock().unwrap();
            plugin.reset_fx();
            let mut left: Vec<f32> = (0..24_000)
                .map(|i| 0.5 * (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(RATE)).sin() as f32)
                .collect();
            let mut right = left.clone();
            for (l, r) in left.chunks_mut(256).zip(right.chunks_mut(256)) {
                plugin.process_fx(RATE, l, r);
            }
            (left, right)
        };

        let audio = render(&session);
        let energy = |hz: f64| {
            let slice = &audio.0[8_000..22_000];
            let (s, c) = slice.iter().enumerate().fold((0.0, 0.0), |(s, c), (i, &v)| {
                let (sn, cs) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
                (s + sn * f64::from(v), c + cs * f64::from(v))
            });
            s.hypot(c) * 2.0 / slice.len() as f64
        };
        assert!(energy(880.0) > 0.05 && energy(1320.0) > 0.05, "Warm Tube generates even + odd harmonics");
        let dc: f32 = audio.0[12_000..].iter().sum::<f32>() / 12_000.0;
        assert!(dc.abs() < 0.02, "DC blocker keeps output centered: dc={dc}");

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("WaveShaper.lemon");
        let (saved, notice) = project_io::save(&mut session, &path);
        assert!(saved.is_ok(), "{notice}");
        let mut reopened = new(Project::default());
        project_io::open_headless(&mut reopened, &path).unwrap();
        sync_wrapped(&mut reopened);
        reopened.plugins.set_offline(true);
        assert_eq!(reopened.plugins.descriptor(key).map(|d| d.name), Some(name.into()));
        assert_eq!(render(&reopened), audio, "reopened WaveShaper matches audio bit-for-bit");
    }




    /// A wrapped plugin is found by class id, else by file and name, else by name.
    #[test]
    fn wrapped_plugins_are_found_by_identity() {
        let list = crate::plugins::builtin_effects();
        let mut r = plugin_ref(&list[0].desc, vec![]);
        assert_eq!(find(&list, &r), Some(0));
        r.path = "D:/elsewhere/Other.clap".into();
        assert_eq!(find(&list, &r), Some(0), "same name, moved file");
        r.name = "Something else".into();
        assert_eq!(find(&list, &r), None);

        let mut effect = list[0].clone();
        effect.desc.format = Format::Vst3;
        effect.desc.id = "4F53546573744761696E436F6D700001".into();
        let mut reference = plugin_ref(&effect.desc, Vec::new());
        let effects = [effect];
        reference.id = "0123456789ABCDEF0123456789ABCDEF".into();
        assert_eq!(find(&effects, &reference), None, "the class identifies the effect");
        reference.id.clear();
        assert_eq!(find(&effects, &reference), Some(0), "an ID-less wrapper still uses the name");

        let mut vst2 = plugin_ref(&list[0].desc, Vec::new());
        vst2.format = "vst2".into();
        vst2.id = "01234567".into();
        let mut different_vst2 = list[0].clone();
        different_vst2.desc.format = Format::Vst2;
        different_vst2.desc.id = "89ABCDEF".into();
        let copies = [different_vst2, list[0].clone()];
        assert_eq!(find(&copies, &vst2), Some(1), "the CLAP stand-in outranks a different VST2 class");
        assert!(switched_format(&copies[1].desc, &vst2).is_some(), "the stand-in starts at default settings even with an identical filename");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn clap_fl_wrapper_keeps_file_and_name_lookup() {
        let Some(path) = std::env::var_os("OS_FLP_IMPORT_CLAP_FIXTURE") else { return };
        let library = crate::plugins::load_file(std::path::Path::new(&path), Format::Clap).unwrap();
        let desc = library.plugins().iter().find(|d| d.kind == os_host::Kind::Effect).unwrap().clone();
        assert!(!desc.id.is_empty());
        let source = library.clone().create(&desc.id).unwrap();
        let original = source.lock().unwrap().save_state().unwrap();
        let mut reference = plugin_ref(&desc, original.clone());
        reference.id.clone_from(&desc.id);
        reference.path = format!(r"Q:\Moved plug-ins\{}", desc.path.file_name().unwrap().to_string_lossy());
        let file = wrapper::encode(None, &reference);
        let reopened = wrapper::decode(&file).unwrap();
        assert_eq!(reopened.format, "clap");
        assert!(reopened.id.is_empty());
        assert_eq!(reopened.state, original);
        let available = [Available { lib: library, desc }];
        let selected = &available[find(&available, &reopened).unwrap()];
        let restored = selected.lib.clone().create(&selected.desc.id).unwrap();
        assert!(restored.lock().unwrap().load_state(&reopened.state));
    }

    #[test]
    #[cfg(all(target_os = "linux", feature = "vst3"))]
    fn wrapped_vst3_does_not_replace_an_unavailable_class_with_a_namesake() {
        check_wrapped_effect_identity(Format::Vst3, "OS_FLP_IMPORT_VST3_FIXTURE", "0123456789ABCDEF0123456789ABCDEF", "vst3");
    }

    #[test]
    #[cfg(all(target_os = "linux", feature = "vst2"))]
    fn wrapped_vst2_does_not_replace_an_unavailable_id_with_a_namesake() {
        check_wrapped_effect_identity(Format::Vst2, "OS_FLP_IMPORT_VST2_FIXTURE", "01234567", "dll");
    }

    #[cfg(all(target_os = "linux", any(feature = "vst2", feature = "vst3")))]
    fn check_wrapped_effect_identity(format: Format, fixture: &str, unknown_id: &str, extension: &str) {
        use crate::{project_io, session::Session, settings_file::SettingsStore, transport::Transport};

        let Some(fixture) = std::env::var_os(fixture) else { return };
        let library = crate::plugins::load_file(std::path::Path::new(&fixture), format).unwrap();
        let desc = library.plugins().iter().find(|d| d.kind == os_host::Kind::Effect).unwrap().clone();
        let effect = library.clone().create(&desc.id).unwrap();
        let state = {
            let mut effect = effect.lock().unwrap();
            assert!(effect.activate(48_000));
            let gain = (0..effect.param_count()).filter_map(|index| effect.param_info(index))
                .find(|parameter| parameter.name.eq_ignore_ascii_case("Gain")).unwrap();
            assert!(effect.set_param(gain.id, 0.125));
            effect.save_state_now().unwrap()
        };
        let mut missing = plugin_ref(&desc, state.clone());
        missing.id = unknown_id.into();
        assert!(!crate::plugins::same_uid(&desc.id, &missing.id));
        missing.path = format!(r"Q:\VST Packs\{}", desc.path.file_name().unwrap().to_string_lossy());
        let mut records = wrapper::Records::parse(&wrapper::encode(None, &missing)).unwrap();
        records.set(8192, vec![0x55, 0xcc]);
        let raw = records.to_bytes();
        let mut matching = plugin_ref(&desc, state.clone());
        matching.name = "Older name for the same class".into();
        matching.path = format!(r"Q:\Discontinued folder\Older Effect.{extension}");
        let mut unnamed_id = plugin_ref(&desc, state);
        unnamed_id.id.clear();
        unnamed_id.path.clone_from(&missing.path);
        let mut model = crate::projects::test_project();
        if model.arrangements.is_empty() {
            model.arrangements.push(os_flp::project::default_arrangement());
        }
        model.mixer[0].slots[0] = Some(SlotPlugin { id: os_model::Id::NONE, name: WRAPPER.to_string(), state: raw.clone() });
        model.mixer[0].slots[1] = Some(SlotPlugin { id: os_model::Id::NONE, name: WRAPPER.to_string(), state: wrapper::encode(None, &matching) });
        model.mixer[0].slots[2] = Some(SlotPlugin { id: os_model::Id::NONE, name: WRAPPER.to_string(), state: wrapper::encode(None, &unnamed_id) });
        let folder = tempfile::tempdir().unwrap();
        let old = folder.path().join("Foreign wrapper.flp");
        let native = folder.path().join("Recovered.lemon");
        let original = os_flp::project::create(&model).unwrap().to_bytes().unwrap();
        std::fs::write(&old, &original).unwrap();

        let open = |path: &std::path::Path| {
            let mut ses = Session::new(Project::default(), Transport::new(None), SettingsStore::memory());
            ses.plugins.effects = vec![Available { lib: library.clone(), desc: desc.clone() }];
            ses.plugins.set_rate(48_000);
            project_io::open_headless(&mut ses, path).unwrap();
            sync_wrapped(&mut ses);
            ses
        };
        let measure = |ses: &Session, slot| {
            let key = crate::plugins::fx_key(0, slot);
            ses.plugins.hosted.get(&key).map(|hosted| {
                let (mut left, mut right) = (vec![0.5; 256], vec![0.5; 256]);
                hosted.plugin.lock().unwrap().process_fx(48_000, &mut left, &mut right);
                left[30]
            })
        };
        let mut ses = open(&old);
        let measured = measure(&ses, 0);
        assert_eq!(measure(&ses, 1), Some(0.125), "the matching class restores gain after its name and file change");
        assert_eq!(measure(&ses, 2), Some(0.125), "a genuinely ID-less wrapper still restores through file and name");
        let (result, message) = project_io::save(&mut ses, &native);
        assert!(result.is_ok(), "{message}");
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let slot = reopened.mixer[0].slots[0].as_ref().unwrap();
        let written = wrapper::decode(&slot.state).unwrap();
        assert_eq!(written.id, missing.id, "hosted namesake output {measured:?}; the native save changed the saved class ID");
        assert!(measured.is_none());
        assert!(ses.plugins.not_found.contains(&unavailable_wrapped(&ses.plugins.effects, &missing)));
        assert_eq!(slot.state, raw);
        assert_eq!(std::fs::read(&old).unwrap(), original);
        let reopened = open(&native);
        assert_eq!(measure(&reopened, 0), None);
        assert_eq!(measure(&reopened, 1), Some(0.125));
        assert_eq!(measure(&reopened, 2), Some(0.125));
    }

    #[test]
    #[cfg(all(target_os = "linux", feature = "vst2"))]
    fn native_virtual_midi_port_plays_a_vst2_from_a_saved_midi_out_track() {
        use crate::control::{Command, run_in, settle_in};
        use crate::lemon_midi_out::{self as midi, Live, MidiOutInstrument};
        use crate::{plugins::Available, project_io, session::Session, settings_file::SettingsStore, transport::Transport};
        use os_engine::{Engine, PlayMode, SampleLibrary, SharedInstrument};
        use os_model::{ControlPoint, Note, Project};
        use std::sync::{Arc, Mutex};

        let Some(path) = std::env::var_os("OS_VST2_MIDI_CC_FIXTURE") else { return };
        let lib = crate::plugins::load_file(std::path::Path::new(&path), os_host::Format::Vst2).unwrap();
        let desc = lib.plugins().iter().find(|d| d.is_instrument()).unwrap().clone();
        let session = |project| {
            let mut ses = Session::new(project, Transport::new(None), SettingsStore::memory());
            ses.plugins.available = vec![Available { lib: lib.clone(), desc: desc.clone() }];
            ses.plugins.set_rate(48_000);
            ses
        };
        let mut project = crate::projects::test_project();
        project.channels.truncate(2);
        project.tempo = Some(120.0);
        let target = &mut project.channels[0];
        target.kind = ChannelKind::Plugin;
        target.plugin = Some(WRAPPER.into());
        target.plugin_state = Some(wrapper::encode(None, &plugin_ref(&desc, vec![])));
        let source = &mut project.channels[1];
        midi::make_midi_out(source, &midi::Settings { port: 37, channel: 6, ..Default::default() });
        source.volume = 0.5;
        project.patterns[0].notes = vec![Note { length: 6, velocity: 128, ..Note::step(1, 1) }];
        project.patterns[0].controls = vec![ControlPoint::new(3, 1, ControlPoint::VOLUME, 3200)];
        let mut ses = session(project);
        settle_in(&mut ses);
        sync_wrapped(&mut ses);
        let receiver = ses.project.channels[0].id.0;
        let change = |port| {
            let mut cmd = Command::set_channel(receiver);
            if let Command::SetChannel { midi_input, .. } = &mut cmd {
                *midi_input = Some(port);
            }
            cmd
        };
        run_in(&mut ses, vec![change(37)]).unwrap();
        let dir = std::env::temp_dir().join(format!("lemon-virtual-midi-port-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Internal MIDI.lemon");
        let (saved, message) = project_io::save(&mut ses, &file);
        assert!(saved.is_ok(), "{message}");
        let mut opened = session(Project::default());
        project_io::open_headless(&mut opened, &file).unwrap();
        sync_wrapped(&mut opened);
        assert_eq!(opened.project.channels[0].misc.midi_input, Some(37));

        let render = |s: &Session, offline| {
            let physical = Arc::new(crossbeam_queue::ArrayQueue::new(64));
            let source = MidiOutInstrument::new(Live::of(&s.project.channels[1]), physical.clone());
            let mut instruments = s.plugins.instruments();
            instruments.retain(|(row, _)| *row != 1);
            assert_eq!(instruments.len(), 1);
            instruments.push((1, Arc::new(Mutex::new(source)) as SharedInstrument));
            let mut engine = Engine::with_instruments(&s.project, &mut SampleLibrary::new(None), 48_000, PlayMode::Pattern(1), &instruments);
            let mut pcm = vec![0.0; 2 * 250 * 8];
            if offline {
                midi::set_offline(true);
                pcm.clear();
                engine.render_ticks(8, &mut pcm);
                drop(engine);
                midi::set_offline(false);
            } else {
                engine.process(&mut pcm);
            }
            let packets = std::iter::from_fn(|| physical.pop()).collect::<Vec<_>>();
            (pcm, packets)
        };
        let (live, packets) = render(&opened, false);
        assert_eq!(packets.iter().filter(|out| out.bytes[0] == 0x96).count(), 1);
        assert!(packets.iter().any(|out| out.bytes == [0xb6, 7, 32]));
        assert!(live[..2 * 250].iter().all(|&sample| sample == 0.0));
        let two = live[2 * 250];
        let one = live[2 * 750];
        assert!(two > 0.05 && two == 2.0 * one, "CC7 at its tick, got {two} and {one}");
        assert!(live[2 * 250..2 * 750].iter().all(|&sample| sample == two));
        assert!(live[2 * 750..2 * 1750].iter().all(|&sample| sample == one));
        assert!(live[2 * 1750..].iter().all(|&sample| sample == 0.0));
        let (offline, packets) = render(&opened, true);
        assert_eq!(offline, live, "native render keeps virtual MIDI timings and sound");
        assert!(packets.is_empty(), "render does not reach hardware");
        run_in(&mut opened, vec![change(38)]).unwrap();
        let (unmatched, physical) = render(&opened, false);
        assert!(unmatched.iter().all(|&sample| sample == 0.0));
        assert!(physical.iter().any(|out| out.port == 37 && out.bytes[0] == 0x96));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "requires an installed Lemon Sampler CLAP module"]
    fn installed_sampler_plays_recorded_root_note_and_automation_clip_after_reopen() {
        use crate::control::{Command, command::{ControlIn, PointIn}, run_in, settle_in};
        use crate::plugins::Available;
        use crate::{project_io, session::Session, settings_file::SettingsStore, transport::{Export, Transport}};
        use os_engine::PlayMode;
        use os_model::{Note, target};

        const RATE: u32 = 44_100;
        let path = std::path::PathBuf::from(std::env::var_os("OS_SAMPLER_AUTOMATION_FIXTURE").expect("set OS_SAMPLER_AUTOMATION_FIXTURE to Lemon Sampler.clap"));
        let lib = crate::plugins::load_file(&path, os_host::Format::Clap).unwrap();
        let desc = lib.plugins().iter().find(|d| d.is_instrument()).unwrap().clone();
        let make_session = |project| {
            let mut ses = Session::new(project, Transport::new(None), SettingsStore::memory());
            ses.plugins.available = vec![Available { lib: lib.clone(), desc: desc.clone() }];
            ses.plugins.set_rate(RATE);
            ses
        };
        let dir = std::env::temp_dir().join(format!("lemon-sampler-automation-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sample = dir.join("Tone.wav");
        let wave: Vec<_> = (0..RATE * 2 / 5).flat_map(|n| {
            let v = (std::f64::consts::TAU * 440.0 * f64::from(n) / f64::from(RATE)).sin() as f32 * 0.2;
            [v, v]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&sample).unwrap(), RATE, &wave).unwrap();
        let mut project = crate::projects::test_project();
        project.tempo = Some(120.0);
        project.channels.truncate(1);
        let channel = &mut project.channels[0];
        channel.sample_path = Some(sample.to_string_lossy().into_owned());
        let state = crate::plugins::sampler_state(&SettingsStore::memory(), channel);
        channel.kind = ChannelKind::Plugin;
        channel.plugin = Some(WRAPPER.into());
        channel.plugin_state = Some(wrapper::encode(None, &plugin_ref(&desc, state)));
        channel.sample_path = None;
        project.patterns[0].notes = [0, 96, 192].into_iter().map(|tick| Note { length: 60, ..Note::step(0, tick) }).collect();
        let mut ses = make_session(project);
        settle_in(&mut ses);
        sync_wrapped(&mut ses);
        let (index, info) = {
            let plugin = ses.plugins.hosted[&0].plugin.lock().unwrap();
            (0..plugin.param_count()).find_map(|k| Some((k, plugin.param_info(k).filter(|p| p.name == "Root note")?))).unwrap()
        };
        assert_eq!((info.min, info.max), (0.0, 131.0));
        let target = target::channel_param(0, index as u16);
        let pattern = ses.project.patterns[0].id.0;
        let point = ControlIn { position: 72, value: 48, channel: None, param: None, kind: Some(target), id: None };
        let level = 72.0 / info.max;
        let points = [0.0, 1.0].into_iter().map(|beat| PointIn {
            beat, value: level, tension: None, mode: None, flag: None, id: None,
        }).collect();
        let (added, _) = run_in(&mut ses, vec![
            Command::SetControls { pattern, controls: vec![point] },
            Command::AddChannel { name: Some("Root note".into()), plugin: None, sample: None, track: None,
                kind: Some("automation".into()), color: None, target: Some(target), points, children: Vec::new() },
        ]).unwrap();
        let automation = added[1]["channel"].as_u64().unwrap() as u32;
        run_in(&mut ses, vec![
            Command::AddClip { track: 1, position: 0, length: Some(288), pattern: Some(pattern), channel: None },
            Command::AddClip { track: 2, position: 168, length: Some(96), pattern: None, channel: Some(automation) },
        ]).unwrap();
        let file = dir.join("Pitch.lemon");
        let (saved, notice) = project_io::save(&mut ses, &file);
        assert!(saved.is_ok(), "{notice}");
        let mut opened = make_session(Project::default());
        project_io::open_headless(&mut opened, &file).unwrap();
        let raw = &opened.project.patterns[0].controls[0];
        assert_eq!((raw.kind, raw.value), (target, 48));
        assert_eq!(opened.project.automations[0].target(), Some(target));
        sync_wrapped(&mut opened);
        let output = dir.join("Rendered.wav");
        opened.plugins.set_offline(true);
        let project = crate::edit::rack::play_project_in(&opened);
        opened.transport.export(&project, PlayMode::Song, RATE, crate::export::Job::wav(&output));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Export::Done(result) = opened.transport.export_status() {
                result.unwrap();
                break;
            }
            assert!(std::time::Instant::now() < deadline, "Sampler export did not finish");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        opened.plugins.set_offline(false);
        let audio = os_engine::sample::load(&output).unwrap();
        let pitch_magnitude = |beat, hz: f64| {
            let from = beat * RATE as usize / 2 + 2000;
            let (r, i) = audio.left[from..from + 4096].iter().enumerate()
                .fold((0.0, 0.0), |(r, i), (n, &s)| {
                    let (a, b) = (std::f64::consts::TAU * hz * n as f64 / f64::from(RATE)).sin_cos();
                    (r + a * f64::from(s), i + b * f64::from(s))
                });
            r.hypot(i)
        };
        for (beat, expected) in [(0, 440.0), (1, 880.0), (2, 220.0)] {
            let measured = [220.0, 440.0, 880.0].map(|hz| (hz, pitch_magnitude(beat, hz)));
            let wanted = pitch_magnitude(beat, expected);
            assert!(wanted > 10.0 && measured.iter().all(|&(hz, magnitude)| hz == expected || wanted > 5.0 * magnitude),
                "beat {beat} should play {expected} Hz, got {measured:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Whether the native instance under `key`, just started from `file_state`, gives those bytes back as its own
/// state. If not, the instance is marked so a save keeps the file's bytes (spec: plugins/fruity-abi.md "Saved
/// state": the instance would lose the file's data otherwise). No file state = the plugin starts at its defaults
/// and its own state is what the file gets.
pub fn native_round_trips(s: &mut crate::session::Session, key: usize, file_state: Option<&[u8]>) -> bool {
    let Some(file) = file_state.filter(|s| !s.is_empty()) else { return true };
    let same = s.plugins.state(key).is_some_and(|s| s == file);
    if !same {
        if let Some(h) = s.plugins.hosted.get_mut(&key) {
            h.keep_file_state = true;
        }
    }
    same
}
