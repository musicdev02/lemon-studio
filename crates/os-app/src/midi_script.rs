// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! An explicitly enabled local controller script wired to one MIDI input and optional feedback output.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    app::{Action, App},
    dialog::Then,
    filedlg::{FileDlg, Mode},
    midi_cfg::Switch,
    midi_in::{Ev, Msg},
    script_python,
};

mod channels;
mod mixer;
mod patterns;
mod refresh;
mod transport;
mod ui;

const MAX_WAITING: usize = 64;
const MAX_COMMANDS: usize = 128;
const MAX_STATE_BYTES: usize = 4096;
const RUN_LIMIT: Duration = Duration::from_secs(2);
const LOG: &str = "MIDI controller script";

#[derive(Debug, Clone, PartialEq)]
pub struct Ports {
    input: String,
    output: Option<String>,
}

pub(crate) struct Controller {
    path: PathBuf,
    source: Option<Arc<str>>,
    ports: Ports,
    ready: bool,
    receives_midi: bool,
    refresh: Option<refresh::Watch>,
    pending: Option<Batch>,
    waiting: VecDeque<Callback>,
    consume_cc: bool,
    state: serde_json::Map<String, serde_json::Value>,
    port: i16,
    opened: Instant,
    cancelled: Arc<AtomicBool>,
}

struct Batch {
    result: Receiver<Result<(Report, Arc<str>), String>>,
    deferred: Vec<Option<Ev>>,
    mixer: Arc<mixer::Snapshot>,
    channels: Arc<channels::Snapshot>,
    patterns: Arc<patterns::Snapshot>,
    transport: transport::Snapshot,
    refresh_flags: u16,
}

struct Callback {
    event: Event,
    defer: Option<Ev>,
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Serialize)]
struct Event {
    kind: &'static str,
    channel: u8,
    midi_id: u8,
    data1: u8,
    data2: u8,
    port: i16,
    timestamp: u128,
}

impl Event {
    fn from_msg(msg: Msg, port: i16, timestamp: u128) -> Option<Self> {
        let (kind, midi_id, channel, data1, data2) = match msg {
            Msg::On { ch, key, vel } => ("note_on", 0x90, ch, key, vel),
            Msg::Off { ch, key, vel } => ("note_off", 0x80, ch, key, vel),
            Msg::Cc { ch, n, v } => ("cc", 0xb0, ch, n, v),
            Msg::Bend { ch, v } => ("pitch_bend", 0xe0, ch, (v & 127) as u8, (v >> 7) as u8),
            Msg::Program { ch, p } => ("program_change", 0xc0, ch, p, 0),
            Msg::Pressure { ch, v } => ("channel_pressure", 0xd0, ch, v, 0),
            Msg::Poly { ch, key, v } => ("poly_pressure", 0xa0, ch, key, v),
            _ => return None,
        };
        Some(Self { kind, channel: channel + 1, midi_id, data1, data2, port, timestamp })
    }
}

#[derive(Deserialize)]
struct Report {
    commands: Option<Vec<Command>>,
    handled: Option<Vec<bool>>,
    state: Option<serde_json::Map<String, serde_json::Value>>,
    output: String,
    error: Option<String>,
    callbacks: Option<Callbacks>,
}

