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
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Command {
    Play,
    Stop,
    TogglePlay,
    SendMessage { midi_id: u8, channel: u8, data1: u8, data2: u8 },
}

enum Effect {
    Play,
    Stop,
    TogglePlay,
    Send([u8; 3]),
}

impl Command {
    fn validate(self) -> Result<Effect, String> {
        Ok(match self {
            Self::Play => Effect::Play,
            Self::Stop => Effect::Stop,
            Self::TogglePlay => Effect::TogglePlay,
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
        path, source: None, ports, ready: false,
        pending: None, waiting: VecDeque::new(), cancelled: Arc::default(),
        consume_cc: false, state: Default::default(), port, opened: Instant::now(),
    };
    controller.launch(Vec::new(), output_enabled(app), playing(app));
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
    let Some(controller) = app.midi_script.as_mut().filter(|c| c.ready) else { return evs };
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
    let controller = app.midi_script.as_mut().expect("checked");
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
        controller.state = state;
        let batch = controller.pending.take().expect("checked");
        if !controller.ready {
            controller.source = Some(source);
            controller.ready = true;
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
        apply(app, effects);
        if !report.output.trim().is_empty() {
            app.append_script_output(LOG, &report.output);
        }
    }
    let playing = playing(app);
    let Some(controller) = &mut app.midi_script else { return };
    if controller.pending.is_none() && !controller.waiting.is_empty() {
        let events = controller.waiting.drain(..).collect();
        controller.launch(events, has_output, playing);
    }
}

fn leaf(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

fn apply(app: &mut App, effects: Vec<Effect>) {
    let mut feedback = Vec::new();
    for effect in effects {
        match effect {
            Effect::Play if app.state.session.transport.state() != crate::transport::State::Playing => app.act(Action::Play),
            Effect::Play => {}
            Effect::Stop => app.act(Action::Stop),
            Effect::TogglePlay => app.act(Action::Play),
            Effect::Send(bytes) => feedback.push(bytes),
        }
    }
    if !feedback.is_empty() && let Some(port) = output(app) {
        let cancelled = Arc::clone(&app.midi_script.as_ref().expect("output requires a script").cancelled);
        app.state.session.midi_out.script_feedback(port, feedback, cancelled);
    }
}

impl Controller {
    fn launch(&mut self, callbacks: Vec<Callback>, has_output: bool, playing: bool) {
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        let source = self.source.clone();
        let cancelled = Arc::clone(&self.cancelled);
        let has_output = has_output && self.ports.output.is_some();
        let name = self.ports.input.clone();
        let state = self.state.clone();
        let (events, deferred): (Vec<_>, Vec<_>) = callbacks.into_iter().map(|call| (call.event, call.defer)).unzip();
        let initial = self.source.is_none();
        self.pending = Some(Batch { result: rx, deferred });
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
    }
}
