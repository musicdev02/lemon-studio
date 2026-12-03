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
    time::Duration,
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
    pending: Option<Receiver<Result<(Report, Arc<str>), String>>>,
    waiting: VecDeque<Event>,
    cancelled: Arc<AtomicBool>,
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
    number: u8,
    value: u8,
}

impl Event {
    fn from_msg(msg: Msg) -> Option<Self> {
        let (kind, channel, number, value) = match msg {
            Msg::On { ch, key, vel } => ("note_on", ch, key, vel),
            Msg::Off { ch, key, vel } => ("note_off", ch, key, vel),
            Msg::Cc { ch, n, v } => ("cc", ch, n, v),
            _ => return None,
        };
        Some(Self { kind, channel: channel + 1, number, value })
    }
}

#[derive(Deserialize)]
struct Report {
    commands: Option<Vec<Command>>,
    output: String,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Command {
    Play,
    Stop,
    TogglePlay,
    SendCc { channel: u8, number: u8, value: u8 },
    SendNote { channel: u8, note: u8, velocity: u8, on: bool },
}

enum Effect {
    Play,
    Stop,
    TogglePlay,
    Send([u8; 3]),
}

impl Command {
    fn validate(self) -> Result<Effect, String> {
        let packet = |status: u8, channel: u8, n: u8, value: u8| {
            if !(1..=16).contains(&channel) || n > 127 || value > 127 {
                return Err("MIDI feedback requires a channel from 1 to 16 and data from 0 to 127".into());
            }
            Ok(Effect::Send([status | (channel - 1), n, value]))
        };
        Ok(match self {
            Self::Play => Effect::Play,
            Self::Stop => Effect::Stop,
            Self::TogglePlay => Effect::TogglePlay,
            Self::SendCc { channel, number, value } => return packet(0xb0, channel, number, value),
            Self::SendNote { channel, note, velocity, on } => return packet(if on { 0x90 } else { 0x80 }, channel, note, velocity),
        })
    }
}

pub(crate) fn choose_or_disable(app: &mut App) {
    if app.midi_script.is_some() {
        disable(app);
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
    let mut controller = Controller {
        path, source: None, ports, ready: false,
        pending: None, waiting: VecDeque::new(), cancelled: Arc::default(),
    };
    controller.launch(Vec::new(), output_enabled(app));
    app.state.midi.script_label = Some("Checking script…".into());
    app.midi_script = Some(controller);
    app.invalidate();
}

pub(crate) fn disable(app: &mut App) {
    app.midi_script = None;
    app.state.midi.script_label = None;
    app.invalidate();
}

fn fail(app: &mut App, error: String, output: &str) {
    disable(app);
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

pub(crate) fn observe(app: &mut App, evs: &[Ev]) {
    let Some(controller) = app.midi_script.as_mut().filter(|c| c.ready) else { return };
    let mut added = false;
    let mut overflow = false;
    for ev in evs.iter().filter(|ev| ev.dev.as_ref() == controller.ports.input) {
        let Some(event) = Event::from_msg(ev.msg) else { continue };
        if controller.waiting.len() < MAX_WAITING {
            controller.waiting.push_back(event);
            added = true;
        } else {
            overflow = true;
        }
    }
    if overflow {
        app.say("MIDI controller script queue is full. Extra messages were skipped".into());
    } else if added {
        // Drivers wake the app on input, but the next visual update must also receive the worker's response.
        app.invalidate();
    }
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
    if let Some(reply) = &controller.pending {
        let (report, source) = match reply.try_recv() {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => return fail(app, error, ""),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => return fail(app, "The Python worker stopped".into(), ""),
        };
        if let Some(error) = report.error {
            return fail(app, error, &report.output);
        }
        let Some(commands) = report.commands.filter(|commands| commands.len() <= MAX_COMMANDS) else {
            return fail(app, "Invalid MIDI controller commands".into(), &report.output);
        };
        let effects = match commands.into_iter().map(Command::validate).collect::<Result<Vec<_>, _>>() {
            Ok(effects) => effects,
            Err(error) => return fail(app, error, &report.output),
        };
        controller.pending = None;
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
        } else {
            apply(app, effects);
        }
        if !report.output.trim().is_empty() {
            app.append_script_output(LOG, &report.output);
        }
    }
    let Some(controller) = &mut app.midi_script else { return };
    if controller.pending.is_none() && !controller.waiting.is_empty() {
        let events = controller.waiting.drain(..).collect();
        controller.launch(events, has_output);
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
    fn launch(&mut self, events: Vec<Event>, has_output: bool) {
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        let source = self.source.clone();
        let cancelled = Arc::clone(&self.cancelled);
        let has_output = has_output && self.ports.output.is_some();
        self.pending = Some(rx);
        let _ = std::thread::spawn(move || {
            let reply = (|| {
                let source = source.map_or_else(|| script_python::load(&path), Ok)?;
                let input = serde_json::json!({
                    "source": source.as_ref(),
                    "filename": path.to_string_lossy(),
                    "has_output": has_output,
                    "events": events,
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
    use std::time::Instant;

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

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("lemon-controller-{}-{nonce}.py", std::process::id()));
            std::fs::write(&path, RIG).unwrap();
            Self(path)
        }

        fn choose(&self, app: &mut App) {
            dialog::fake::answer(Some(self.0.clone()));
            app.state.settings.open = true;
            app.state.settings.tab = MIDI;
            app.state.settings.scroll = 4000.0;
            let mut canvas = os_ui::Canvas::new(1280, 880, 1.0).unwrap();
            app.paint(&mut canvas, None);
            let action = Action::Settings(SAct::Midi(MAct::Script));
            let hit = app.hits.iter().rev().find(|h| h.action == action).expect("MIDI settings script button").rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
            assert!(app.midi_script.is_some(), "{:?}", app.state.message);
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
        let fixture = Fixture::new();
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
        let fixture = Fixture::new();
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
        let fixture = Fixture::new();
        fixture.choose(&mut app);
        wait(&mut app, App::midi_tick, |app| app.midi_script.as_ref().is_some_and(|script| script.ready));

        let initial = generation(&app);
        controls.send(&[0xb1, 20, 93]).unwrap();
        wait(&mut app, App::midi_tick, |app| generation(app) == initial + 1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), [0x93, 25, 93]);

        controls.send(&[0xb1, 21, 127]).unwrap();
        wait(&mut app, App::midi_tick, |app| generation(app) == initial + 2);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), [0xbf, 24, 0]);
    }
}