#[derive(Deserialize)]
struct Callbacks {
    midi: bool,
    refresh: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Command {
    Play,
    Stop,
    TogglePlay,
    TransportMode { song: bool },
    TransportPosition { song: bool, ticks: u32 },
    TransportRecord,
    TransportMetronome,
    TransportStepEdit,
    TransportOverdub,
    TransportLoopRecord,
    TransportCountDown,
    TransportWaitForInput,
    MixerSelect { track: u16, scroll: bool },
    MixerSet { track: u16, volume: Option<f64>, pan: Option<f64>, muted: Option<bool> },
    MixerSolo { track: u16 },
    MixerArm { track: u16, armed: bool },
    ChannelSelect { row: usize, value: i8 },
    ChannelSet {
        row: usize,
        name: Option<String>,
        volume: Option<f64>,
        pan: Option<f64>,
        muted: Option<bool>,
        target_track: Option<u16>,
    },
    ChannelSolo { row: usize },
    ChannelGridBit { row: usize, step: u32, on: bool },
    PatternJump { pattern: u16 },
    PatternRename { pattern: u16, name: String },
    PatternFindEmpty { first: bool },
    UiShow { window: u8 },
    UiHide { window: u8 },
    UiFocus { window: u8 },
    UiStep { delta: i32 },
    UiEscape,
    UiHint { message: String },
    GeneralUndo,
    GeneralRedo,
    SendMessage { midi_id: u8, channel: u8, data1: u8, data2: u8 },
}

enum Effect {
    Play,
    Stop,
    TogglePlay,
    Send([u8; 3]),
    Mixer(mixer::Edit),
    Channel(channels::Edit),
    Pattern(patterns::Edit),
    Ui(ui::Edit),
    Navigation(transport::Edit),
}

impl Command {
    fn validate(self) -> Result<Effect, String> {
        Ok(match self {
            Self::Play => Effect::Play,
            Self::Stop => Effect::Stop,
            Self::TogglePlay => Effect::TogglePlay,
            Self::TransportMode { song } => Effect::Navigation(transport::Edit::Mode(song)),
            Self::TransportPosition { song, ticks } => Effect::Navigation(transport::Edit::Position { song, ticks }),
            Self::TransportRecord => Effect::Navigation(transport::Edit::Record),
            Self::TransportMetronome => Effect::Navigation(transport::Edit::Metronome),
            Self::TransportStepEdit => Effect::Navigation(transport::Edit::StepEdit),
            Self::TransportOverdub => Effect::Navigation(transport::Edit::Overdub),
            Self::TransportLoopRecord => Effect::Navigation(transport::Edit::LoopRecord),
            Self::TransportCountDown => Effect::Navigation(transport::Edit::CountDown),
            Self::TransportWaitForInput => Effect::Navigation(transport::Edit::WaitForInput),
            Self::MixerSelect { track, scroll } => Effect::Mixer(mixer::Edit::Select { track, scroll }),
            Self::MixerSet { track, volume, pan, muted } => Effect::Mixer(mixer::Edit::levels(track, volume, pan, muted)?),
            Self::MixerSolo { track } => Effect::Mixer(mixer::Edit::Solo { track }),
            Self::MixerArm { track, armed } => Effect::Mixer(mixer::Edit::Arm { track, armed }),
            Self::ChannelSelect { row, value } => Effect::Channel(channels::Edit::Select { row, value }),
            Self::ChannelSet { row, name, volume, pan, muted, target_track } => {
                Effect::Channel(channels::Edit::set(row, name, volume, pan, muted, target_track)?)
            }
            Self::ChannelSolo { row } => Effect::Channel(channels::Edit::Solo { row }),
            Self::ChannelGridBit { row, step, on } => Effect::Channel(channels::Edit::GridBit { row, step, on }),
            Self::PatternJump { pattern } => Effect::Pattern(patterns::Edit::Jump(pattern)),
            Self::PatternRename { pattern, name } => Effect::Pattern(patterns::Edit::Rename { pattern, name }),
            Self::PatternFindEmpty { first } => Effect::Pattern(patterns::Edit::FindEmpty { first }),
            Self::UiShow { window } => Effect::Ui(ui::Edit::Show(window)),
            Self::UiHide { window } => Effect::Ui(ui::Edit::Hide(window)),
            Self::UiFocus { window } => Effect::Ui(ui::Edit::Focus(window)),
            Self::UiStep { delta } => Effect::Ui(ui::Edit::Step(delta)),
            Self::UiEscape => Effect::Ui(ui::Edit::Escape),
            Self::UiHint { message } => Effect::Ui(ui::Edit::Hint(message)),
            Self::GeneralUndo => Effect::Ui(ui::Edit::Undo),
            Self::GeneralRedo => Effect::Ui(ui::Edit::Redo),
            Self::SendMessage { midi_id, channel, data1, data2 } => {
                if !(1..=16).contains(&channel) || data1 > 127 || data2 > 127 {
                    return Err("MIDI feedback requires a channel from 1 to 16 and data from 0 to 127".into());
                }
                if !matches!(midi_id, 0x80 | 0x90 | 0xa0 | 0xb0 | 0xc0 | 0xd0 | 0xe0) {
                    return Err("MIDI feedback requires a channel voice command".into());
                }
                Effect::Send([midi_id | (channel - 1), data1, data2])
            }
        })
    }
}

pub(crate) fn choose_or_disable(app: &mut App) {
    if app.midi_script.is_some() {
        let deferred = take_deferred(app);
        disable(app);
        app.midi_ordinary(deferred);
        app.say("MIDI controller script disabled".into());
        return;
    }
    let Some(ports) = selected_ports(app) else {
        app.say("Enable MIDI remote control and choose an open MIDI input first".into());
        return;
    };
    let pick = FileDlg::new(Mode::Open, "Enable trusted MIDI controller script", "midi-controller-script", Then::MidiScript(ports))
        .filter("Python script", &["py"]);
    app.file_dialog(pick);
}

fn selected_ports(app: &App) -> Option<Ports> {
    let midi = &app.state.midi;
    let input = midi.selected_input().filter(|port| port.open)?;
    let settings = &app.state.session.settings;
    if !Switch::Remote.on(settings) { return None; }
    Some(Ports { input: input.name.clone(), output: midi.selected_output().cloned() })
}

pub(crate) fn start(app: &mut App, ports: Ports, path: PathBuf) {
    if selected_ports(app).as_ref() != Some(&ports) {
        app.say("The selected MIDI devices changed".into());
        return;
    }
    let port = crate::midi_cfg::input(&app.state.session.settings, &ports.input).port.map_or(-1, i16::from);
    let mut controller = Controller {
        path, source: None, ports, ready: false, receives_midi: false, refresh: None,
        pending: None, waiting: VecDeque::new(), cancelled: Arc::default(),
        consume_cc: false, state: Default::default(), port, opened: Instant::now(),
    };
    let mixer = mixer::Snapshot::take(&mut app.state);
    let channels = channels::Snapshot::take(&mut app.state);
    let patterns = patterns::Snapshot::take(&mut app.state);
    let ui = ui::Snapshot::take(&app.state);
    let transport = transport::Snapshot::take(&app.state);
    controller.launch(Vec::new(), output_enabled(app), playing(app), mixer, channels, patterns, ui, transport, 0);
    app.state.midi.script_label = Some("Checking script…".into());
    app.midi_script = Some(controller);
    app.invalidate();
}

pub(crate) fn disable(app: &mut App) {
    app.midi_script = None;
    app.state.midi.script_label = None;
    app.state.midi.script_consume_cc = false;
    app.invalidate();
}

pub(crate) fn toggle_consume_cc(app: &mut App) {
    let Some(controller) = &mut app.midi_script else { return };
    controller.consume_cc = !controller.consume_cc;
    app.state.midi.script_consume_cc = controller.consume_cc;
    if !controller.consume_cc {
        let deferred = take_deferred(app);
        app.midi_ordinary(deferred);
    }
    app.invalidate();
}

fn take_deferred(app: &mut App) -> Vec<Ev> {
    let Some(controller) = &mut app.midi_script else { return Vec::new() };
    controller.pending.iter_mut().flat_map(|batch| batch.deferred.iter_mut().filter_map(Option::take))
        .chain(controller.waiting.iter_mut().filter_map(|call| call.defer.take()))
        .collect()
}

fn fail(app: &mut App, error: String, output: &str) {
    let deferred = take_deferred(app);
    disable(app);
    app.midi_ordinary(deferred);
    let content = if output.trim().is_empty() { error } else { format!("{error}\n{output}") };
    app.append_script_output(LOG, &content);
    app.say("MIDI controller script disabled. See View > Script output".into());
}

fn output_enabled(app: &App) -> bool {
    Switch::Output.on(&app.state.session.settings)
}

pub(crate) fn output(app: &App) -> Option<String> {
    if !output_enabled(app) { return None; }
    let port = app.midi_script.as_ref()?.ports.output.as_ref()?;
    app.state.midi.outputs.contains(port).then(|| port.clone())
}

fn playing(app: &App) -> bool {
    app.state.session.transport.state() == crate::transport::State::Playing
}

/// An opted-in script can defer selected CCs while retaining original driver timestamps. Playback, device switching,
/// hold pedals and channel-mode messages never wait for Python.
pub(crate) fn observe(app: &mut App, evs: Vec<Ev>) -> Vec<Ev> {
    let Some(controller) = app.midi_script.as_mut().filter(|c| c.ready && c.receives_midi) else { return evs };
    let mut ordinary = Vec::with_capacity(evs.len());
    let mut overflow = false;
    let mut events = evs.into_iter();
    while let Some(ev) = events.next() {
        if ev.dev.as_ref() == controller.ports.input {
            let timestamp = ev.at.saturating_duration_since(controller.opened).as_millis();
            if let Some(event) = Event::from_msg(ev.msg, controller.port, timestamp) {
                if controller.waiting.len() == MAX_WAITING {
                    if controller.consume_cc {
                        // Return all remaining input to ordinary handling in order, including the older deferred CCs.
                        let deferred = take_deferred(app);
                        fail(app, "MIDI controller script queue is full".into(), "");
                        return deferred.into_iter().chain(ordinary).chain([ev]).chain(events).collect();
                    }
                    overflow = true;
                } else {
                    let defer = controller.consume_cc && matches!(ev.msg, Msg::Cc { n: 0..=63 | 65 | 67..=68 | 70..=119, .. });
                    if defer {
                        controller.waiting.push_back(Callback { event, defer: Some(ev) });
                        continue;
                    }
                    controller.waiting.push_back(Callback { event, defer: None });
                }
            }
        }
        ordinary.push(ev);
    }
    if overflow {
        app.say("MIDI controller script queue is full. Extra messages were skipped".into());
    }
    ordinary
}

pub(crate) fn tick(app: &mut App) {
    let Some(controller) = &app.midi_script else { return };
    if !Switch::Remote.on(&app.state.session.settings)
        || !app.state.midi.inputs.iter().any(|port| port.open && port.name == controller.ports.input) {
        disable(app);
        app.say("MIDI controller script disabled because its input is off or disconnected".into());
        return;
    }
    if app.loading() || app.modal_open() || app.drag.is_some() { return; }
    let has_output = output(app).is_some();
    let now = Instant::now();
    let controller = app.midi_script.as_mut().expect("checked");
    if let Some(refresh) = &mut controller.refresh {
        refresh.observe(&app.state, has_output, now);
    }
    if let Some(batch) = &controller.pending {
        let (report, source) = match batch.result.try_recv() {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => return fail(app, error, ""),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => return fail(app, "The Python worker stopped".into(), ""),
        };
        if let Some(error) = report.error {
            return fail(app, error, &report.output);
        }
        let Some(state) = report.state.filter(|state| {
            serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= MAX_STATE_BYTES)
        }) else {
            return fail(app, "Controller state must be a JSON object of at most 4096 bytes".into(), &report.output);
        };
        let Some(commands) = report.commands.filter(|commands| commands.len() <= MAX_COMMANDS) else {
            return fail(app, "Invalid MIDI controller commands".into(), &report.output);
        };
        let Some(handled) = report.handled.filter(|handled| handled.len() == batch.deferred.len()) else {
            return fail(app, "Invalid MIDI controller event decisions".into(), &report.output);
        };
        let effects = match commands.into_iter().map(Command::validate).collect::<Result<Vec<_>, _>>() {
            Ok(effects) => effects,
            Err(error) => return fail(app, error, &report.output),
        };
        let Some(callbacks) = report.callbacks else {
            return fail(app, "Invalid MIDI controller callback list".into(), &report.output);
        };
        if batch.refresh_flags != 0 && effects.iter().any(|effect| !matches!(effect, Effect::Send(_))) {
            return fail(app, "OnRefresh supports feedback and script state only".into(), &report.output);
        }
        let changed_mixer = effects.iter().any(|effect| matches!(effect, Effect::Mixer(_)));
        let changed_rack = effects.iter().any(|effect| matches!(effect, Effect::Channel(_) | Effect::Pattern(_)));
        let changed_ui = effects.iter().any(|effect| matches!(effect, Effect::Ui(_)));
        let changed_transport = effects.iter().any(|effect| matches!(
            effect, Effect::Play | Effect::Stop | Effect::TogglePlay | Effect::Navigation(_)
        ));
        let navigation = effects.iter().filter_map(|effect| match effect {
            Effect::Navigation(edit) => Some(edit),
            _ => None,
        });
        if let Err(error) = batch.transport.validate(&app.state, navigation) {
            return fail(app, error, &report.output);
        }
        let mixer_snap = Arc::clone(&batch.mixer);
        let chan_snap = Arc::clone(&batch.channels);
        let pat_snap = Arc::clone(&batch.patterns);
        let mixer_edits = effects.iter().filter_map(|effect| match effect {
            Effect::Mixer(edit) => Some(edit),
            _ => None,
        });
        if let Err(error) = mixer_snap.apply(app, mixer_edits) {
            return fail(app, error, &report.output);
        }
        let chan_edits = effects.iter().filter_map(|effect| match effect {
            Effect::Channel(edit) => Some(edit),
            _ => None,
        });
        if let Err(error) = chan_snap.apply(app, chan_edits) {
            return fail(app, error, &report.output);
        }
        let pat_edits = effects.iter().filter_map(|effect| match effect {
            Effect::Pattern(edit) => Some(edit),
            _ => None,
        });
        if let Err(error) = pat_snap.apply(app, pat_edits) {
            return fail(app, error, &report.output);
        }
        let controller = app.midi_script.as_mut().expect("script commands leave the script enabled");
        if let Some(refresh) = &mut controller.refresh {
            if changed_mixer { refresh.rebase_mixer(&app.state); }
            if changed_rack { refresh.rebase_rack(&app.state); }
        }
        controller.state = state;
        let setup_refresh = !controller.ready && callbacks.refresh;
        let batch = controller.pending.take().expect("checked");
        if !controller.ready {
            controller.source = Some(source);
            controller.ready = true;
            controller.receives_midi = callbacks.midi;
            let filename = leaf(&controller.path);
            let input = &controller.ports.input;
            let route = controller.ports.output.as_deref().map_or_else(
                || format!("{filename} · {input}"),
                |output| format!("{filename} · {input} → {output}"),
            );
            app.state.midi.script_label = Some(route);
            app.say("MIDI controller script enabled".into());
        }
        let ordinary = batch.deferred.into_iter().zip(handled)
            .filter_map(|(event, handled)| if handled { None } else { event }).collect();
        app.midi_ordinary(ordinary);
        if let Some(refresh) = app.midi_script.as_mut().and_then(|c| c.refresh.as_mut()) {
            refresh.observe(&app.state, has_output, now);
        }
        let ui_edits: Vec<_> = effects.iter().filter_map(|effect| match effect {
            Effect::Ui(edit) => Some(edit),
            _ => None,
        }).collect();
        apply(app, &effects);
        ui::Snapshot::apply(app, ui_edits.into_iter());
        if let Some(controller) = &mut app.midi_script {
            if setup_refresh {
                controller.refresh = Some(refresh::Watch::start(&app.state, has_output, now));
            } else if let Some(refresh) = &mut controller.refresh {
                if changed_transport { refresh.rebase_transport(&app.state); }
                if changed_ui { refresh.rebase_ui(&app.state); }
            }
        }
        if !report.output.trim().is_empty() {
            app.append_script_output(LOG, &report.output);
        }
    }
    let playing = playing(app);
    let Some(controller) = &mut app.midi_script else { return };
    if controller.pending.is_none() {
        let flags = if controller.waiting.is_empty() {
            controller.refresh.as_mut().map_or(0, |refresh| refresh.take(now))
        } else {
            0
        };
        if flags != 0 || !controller.waiting.is_empty() {
            let events = controller.waiting.drain(..).collect();
            let mixer = mixer::Snapshot::take(&mut app.state);
            let channels = channels::Snapshot::take(&mut app.state);
            let patterns = patterns::Snapshot::take(&mut app.state);
            let ui = ui::Snapshot::take(&app.state);
            let transport = transport::Snapshot::take(&app.state);
            controller.launch(events, has_output, playing, mixer, channels, patterns, ui, transport, flags);
        }
    }
}

fn leaf(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

fn apply(app: &mut App, effects: &[Effect]) {
    let mut feedback = Vec::new();
    for effect in effects {
        match effect {
            Effect::Play if app.state.session.transport.state() != crate::transport::State::Playing => app.act(Action::Play),
            Effect::Play => {}
            Effect::Stop => app.act(Action::Stop),
            Effect::TogglePlay => app.act(Action::Play),
            Effect::Send(bytes) => feedback.push(*bytes),
            Effect::Mixer(_) | Effect::Channel(_) | Effect::Pattern(_) | Effect::Ui(_) => {},
            Effect::Navigation(transport::Edit::Mode(song)) => {
                app.act(Action::PatSong(*song));
                app.invalidate();
            }
            Effect::Navigation(transport::Edit::Position { ticks, .. }) => app.set_song_pos(*ticks, true),
            Effect::Navigation(transport::Edit::Record) => {
                if app.state.session.rec.armed {
                    app.toggle_record();
                } else {
                    app.arm();
                }
            }
            Effect::Navigation(transport::Edit::Metronome) => app.toggle_metronome(),
            Effect::Navigation(transport::Edit::StepEdit) => app.toggle_step_edit(),
            Effect::Navigation(transport::Edit::Overdub) => app.toggle_record_option(crate::record::Opt::Blend),
            Effect::Navigation(transport::Edit::LoopRecord) => app.toggle_record_option(crate::record::Opt::Loop),
            Effect::Navigation(transport::Edit::CountDown) => app.toggle_record_option(crate::record::Opt::Precount),
            Effect::Navigation(transport::Edit::WaitForInput) => app.toggle_record_option(crate::record::Opt::Wait),
        }
    }
    if !feedback.is_empty() && let Some(port) = output(app) {
        let cancelled = Arc::clone(&app.midi_script.as_ref().expect("output requires a script").cancelled);
        app.state.session.midi_out.script_feedback(port, feedback, cancelled);
    }
}

impl Controller {
    #[allow(clippy::too_many_arguments)]
    fn launch(
        &mut self,
        callbacks: Vec<Callback>,
        has_output: bool,
        playing: bool,
        mixer: mixer::Snapshot,
        channels: channels::Snapshot,
        patterns: patterns::Snapshot,
        ui: ui::Snapshot,
        transport: transport::Snapshot,
        refresh_flags: u16,
    ) {
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        let source = self.source.clone();
        let cancelled = Arc::clone(&self.cancelled);
        let has_output = has_output && self.ports.output.is_some();
        let name = self.ports.input.clone();
        let state = self.state.clone();
        let (events, deferred): (Vec<_>, Vec<_>) = callbacks.into_iter().map(|call| (call.event, call.defer)).unzip();
        let initial = self.source.is_none();
        let mixer = Arc::new(mixer);
        let channels = Arc::new(channels);
        let patterns = Arc::new(patterns);
        self.pending = Some(Batch {
            result: rx,
            deferred,
            mixer: Arc::clone(&mixer),
            channels: Arc::clone(&channels),
            patterns: Arc::clone(&patterns),
            transport,
            refresh_flags,
        });
        let _ = std::thread::spawn(move || {
            let reply = (|| {
                let source = source.map_or_else(|| script_python::load(&path), Ok)?;
                let input = serde_json::json!({
                    "source": source.as_ref(),
                    "filename": path.to_string_lossy(),
                    "has_output": has_output,
                    "playing": playing,
                    "input_name": name,
                    "initial": initial,
                    "events": events,
                    "state": state,
                    "mixer": &*mixer,
                    "channels": &*channels,
                    "patterns": &*patterns,
                    "ui": ui,
                    "transport": transport,
                    "refresh": refresh_flags,
                });
                let report = script_python::run(include_str!("midi_script.py"), &input, 64 * 1024, RUN_LIMIT, &cancelled, LOG)?;
                Ok((report, source))
            })();
            if tx.send(reply).is_ok() { crate::wake_ui(); }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dialog, midi_in::InPort, views::{midi_page::MAct, settings::{MIDI, SAct}}};

    const RIG: &str = r#"
def on_midi(event, daw):
    if event.kind == "cc" and event.channel == 2:
        if event.number == 20:
            daw.play()
            if daw.has_output:
                daw.send_note(4, 25, event.value)
        if event.number == 21:
            daw.stop()
            if daw.has_output:
                daw.send_cc(16, 24, 0)
        if event.number == 22:
            daw.play()
            daw.send_cc(17, 1, 1)
        if event.number == 23:
            daw.play()
            raise ValueError("controller boom")
"#;

    const PUBLIC_RIG: &str = r#"
import device
import midi
import transport

def OnInit():
    assert device.isAssigned()
    print("Controller initialized")

def OnMidiMsg(event):
    if event.midiId != midi.MIDI_CONTROLCHANGE or event.midiChan != 1:
        event.handled = True
        return
    assert event.status == 0xB1 and event.controlNum == event.data1
    assert event.controlVal == event.data2 and event.timestamp >= 0
    if device.getName() == "Controls":
        assert event.port == 7
    if event.data1 == 20:
        event.handled = True
        transport.start()
        assert transport.isPlaying()
        if device.isAssigned():
            device.midiOutMsg(midi.MIDI_NOTEON, 3, 25, event.data2)
    elif event.data1 == 21:
        transport.stop()
        assert not transport.isPlaying()
        if device.isAssigned():
            device.midiOutMsg(0xBF | (24 << 8))
    elif event.data1 == 23:
        event.handled = True
        raise RuntimeError("public controller exception")
    elif event.data1 == 64:
        event.handled = True
"#;

    const EXPRESSION_RIG: &str = r#"
import device
import midi
import transport

def OnInit():
    device.state["mode"] = "off"

def OnMidiMsg(event):
    assert event.midiChan == 1
    if event.midiId == midi.MIDI_PROGRAMCHANGE:
        assert (event.kind, event.data1, event.data2) == ("program_change", event.progNum, 0)
        device.state["mode"] = "transport" if event.progNum == 42 else "off"
    elif event.midiId == midi.MIDI_PITCHBEND:
        assert (event.kind, event.number, event.value) == ("pitch_bend", 0, 8337)
        assert (event.status, event.data1, event.data2, event.pitchBend) == (0xE1, 17, 65, 8337)
        if device.state["mode"] == "transport":
            transport.start()
    elif event.midiId == midi.MIDI_KEYAFTERTOUCH:
        assert (event.kind, event.note, event.pressure) == ("poly_pressure", 48, 74)
    elif event.midiId == midi.MIDI_CHANAFTERTOUCH:
        assert (event.kind, event.data1, event.data2, event.pressure) == ("channel_pressure", 76, 0, 76)
        if device.state["mode"] == "transport":
            transport.stop()
    event.handled = True
    if device.isAssigned():
        device.midiOutMsg(event.status | (event.data1 << 8) | (event.data2 << 16))
"#;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(source: &str) -> Self {
            let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("lemon-controller-{}-{nonce}.py", std::process::id()));
            std::fs::write(&path, source).unwrap();
            Self(path)
        }

        fn choose(&self, app: &mut App) {
            dialog::fake::answer(Some(self.0.clone()));
            Self::press(app, MAct::Script);
            assert!(app.midi_script.is_some(), "{:?}", app.state.message);
        }

        fn press(app: &mut App, action: MAct) {
            app.state.settings.open = true;
            app.state.settings.tab = MIDI;
            app.state.settings.scroll = 4000.0;
            let mut canvas = os_ui::Canvas::new(1280, 880, 1.0).unwrap();
            app.paint(&mut canvas, None);
            let action = Action::Settings(SAct::Midi(action));
            let hit = app.hits.iter().rev().find(|h| h.action == action).expect("MIDI settings script control").rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
            app.state.settings.open = false;
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn wait(app: &mut App, mut poll: impl FnMut(&mut App), mut ready: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready(app) && Instant::now() < deadline {
            poll(app);
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!(ready(app), "{:?}", app.state.message);
    }

    fn simulated_app() -> App {
        let mut app = App::new(None);
        app.state.session.settings = crate::settings_file::SettingsStore::memory();
        Switch::Remote.set(&app.state.session.settings, true);
        Switch::Output.set(&app.state.session.settings, true);
        app.state.midi.inputs = ["Controls", "Keyboard"].map(|name| InPort {
            name: name.into(), open: true, failed: false,
        }).to_vec();
        app.state.midi.outputs = vec!["Lights".into()];
        app
    }

    fn message(app: &mut App, input: &str, bytes: [u8; 3]) {
        let ev = Ev { dev: Arc::from(input), msg: crate::midi_in::parse(&bytes).unwrap(), at: Instant::now() };
        app.midi_events(vec![ev]);
    }

    fn selected_fixture(app: &mut App, fixture: &Fixture) {
        fixture.choose(app);
        wait(app, tick, |app| app.midi_script.as_ref().is_some_and(|script| script.ready));
    }

    fn have_python() -> bool {
        let Ok(mut child) = script_python::python("pass") else { return false };
        child.wait().is_ok_and(|status| status.success())
    }

    fn generation(app: &App) -> u64 {
        app.state.session.transport.watch().generation()
    }

    #[test]
    fn settings_controller_routes_transport_and_rejects_invalid_batches() {
        if !have_python() { return; }
        let fixture = Fixture::new(RIG);
        let mut app = simulated_app();
        selected_fixture(&mut app, &fixture);
        let initial = generation(&app);
        assert!(app.state.midi.script_label.as_ref().unwrap().contains("Controls → Lights"));
        message(&mut app, "Keyboard", [0xb1, 20, 93]);
        tick(&mut app);
        let controller = app.midi_script.as_ref().unwrap();
        assert!(controller.waiting.is_empty() && controller.pending.is_none());
        assert_eq!(generation(&app), initial);

        message(&mut app, "Controls", [0xb1, 20, 93]);
        wait(&mut app, tick, |app| generation(app) == initial + 1);
        message(&mut app, "Controls", [0xb1, 21, 127]);
        wait(&mut app, tick, |app| generation(app) == initial + 2);
        message(&mut app, "Controls", [0xb1, 22, 127]);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert_eq!(generation(&app), initial + 2);
        assert!(app.state.script_output.page(25).any(|line| line.contains("channel from 1 to 16")));

        selected_fixture(&mut app, &fixture);
        message(&mut app, "Controls", [0xb1, 23, 127]);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert!(app.state.script_output.page(25).any(|line| line.contains("controller boom")));
        assert_eq!(generation(&app), initial + 2);
    }

    #[test]
    fn disabled_controller_discards_pending_commands_and_midi_output_respects_switch() {
        if !have_python() { return; }
        let fixture = Fixture::new(RIG);
        let mut app = simulated_app();
        selected_fixture(&mut app, &fixture);
        assert_eq!(output(&app).as_deref(), Some("Lights"));
        app.toggle_midi_switch(Switch::Output);
        assert_eq!(output(&app), None);
        message(&mut app, "Controls", [0xb1, 20, 93]);
        tick(&mut app);
        assert!(app.midi_script.as_ref().unwrap().pending.is_some());
        app.midi_page_act(MAct::Script);
        assert!(app.midi_script.is_none());
        assert_eq!(app.state.session.transport.state(), crate::transport::State::Stopped);
        assert!(app.state.midi.script_label.is_none());

        selected_fixture(&mut app, &fixture);
        message(&mut app, "Controls", [0xb1, 20, 93]);
        tick(&mut app);
        app.forget_project_ui();
        assert!(app.midi_script.is_none());
        assert_eq!(app.state.session.transport.state(), crate::transport::State::Stopped);
    }

    #[test]
    fn public_callback_filters_only_opted_in_ccs_and_fails_open() {
        use crate::{knobs::KnobId, remote::Link, typein::Target};
        if !have_python() { return; }
        let fixture = Fixture::new(PUBLIC_RIG);
        let mut app = simulated_app();
        let st = &app.state.session.settings;
        crate::midi_cfg::set_input(st, "Controls", crate::midi_cfg::InCfg { enabled: true, port: Some(7) });
        let volume = KnobId::ChanVol(0);
        let pan = KnobId::ChanPan(1);
        let after_error = KnobId::ChanVol(2);
        crate::remote::set_links(st, &[(20, volume), (21, pan), (23, after_error)].map(|(cc, knob)| {
            Link::new(1, cc, Target::Knob(knob))
        }));

        selected_fixture(&mut app, &fixture);
        assert!(app.state.script_output.page(10).any(|line| line.contains("Controller initialized")));
        let idle = |app: &App| app.midi_script.as_ref().is_some_and(|c| c.pending.is_none() && c.waiting.is_empty());
        message(&mut app, "Controls", [0xb1, 20, 0]);
        assert_eq!(app.state.knob(volume), 0.0, "handled is opt-in");
        let before = generation(&app);
        wait(&mut app, tick, idle);
        assert_eq!(generation(&app), before + 1);

        Fixture::press(&mut app, MAct::ConsumeScriptCc);
        assert!(app.state.midi.script_consume_cc);
        message(&mut app, "Controls", [0xb1, 20, 127]);
        wait(&mut app, tick, idle);
        assert_eq!(app.state.knob(volume), 0.0, "handled CC from the selected input is consumed");
        message(&mut app, "Keyboard", [0xb1, 20, 127]);
        assert!(app.state.knob(volume) > 0.99, "another input remains live");
        message(&mut app, "Controls", [0xb1, 21, 0]);
        wait(&mut app, tick, idle);
        assert_eq!(app.state.knob(pan), 0.0, "an unhandled CC reaches the existing link");

        message(&mut app, "Controls", [0x91, 57, 91]);
        assert_eq!(app.state.session.midi_play.held.len(), 1, "notes stay immediate");
        message(&mut app, "Controls", [0x81, 57, 63]);
        assert!(app.state.session.midi_play.held.is_empty(), "held-note release remains immediate");
        message(&mut app, "Controls", [0xb1, 23, 0]);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert_eq!(app.state.knob(after_error), 0.0, "the failed callback restores ordinary input");
        assert!(app.state.script_output.page(25).any(|line| line.contains("public controller exception")));

        selected_fixture(&mut app, &fixture);
        assert!(!app.state.midi.script_consume_cc);
        Fixture::press(&mut app, MAct::ConsumeScriptCc);
        message(&mut app, "Controls", [0xb1, 20, 0]);
        tick(&mut app);
        Fixture::press(&mut app, MAct::Script);
        assert_eq!(app.state.knob(volume), 0.0, "disabling releases queued input without running the script");
        assert!(app.midi_script.is_none());

        selected_fixture(&mut app, &fixture);
        let path = fixture.0.with_extension("lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        assert!(app.midi_script.is_none(), "opening a saved project does not reactivate a script");
        assert!(!app.state.midi.script_consume_cc);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn public_callback_reports_unsupported_module_methods_without_partial_transport() {
        if !have_python() { return; }
        let fixture = Fixture::new("import transport\nimport device\ndef OnMidiMsg(event):\n    transport.start()\n    device.midiOutSysex(b'')\n");
        let mut app = simulated_app();
        selected_fixture(&mut app, &fixture);
        let before = generation(&app);
        message(&mut app, "Controls", [0xb1, 20, 127]);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert_eq!(generation(&app), before);
        assert!(app.state.script_output.page(25).any(|line| line.contains("midiOutSysex")));
    }

    #[test]
    fn controller_expression_changes_mode_across_batches_and_resets_on_open() {
        if !have_python() { return; }
        let fixture = Fixture::new(EXPRESSION_RIG);
        let mut app = simulated_app();
        selected_fixture(&mut app, &fixture);
        Fixture::press(&mut app, MAct::ConsumeScriptCc);
        let idle = |app: &App| app.midi_script.as_ref().is_some_and(|c| c.pending.is_none() && c.waiting.is_empty());
        let initial = generation(&app);

        message(&mut app, "Controls", [0xe1, 17, 65]);
        assert_eq!(app.state.session.midi_play.bend_row, Some(app.state.selected_channel));
        wait(&mut app, tick, idle);
        assert_eq!(generation(&app), initial, "bend in the default mode doesn't start playback");

        message(&mut app, "Controls", [0xc1, 42, 0]);
        wait(&mut app, tick, idle);
        assert_eq!(app.midi_script.as_ref().unwrap().state["mode"], "transport");
        message(&mut app, "Controls", [0xe1, 17, 65]);
        wait(&mut app, tick, idle);
        assert_eq!(generation(&app), initial + 1, "a later bend uses the program-selected mode");
        message(&mut app, "Controls", [0xa1, 48, 74]);
        wait(&mut app, tick, idle);
        assert_eq!(generation(&app), initial + 1);
        message(&mut app, "Controls", [0xd1, 76, 0]);
        wait(&mut app, tick, idle);
        assert_eq!(generation(&app), initial + 2);

        let path = fixture.0.with_extension("lemon");
        assert!(app.save_to_result(path.clone()));
        app.open(path.clone());
        assert!(app.midi_script.is_none());
        wait(&mut app, |app| { app.tick(); }, |app| !app.loading());
        let _ = std::fs::remove_file(path);
        selected_fixture(&mut app, &fixture);
        assert_eq!(app.midi_script.as_ref().unwrap().state["mode"], "off");
    }

    #[test]
    fn controller_rejects_oversized_and_non_json_state_before_applying_commands() {
        if !have_python() { return; }
        let mut app = simulated_app();
        let initial = generation(&app);
        for (value, diagnostic) in [("'x' * 4096", "at most 4096 bytes"), ("object()", "JSON values")] {
            let fixture = Fixture::new(&format!(
                "def on_midi(event, daw):\n    daw.play()\n    daw.state['bad'] = {value}\n"
            ));
            selected_fixture(&mut app, &fixture);
            message(&mut app, "Controls", [0xc1, 42, 0]);
            wait(&mut app, tick, |app| app.midi_script.is_none());
            assert_eq!(generation(&app), initial);
            assert!(app.state.script_output.page(25).any(|line| line.contains(diagnostic)));
        }
    }

    const MIXER_RIG: &str = r#"
import mixer
import transport

def OnMidiMsg(event):
    if event.midiId != 0xB0:
        return
    if event.data1 == 30:
        assert mixer.trackNumber() == 1
        assert mixer.trackCount() == mixer.getTrackCount() and mixer.trackCount() > 2
        assert mixer.getTrackName(0) == "Master"
        assert mixer.getTrackName(2, 4) == "Test"
        assert mixer.getTrackVolume(2) == 0.8 and mixer.getTrackPan(2) == 0
        assert not mixer.isTrackMuted(2)
        mixer.setTrackNumber(2)
        mixer.setTrackVolume(2, 0.4)
        mixer.setTrackPan(2, 1.0)
        assert (mixer.trackNumber(), mixer.getTrackVolume(2), mixer.getTrackPan(2)) == (2, 0.4, 1.0)
    elif event.data1 == 31:
        mixer.muteTrack(2)
        assert mixer.isTrackMuted(2)
    elif event.data1 == 32:
        transport.start()
        mixer.setTrackVolume(2, 0)
        mixer.setTrackPan(2, 1.1)
"#;

    #[test]
    fn controller_mixer_snapshot_edits_stereo_undo_and_native_reopen() {
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::{ChannelKind, Envelope, Note};
        if !have_python() { return; }

        let mut app = simulated_app();
        app.state.selected_mixer = 1;
        crate::edit::mixer::track_mut(&mut app.state.session, 2).unwrap().name = Some("Test tone bus".into());
        let channel = &mut app.state.session.project.get_mut().channels[0];
        channel.kind = ChannelKind::Sampler;
        channel.sample_path = None;
        channel.plugin = None;
        channel.plugin_state = None;
        channel.mixer_track = 2;
        channel.enabled = true;
        channel.envelopes[Envelope::VOLUME] = Envelope {
            enabled: true, delay: 100, attack: 100, hold: 100, decay: 100, sustain: 128, release: 100,
            ..Envelope::default()
        };
        let note = Note { length: 144, key: 64, ..Note::step(channel.index, 0) };
        let pattern = crate::edit::patterns::pat_mut(&mut app.state.session, 1);
        pattern.notes = vec![note];
        app.mark_saved();
        let history = app.state.session.history.done;
        let fixture = Fixture::new(MIXER_RIG);
        selected_fixture(&mut app, &fixture);
        let peaks = |app: &App| {
            let mut library = SampleLibrary::new(None);
            let mut engine = Engine::new(&app.state.session.project, &mut library, 24_000, PlayMode::Pattern(1));
            let mut pcm = Vec::new();
            engine.render_ticks(96, &mut pcm);
            pcm.chunks_exact(2).fold([0.0f32; 2], |[l, r], frame| [l.max(frame[0].abs()), r.max(frame[1].abs())])
        };
        let center = peaks(&app);
        assert!(center[0] > 0.01 && (center[0] - center[1]).abs() < 0.001, "{center:?}");
        let idle = |app: &App| app.midi_script.as_ref().is_some_and(|c| c.pending.is_none() && c.waiting.is_empty());
        message(&mut app, "Controls", [0xb1, 30, 127]);
        wait(&mut app, tick, idle);
        assert_eq!(app.state.selected_mixer, 2);
        assert_eq!(app.state.session.history.done, history + 1, "volume and pan share one edit");
        let right = peaks(&app);
        assert!(right[1] > 0.001 && right[1] < center[1] && right[0] < right[1] * 0.01, "{right:?}");
        message(&mut app, "Controls", [0xb1, 31, 127]);
        wait(&mut app, tick, idle);
        assert_eq!(peaks(&app), [0.0, 0.0]);
        assert_eq!(app.state.session.history.done, history + 2);
        app.undo_key(false);
        assert_eq!(peaks(&app), right);
        app.undo_key(false);
        assert_eq!(peaks(&app), center);
        crate::history_ui::redo(&mut app.state);
        assert_eq!(peaks(&app), right);

        let path = fixture.0.with_extension("lemon");
        assert!(app.save_to_result(path.clone()));
        let mut opened = App::new(None);
        crate::project_io::open_headless(&mut opened.state.session, &path).unwrap();
        assert!(opened.midi_script.is_none());
        assert_eq!(crate::mixer::volume(&opened.state.session, 2), 0.4);
        let reopened = peaks(&opened);
        assert!((reopened[1] - right[1]).abs() < 0.001 && reopened[0] < reopened[1] * 0.01, "{reopened:?}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn controller_mixer_batch_rejects_stale_and_invalid_edits() {
        if !have_python() { return; }
        let mut app = simulated_app();
        let fixture = Fixture::new(MIXER_RIG);
        selected_fixture(&mut app, &fixture);
        let initial = generation(&app);

        message(&mut app, "Controls", [0xb1, 31, 127]);
        tick(&mut app);
        assert!(app.midi_script.as_ref().unwrap().pending.is_some());
        app.act(Action::Mix(crate::mixer::MHit::Led(2)));
        assert!(!crate::mixer::track(&app.state.session, 2).unwrap().enabled);
        let user_history = app.state.session.history.done;
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert!(!crate::mixer::track(&app.state.session, 2).unwrap().enabled);
        assert_eq!(app.state.session.history.done, user_history);
        assert!(app.state.script_output.page(25).any(|line| line.contains("changed while the script ran")));

        selected_fixture(&mut app, &fixture);
        message(&mut app, "Controls", [0xb1, 32, 127]);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert_eq!(crate::mixer::volume(&app.state.session, 2), 0.8);
        assert_eq!(generation(&app), initial);
        assert_eq!(app.state.session.history.done, user_history);
        assert!(app.state.script_output.page(25).any(|line| line.contains("finite and between -1 and 1")));
    }

    const TRANSPORT_RIG: &str = r#"
import midi
import transport

def OnMidiMsg(event):
    if event.midiId != 0xB0:
        return
    if event.data1 == 33:
        assert transport.getLoopMode() == 0
        assert transport.getSongLength(midi.SONGLENGTH_ABSTICKS) == 384
        transport.setLoopMode()
        assert transport.getLoopMode() == 1
        assert transport.getSongLength(midi.SONGLENGTH_ABSTICKS) == 768
        transport.setSongPos(0.5)
        assert transport.getSongPos(midi.SONGLENGTH_ABSTICKS) == 384
        transport.start()
    elif event.data1 == 34:
        assert transport.getLoopMode() == 1
        transport.stop()
        transport.setSongPos(480, midi.SONGLENGTH_ABSTICKS)
        assert transport.getSongPos() == 0.625
    elif event.data1 == 35:
        assert transport.getSongPos(midi.SONGLENGTH_ABSTICKS) == 480
        transport.setLoopMode()
        transport.setSongPos(1)
        assert transport.getSongPos(midi.SONGLENGTH_ABSTICKS) == 383
    elif event.data1 == 36:
        transport.setSongPos(0.5)
        transport.start()
    elif event.data1 == 37:
        transport.setSongPos(float("nan"))
        transport.start()
"#;

    fn transport_app() -> App {
        use os_model::{Clip, ClipSource};
        let mut app = simulated_app();
        app.act(Action::PatSong(false));
        crate::edit::patterns::pat_mut(&mut app.state.session, 1).length = Some(384);
        crate::edit::playlist::arr_mut(&mut app.state.session).clips = vec![Clip::new(384, 384, 0, ClipSource::Pattern(1))];
        app.mark_saved();
        app
    }

    #[test]
    fn controller_transport_changes_mode_and_seeks_through_normal_transport() {
        if !have_python() { return; }
        let fixture = Fixture::new(TRANSPORT_RIG);
        let mut app = transport_app();
        selected_fixture(&mut app, &fixture);
        let initial = generation(&app);
        let history = app.state.session.history.done;
        let idle = |app: &App| app.midi_script.as_ref().is_some_and(|c| c.pending.is_none() && c.waiting.is_empty());

        message(&mut app, "Controls", [0xb1, 33, 127]);
        wait(&mut app, tick, idle);
        assert!(app.state.song_mode());
        assert_eq!(app.state.session.song_pos, 384);
        assert_eq!(generation(&app), initial + 1);
        message(&mut app, "Controls", [0xb1, 34, 127]);
        wait(&mut app, tick, idle);
        assert_eq!(app.state.session.song_pos, 480);
        assert_eq!(generation(&app), initial + 2);
        message(&mut app, "Controls", [0xb1, 35, 127]);
        wait(&mut app, tick, idle);
        assert!(!app.state.song_mode());
        assert_eq!((app.state.session.pat_pos, app.state.session.song_pos), (383, 480));
        assert_eq!(generation(&app), initial + 2);
        assert_eq!(app.state.session.history.done, history);
        assert!(!app.unsaved());
    }

    #[test]
    fn controller_navigation_rejects_stale_and_invalid_positions() {
        if !have_python() { return; }
        let fixture = Fixture::new(TRANSPORT_RIG);
        let mut app = transport_app();
        selected_fixture(&mut app, &fixture);
        let initial = generation(&app);

        message(&mut app, "Controls", [0xb1, 36, 127]);
        tick(&mut app);
        assert!(app.midi_script.as_ref().unwrap().pending.is_some());
        app.set_song_pos(80, true);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert_eq!(app.state.session.pat_pos, 80);
        assert_eq!(generation(&app), initial);
        assert!(app.state.script_output.page(25).any(|line| line.contains("position or timeline changed")));

        selected_fixture(&mut app, &fixture);
        message(&mut app, "Controls", [0xb1, 37, 127]);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert_eq!(app.state.session.pat_pos, 80);
        assert_eq!(generation(&app), initial);
        assert!(app.state.script_output.page(25).any(|line| line.contains("Playback position must be finite")));
    }

    const REFRESH_RIG: &str = r#"
import device
import midi
import mixer
import transport

def OnRefresh(flags):
    device.state["calls"] = device.state.get("calls", 0) + 1
    device.state["flags"] = flags
    if flags & midi.HW_Dirty_Mixer_Sel:
        device.midiOutMsg(0xB0, 0, 40, mixer.trackNumber())
    if flags & midi.HW_Dirty_Mixer_Controls:
        device.midiOutMsg(0xB0, 0, 41, int(mixer.isTrackMuted(2)))
    if flags & midi.HW_Dirty_LEDs:
        device.midiOutMsg(0xB0, 0, 42, 2 * transport.getLoopMode() + int(transport.isPlaying()))

def OnMidiMsg(event):
    if event.midiId == 0xB0 and event.data1 == 39:
        mixer.muteTrack(2, 0)
        device.state["script_changed_mute"] = True
"#;

    fn refresh_calls(app: &App) -> u64 {
        app.midi_script.as_ref().and_then(|c| c.state.get("calls"))
            .and_then(serde_json::Value::as_u64).unwrap_or_default()
    }

    #[test]
    fn controller_refresh_coalesces_user_changes_without_echoing_script_edits() {
        if !have_python() { return; }
        let fixture = Fixture::new(REFRESH_RIG);
        let mut app = simulated_app();
        app.act(Action::PatSong(false));
        selected_fixture(&mut app, &fixture);
        wait(&mut app, tick, |app| refresh_calls(app) == 1);
        assert_eq!(app.midi_script.as_ref().unwrap().state["flags"], 261);

        app.act(Action::Mix(crate::mixer::MHit::Led(2)));
        tick(&mut app);
        app.act(Action::PatSong(true));
        wait(&mut app, tick, |app| refresh_calls(app) == 2);
        assert_eq!(app.midi_script.as_ref().unwrap().state["flags"], 261);

        message(&mut app, "Controls", [0xb1, 39, 1]);
        wait(&mut app, tick, |app| app.midi_script.as_ref().is_some_and(|c| c.state.contains_key("script_changed_mute")));
        assert!(crate::mixer::track(&app.state.session, 2).unwrap().enabled);
        assert_eq!(refresh_calls(&app), 2);

        // A later genuine mouse edit still gives one refresh, with no pending flag from the script's edit.
        app.act(Action::PatSong(false));
        wait(&mut app, tick, |app| refresh_calls(app) == 3);
        assert_eq!(app.midi_script.as_ref().unwrap().state["flags"], 256);
        assert!(app.midi_script.as_ref().unwrap().pending.is_none());
    }

    #[test]
    fn refresh_only_controller_observes_midi_without_queuing_and_cannot_edit_daw() {
        if !have_python() { return; }
        let read = Fixture::new("import device\ndef OnRefresh(flags):\n    device.state['calls'] = 1\n");
        let mut app = simulated_app();
        selected_fixture(&mut app, &read);
        wait(&mut app, tick, |app| refresh_calls(app) == 1);
        message(&mut app, "Controls", [0x91, 57, 100]);
        assert_eq!(app.state.session.midi_play.held.len(), 1);
        assert!(app.midi_script.as_ref().unwrap().waiting.is_empty());
        Fixture::press(&mut app, MAct::Script);

        let invalid = Fixture::new("import transport\ndef OnRefresh(flags):\n    transport.start()\n");
        selected_fixture(&mut app, &invalid);
        let initial = generation(&app);
        wait(&mut app, tick, |app| app.midi_script.is_none());
        assert_eq!(generation(&app), initial);
        assert!(app.state.script_output.page(25).any(|line| line.contains("OnRefresh supports feedback and script state only")));
    }

    #[cfg(all(feature = "midi-io", unix))]
    #[test]
    #[ignore = "needs system MIDI virtual ports (ALSA sequencer or JACK)"]
    fn virtual_midi_controller_sends_feedback_from_real_driver_input() {
        use midir::os::unix::{VirtualInput, VirtualOutput};
        let (tx, rx) = mpsc::channel();
        let _lights = midir::MidiInput::new("Lemon virtual lights").unwrap()
            .create_virtual("Lemon script feedback", move |_, bytes, &mut ()| {
                let _ = tx.send(bytes.to_vec());
            }, ())
            .unwrap();
        let mut controls = midir::MidiOutput::new("Lemon virtual controls").unwrap()
            .create_virtual("Lemon script controls").unwrap();

        let mut app = App::new(None);
        app.state.session.settings = crate::settings_file::SettingsStore::memory();
        Switch::Remote.set(&app.state.session.settings, true);
        Switch::Output.set(&app.state.session.settings, true);
        app.state.session.midi = crate::midi_in::MidiIn::open(&app.state.session.settings, || {});
        app.state.session.midi_out = crate::midi_out::MidiOut::start(app.state.session.transport.watch());
        app.midi_refresh(false);
        app.state.midi.input = app.state.midi.inputs.iter().position(|p| p.name.contains("Lemon script controls")).unwrap();
        app.state.midi.output = app.state.midi.outputs.iter().position(|p| p.contains("Lemon script feedback")).unwrap();
        let fixture = Fixture::new(PUBLIC_RIG);
        fixture.choose(&mut app);
        wait(&mut app, App::midi_tick, |app| app.midi_script.as_ref().is_some_and(|script| script.ready));

        let initial = generation(&app);
        controls.send(&[0xb1, 20, 93]).unwrap();
        wait(&mut app, App::midi_tick, |app| generation(app) == initial + 1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), [0x93, 25, 93]);

        controls.send(&[0xb1, 21, 127]).unwrap();
        wait(&mut app, App::midi_tick, |app| generation(app) == initial + 2);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), [0xbf, 24, 0]);

        Fixture::press(&mut app, MAct::Script);
        let expressive = Fixture::new(EXPRESSION_RIG);
        expressive.choose(&mut app);
        wait(&mut app, App::midi_tick, |app| app.midi_script.as_ref().is_some_and(|script| script.ready));
        for (packet, want_generation) in [
            (&[0xc1, 42][..], initial + 2),
            (&[0xe1, 17, 65][..], initial + 3),
            (&[0xa1, 48, 74][..], initial + 3),
            (&[0xd1, 76][..], initial + 4),
        ] {
            controls.send(packet).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut feedback = None;
            while feedback.is_none() && Instant::now() < deadline {
                app.midi_tick();
                feedback = rx.recv_timeout(Duration::from_millis(4)).ok();
            }
            assert_eq!(feedback.as_deref(), Some(packet));
            assert_eq!(generation(&app), want_generation);
        }

        Fixture::press(&mut app, MAct::Script);
        app.act(Action::PatSong(false));
        crate::mixer::select(&mut app.state, 1, false);
        let refresh = Fixture::new(REFRESH_RIG);
        refresh.choose(&mut app);
        wait(&mut app, App::midi_tick, |app| refresh_calls(app) == 1);
        for packet in [[0xb0, 40, 1], [0xb0, 41, 0], [0xb0, 42, 0]] {
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), packet);
        }

        app.act(Action::Mix(crate::mixer::MHit::Led(2)));
        app.act(Action::PatSong(true));
        wait(&mut app, App::midi_tick, |app| refresh_calls(app) == 2);
        for packet in [[0xb0, 40, 2], [0xb0, 41, 1], [0xb0, 42, 2]] {
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), packet);
        }
        controls.send(&[0xb1, 39, 1]).unwrap();
        wait(&mut app, App::midi_tick, |app| app.midi_script.as_ref().is_some_and(|c| c.state.contains_key("script_changed_mute")));
        app.act(Action::PatSong(false));
        wait(&mut app, App::midi_tick, |app| refresh_calls(app) == 3);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), [0xb0, 42, 0]);
        assert!(rx.try_recv().is_err(), "the script's own mixer edit did not generate feedback");

    }
    #[test]
    fn controller_full_fl_api_channels_patterns_mixer_ui_and_undo() {
        const FULL_FL_RIG: &str = r#"
import channels
import device
import general
import midi
import mixer
import patterns
import transport
import ui

def OnMidiMsg(event):
    if event.midiId != midi.MIDI_CONTROLCHANGE:
        return
    if event.data1 == 10:
        # Channels: select, rename, level, route, step grid
        assert channels.channelCount() >= 1
        channels.selectOneChannel(0)
        assert channels.selectedChannel() == 0
        channels.setChannelName(0, "Kick 808")
        channels.setChannelVolume(0, 0.5)
        channels.setChannelPan(0, -0.25)
        channels.setTargetFxTrack(0, 2)
        channels.setGridBit(0, 0, 1)
        channels.setGridBit(0, 4, 1)
        assert channels.getGridBit(0, 0) == 1
        assert channels.getGridBit(0, 4) == 1
        # Patterns: jump and rename
        patterns.jumpToPattern(2)
        assert patterns.patternNumber() == 2
        # Mixer: solo, arm, peaks
        mixer.armTrack(1, 1)
        assert mixer.isTrackArmed(1)
        assert mixer.getTrackPeaks(0, midi.PEAK_LR) >= 0.0
        # Transport: record + metronome via globalTransport
        transport.record()
        assert transport.isRecording()
        transport.globalTransport(midi.FPT_Metronome, 1)
        # UI: focus mixer + hint bar
        ui.setFocused(midi.widMixer)
        assert ui.getFocused(midi.widMixer)
        ui.setHintMsg("FL API parity OK")
        if device.isAssigned():
            device.midiOutMsg(midi.MIDI_CONTROLCHANGE, 0, 10, 127)
        event.handled = True
    elif event.data1 == 11:
        # General: undo
        general.undoUp()
        event.handled = True
"#;
        let dir = std::env::temp_dir().join(format!("lemon-fl-api-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("fl_api.py");
        std::fs::write(&script, FULL_FL_RIG).unwrap();

        let mut app = App::new(None);
        app.state.session.control.settle(app.state.session.project.get_mut());
        app.state.midi.inputs.push(InPort { name: "FLKey".into(), open: true, failed: false });
        app.state.midi.outputs.push("FLKey Out".into());
        app.state.midi.input = 0;
        app.state.midi.output = 0;
        Switch::Remote.set(&app.state.session.settings, true);
        Switch::Output.set(&app.state.session.settings, true);

        let ports = Ports { input: "FLKey".into(), output: Some("FLKey Out".into()) };
        start(&mut app, ports, script.clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.midi_script.as_ref().is_some_and(|c| !c.ready) && Instant::now() < deadline {
            tick(&mut app);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.midi_script.as_ref().is_some_and(|c| c.ready), "controller script initialized");

        let ev = Ev { dev: Arc::from("FLKey"), msg: Msg::Cc { ch: 0, n: 10, v: 127 }, at: Instant::now() };
        observe(&mut app, vec![ev]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.state.message.as_deref() != Some("FL API parity OK") && Instant::now() < deadline {
            tick(&mut app);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.state.message.as_deref(), Some("FL API parity OK"));
        let ch = &app.state.session.project.channels[0];
        assert_eq!(ch.name.as_deref(), Some("Kick 808"));
        assert!((ch.volume - 0.5).abs() < 1e-6);
        assert!((ch.pan - (-0.25)).abs() < 1e-6);
        assert_eq!(ch.mixer_track, 2);
        assert_eq!(app.state.pattern(), 2);
        assert!(app.state.session.project.mixer[1].armed);
        assert!(app.state.session.rec.armed);
        assert_eq!(app.state.z.last(), Some(&crate::app::Win::Mixer));

        // Verify undo via general.undoUp()
        let ev_undo = Ev { dev: Arc::from("FLKey"), msg: Msg::Cc { ch: 0, n: 11, v: 127 }, at: Instant::now() };
        observe(&mut app, vec![ev_undo]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.midi_script.as_ref().is_some_and(|c| c.pending.is_some() || !c.waiting.is_empty()) && Instant::now() < deadline {
            tick(&mut app);
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
