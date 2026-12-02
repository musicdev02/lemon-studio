// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::one_click` (step 9: the session's side stays there).

#![allow(unused_imports)]
use crate::app::{Action, App, State};
use crate::session::{Session, View};
use crate::capture::{self, capture, Input, InputStream, Recorder};
use crate::playlist::{Cmd, Mark, PItem, Popup};
#[allow(unused_imports)]
use crate::one_click::*;

/// The menu (the button's, and TOOLS > One-click audio recording's submenu): the audio editor (which asks for the
/// input), then the inputs for the playlist.
pub fn items(_: &State) -> Vec<PItem> {
    let mut v = vec![PItem::new("Into the audio editor", Cmd::OneClickEditor)];
    v.extend(inputs(false));
    v
}

impl App {
    /// The microphone: stops a recording, else opens the menu under the button.
    pub fn one_click_button(&mut self) {
        self.host(finish_if_stopped);
        if self.state.session.audio_rec.as_ref().is_some_and(|r| !r.ending) {
            return self.act(Action::Stop);
        }
        let (x, y) = self.mouse;
        let (x, y) = self.top_hit(x, y).map_or((x, y), |h| (h.rect.x, h.rect.bottom() + 2.0));
        self.state.playlist.popup = Some(Popup { x, y, items: items(&self.state), sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    /// Into the audio editor: the inputs, at the cursor (as FL prompts for one).
    pub fn one_click_editor_prompt(&mut self) {
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items: inputs(true), sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    /// An input picked: records it from the song position, as Play from stopped with Record armed (spec §2); the take
    /// goes into the audio editor (`editor`) or the playlist.
    pub fn one_click_start(&mut self, input: Input, editor: bool) {
        self.host(finish_if_stopped);
        if self.state.session.audio_rec.as_ref().is_some_and(|r| !r.ending) {
            self.state.message = Some("Already recording audio".into());
            return self.invalidate();
        }
        capture::set_last_input(&self.state.session.settings, &input);
        if self.state.session.transport.playing() {
            self.act(Action::Stop);
        }
        let stream = if input.asio {
            None
        } else {
            match capture::open_input(&input.device) {
                Ok(s) => Some(s),
                Err(e) => {
                    self.state.message = Some(format!("Audio input: {e}"));
                    return self.invalidate();
                }
            }
        };
        if let Err(e) = self.one_click_begin(input, stream, editor) {
            self.state.message = Some(format!("Audio recording: {e}"));
            return self.invalidate();
        }
        if !self.state.song_mode() {
            self.act(Action::PatSong(true));
        }
        // Armed directly: the audio was the answer to "what to record".
        self.state.session.rec.armed = true;
        self.play_counted_if_armed();
        self.invalidate();
    }

    /// Starts taking in `input` into a new file (no playback: `one_click_start` plays).
    pub fn one_click_begin(&mut self, input: Input, stream: Option<InputStream>, editor: bool) -> Result<(), String> {
        let pos = self.state.session.song_pos;
        begin_in(&mut self.state.session, input, stream, editor, pos)
    }

    /// Every tick: the session's `tick_in`; a take for the audio editor goes there.
    pub fn one_click_tick(&mut self) {
        let lock = crate::playlist::brush_len(&self.state);
        let Some((path, dropped)) = self.host(|ses| tick_in(ses, lock)) else { return };
        let placed = self.take_to_editor(&path);
        self.state.message = Some(with_lost(placed, dropped));
        self.invalidate();
    }

    /// The take into Tesla on the master track: its first Tesla if that holds no sample, else a new one (spec:
    /// plugins/tesla/README.md "Recording into Tesla from Lemon Studio"). The file stays in `Recorded` either way.
    pub fn take_to_editor(&mut self, path: &std::path::Path) -> String {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let sample = match std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| tesla::wav::read(&b)) {
            Ok(s) => s,
            Err(e) => return format!("{name} could not be read: {e}"),
        };
        let text = path.to_string_lossy().into_owned();
        if self.tesla_for_recording(0, |s| {
            s.sample = sample;
            s.path = text;
        }) {
            format!("Recorded {name} into the audio editor")
        } else {
            let why = self.state.message.take().unwrap_or_default();
            format!("{why}: {name} is in the Recorded folder")
        }
    }
}

/// A stereo and a mono header per device with its inputs, each recording into the audio editor (`editor`) or the
/// playlist; the input picked last has a dot.
pub fn inputs(editor: bool) -> Vec<PItem> {
    let last = capture::last_input(&crate::settings_file::store());
    let mut v = Vec::new();
    let list = devices();
    for (device, asio, channels) in &list {
        if *channels == 0 {
            v.push(header(device.clone()));
            v.push(PItem::new("(no audio inputs)", Cmd::Nothing).off());
            continue;
        }
        let inputs = Input::of(device, *asio, *channels);
        for stereo in [true, false] {
            let group: Vec<&Input> = inputs.iter().filter(|i| i.stereo == stereo).collect();
            if group.is_empty() {
                continue;
            }
            v.push(header(format!("{device} - {}", if stereo { "stereo" } else { "mono" })));
            for i in group {
                v.push(PItem::new(i.label(), Cmd::OneClick(i.clone(), editor)).mark(Mark::Radio(last.as_ref() == Some(i))));
            }
        }
    }
    if list.is_empty() {
        v.push(PItem::new("(no audio inputs)", Cmd::Nothing).off());
    }
    v
}

fn header(label: String) -> PItem {
    let mut h = PItem::new(label, Cmd::Nothing);
    h.head = true;
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::menus::{submenu, TOOLS_MENU};

    /// The tests that record share the one input capture.
    static RECORDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn app() -> App {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        app
    }

    /// The menu: the audio editor, the device's stereo and mono inputs, the last pick dotted (spec §2).
    #[test]
    fn the_menu_lists_the_inputs() {
        let app = app();
        let labels = |v: &[PItem]| v.iter().map(|p| p.label.to_string()).collect::<Vec<_>>();
        let v = items(&app.state);
        assert_eq!(labels(&v), ["Into the audio editor", "Test ASIO - stereo", "In 1 - In 2", "Test ASIO - mono", "In 1", "In 2"]);
        assert!(v[0].enabled && v[0].cmd == Cmd::OneClickEditor && v[1].head && v[3].head);
        assert!(v.iter().all(|p| p.mark != Mark::Radio(true)), "nothing picked yet");
        capture::set_last_input(&crate::settings_file::store(), &Input { device: "Test ASIO".into(), asio: true, first: 1, stereo: false });
        let v = submenu(TOOLS_MENU, "Quick record").expect("TOOLS submenu")(&app.state);
        assert_eq!(v[5].mark, Mark::Radio(true), "In 2 dotted");
    }

    /// Into the audio editor: asks for the input, then the take goes into Tesla on the master track instead of the
    /// playlist, and its file stays in the Recorded folder (spec §2 "Into the audio editor").
    #[test]
    fn a_take_goes_into_the_audio_editor() {
        use crate::mixer::FxReq;
        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = app();
        app.state.session.plugins.effects = crate::plugins::builtin_effects();
        crate::playlist::run(&mut app, Cmd::OneClickEditor);
        let Some(Popup { items, .. }) = app.state.playlist.popup.take() else { panic!("no input menu") };
        assert!(items.iter().any(|i| matches!(&i.cmd, Cmd::OneClick(_, true))));
        assert!(items.iter().all(|i| !matches!(&i.cmd, Cmd::OneClick(_, false))));
        let channels = app.state.session.project.channels.len();
        let clips = app.state.session.project.arrangement().map_or(0, |a| a.clips.len());
        app.one_click_begin(Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true }, None, true).unwrap();
        app.state.session.transport.pretend_at(0.0, true);
        app.state.session.rec.armed = true;
        app.one_click_tick();
        capture().push(4800, |ch, f| if ch == 0 { f as f32 / 4800.0 } else { 0.5 });
        app.state.session.transport.stop();
        for _ in 0..500 {
            app.one_click_tick();
            if app.state.session.audio_rec.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let msg = app.state.message.clone().unwrap_or_default();
        assert!(msg.starts_with("Recorded ") && msg.ends_with(" into the audio editor"), "{msg}");
        assert_eq!(app.state.session.project.channels.len(), channels, "no channel");
        assert_eq!(app.state.session.project.arrangement().map_or(0, |a| a.clips.len()), clips, "no clip");
        let Some(FxReq::Create { owner, state: Some(st), .. }) = app.state.session.fx_requests.last().cloned() else {
            panic!("{:?}", app.state.session.fx_requests)
        };
        assert!(app.state.session.project.mixer[0].slots.iter().flatten().any(|fx| fx.id.0 == owner.0));
        let saved = tesla::state::from_plugin_state(&st).unwrap();
        assert!(saved.sample.frames() > 0);
        let path = std::path::PathBuf::from(&saved.path);
        assert!(path.exists() && path.parent().unwrap().ends_with("Recorded"), "{path:?}");
        let _ = std::fs::remove_file(&path);
    }

    /// A take from the song's start to stop: a WAV in the Recorded folder, a new audio clip channel and its clip at
    /// the start, as "Recorded items"; a take with nothing in it places nothing (spec §2 The take).
    #[test]
    fn a_take_becomes_a_clip() {
        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = app();
        let channels = app.state.session.project.channels.len();
        app.one_click_begin(Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true }, None, false).unwrap();
        assert!(app.state.session.rec.audio && capture().on());
        app.state.session.transport.pretend_at(0.0, true);
        app.state.session.rec.armed = true;
        app.one_click_tick();
        capture().push(4800, |ch, f| if ch == 0 { f as f32 / 4800.0 } else { 0.5 });
        app.state.session.transport.stop();
        for _ in 0..500 {
            app.one_click_tick();
            if app.state.session.audio_rec.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.state.session.audio_rec.is_none() && !app.state.session.rec.audio && !capture().on(), "{:?}", app.state.message);
        assert_eq!(app.state.session.project.channels.len(), channels + 1);
        let ch = app.state.session.project.channels.last().unwrap();
        let path = std::path::PathBuf::from(ch.sample_path.clone().unwrap());
        assert!(path.parent().unwrap().ends_with("Recorded"));
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("untitled_") && name.ends_with("_REC.wav"), "{name}");
        let clip = app.state.session.project.arrangement().unwrap().clips.last().unwrap().clone();
        assert_eq!(clip.position, 0);
        assert!(app.state.session.history.entries(&crate::settings_file::store()).iter().any(|e| e.1 == RECORDED));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn quick_record_places_forward_skips_at_the_heard_destination() {
        use std::time::{Duration, Instant};

        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("lemon-quick-skip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Quick skip.lemon");
        let mut app = app();
        app.state.session.path = Some(path.clone());
        app.state.session.project.get_mut().data_folder = Some(os_model::DataFolder {
            choice: os_model::DataFolder::RELATIVE, folder: String::new(),
        });
        app.state.set_tempo(120.0);
        app.state.session.project.get_mut().ppq = 96;
        app.state.set_song_mode(true);
        let looping = crate::record::Opt::Loop;
        if looping.on(&app.state.session.settings) {
            looping.toggle(&app.state.session.settings);
        }
        let steps = app.state.session.history.done();
        app.one_click_begin(Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true }, None, false).unwrap();
        app.state.session.transport.pretend_at(0.0, true);
        app.state.session.rec.armed = true;
        app.one_click_tick();
        capture().push(100, |_, _| 0.99);
        let value = |segment: usize, channel: usize, frame: usize| {
            [0.2, 0.6][segment] - 0.1 * channel as f32 + frame as f32 / 1_000_000.0
        };
        for (segment, start) in [(0, 0), (1, 192)] {
            for tick in 0..96 {
                let frame = tick * 250;
                app.state.session.transport.pretend_input_tick((start + tick) as u64, (segment * 24_000 + frame) as u64, 48_000);
                capture().push(250, |channel, f| value(segment, channel, frame + f));
            }
        }
        app.state.session.transport.stop();
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::one_click::busy(&app.state.session) && Instant::now() < deadline {
            app.one_click_tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!crate::one_click::busy(&app.state.session));
        let clips = crate::playlist::clips(&app.state.session);
        let spans = clips.iter().map(|clip| (clip.position, clip.length, clip.timeline_length)).collect::<Vec<_>>();
        assert_eq!(spans, [(0, 96, Some(96)), (192, 96, Some(96))], "Quick Record leaves the skipped part of the Playlist empty");
        assert!(clips.iter().all(|clip| !clip.muted && clip.recording.is_none()));
        for (segment, clip) in clips.iter().enumerate() {
            let os_model::ClipSource::Channel(index) = clip.source else { panic!("audio channel") };
            let channel = app.state.session.project.channel(index).unwrap();
            let name = crate::plugins::resolve_sample(&app.state.session.settings, channel.sample_path.as_deref().unwrap());
            let samples = os_engine::sample::load(std::path::Path::new(&name)).unwrap();
            assert_eq!(samples.frames(), 24_000);
            assert!(samples.left.iter().enumerate().all(|(f, &sample)| sample == value(segment, 0, f)));
            assert!(samples.right.iter().enumerate().all(|(f, &sample)| sample == value(segment, 1, f)));
        }
        let render = |app: &App| {
            let mut project = crate::rack::play_project(&app.state);
            project.arrangement_mut().unwrap().markers.clear();
            let mut engine = os_engine::Engine::new(&project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            engine.set_span(0, 288);
            engine.render_all(512)
        };
        let audio = render(&app);
        assert_eq!(audio[144 * 250 * 2], 0.0);
        assert!((audio[192 * 250 * 2] - 0.6).abs() < 1e-5);
        assert_eq!(app.state.session.history.done(), steps + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(RECORDED));
        assert!(crate::playlist::clips(&app.state.session).is_empty());
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(RECORDED));
        assert_eq!(render(&app), audio);

        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(render(&reopened), audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn quick_record_keeps_consecutive_inputs_separate_while_writing() {
        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = app();
        let channels = app.state.session.project.channels.len();
        let input = Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true };
        app.state.set_song_mode(true);
        app.one_click_begin(input.clone(), None, false).unwrap();
        app.state.session.transport.pretend_at(0.0, true);
        app.state.session.rec.armed = true;
        app.one_click_tick();
        for tick in 0..20 {
            app.state.session.transport.pretend_input_tick(tick, tick * 250, 48000);
            capture().push(if tick == 19 { 50 } else { 250 }, |_, _| 0.25);
        }

        app.state.session.transport.stop();
        crate::one_click::finish_if_stopped(&mut app.state.session);
        app.one_click_begin(input, None, false).unwrap();
        app.state.session.transport.pretend_at(0.0, true);
        app.one_click_tick();
        for tick in 0..20 {
            app.state.session.transport.pretend_input_tick(tick, tick * 250, 48000);
            capture().push(if tick == 19 { 50 } else { 250 }, |_, _| 0.75);
        }
        app.one_click_tick();
        assert_eq!(app.state.session.project.channels.len(), channels);

        app.state.session.transport.stop();
        for _ in 0..500 {
            app.one_click_tick();
            if !crate::one_click::busy(&app.state.session) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let s = &app.state.session;
        assert!(!crate::one_click::busy(s));
        assert_eq!(s.project.channels.len(), channels + 2);
        let mut paths = Vec::new();
        for (channel, expected) in s.project.channels[channels..].iter().zip([0.25_f32, 0.75]) {
            let path = channel.sample_path.as_ref().unwrap();
            let wav = os_engine::sample::load(std::path::Path::new(path)).unwrap();
            assert_eq!(wav.frames(), 4800);
            assert!(wav.left.iter().chain(&wav.right).all(|&value| value == expected));
            paths.push(path);
        }
        assert_ne!(paths[0], paths[1]);
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn quick_record_keeps_the_partial_block_at_stop_and_record_off() {
        use std::time::{Duration, Instant};

        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("lemon-quick-immediate-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Two inputs.lemon");
        let mut app = app();
        app.state.set_song_mode(true);
        let session = &mut app.state.session;
        session.path = Some(path.clone());
        session.project.get_mut().ppq = 96;
        session.project.get_mut().tempo = Some(120.0);
        session.project.get_mut().data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
        let input = Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true };
        for (tick, value, stop) in [(0, 0.2, true), (96, 0.6, false)] {
            app.one_click_begin(input.clone(), None, false).unwrap();
            app.state.session.transport.pretend_at(tick as f64, true);
            app.state.session.rec.armed = true;
            capture().push(17, |_, _| 0.99);
            app.state.session.transport.pretend_input_tick(tick, 0, 48_000);
            capture().push(250, |_, _| value);
            app.state.session.transport.pretend_input_tick(tick + 1, 250, 48_000);
            capture().push(137, |channel, _| if channel == 0 { value } else { -value });
            if stop {
                app.act(Action::Stop);
            } else {
                app.toggle_record();
            }
            // The input driver can deliver another block before the next UI update.
            capture().push(211, |_, _| 0.9);
            let deadline = Instant::now() + Duration::from_secs(5);
            while crate::one_click::busy(&app.state.session) && Instant::now() < deadline {
                app.one_click_tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(!crate::one_click::busy(&app.state.session));
        }
        app.act(Action::Stop);
        let recordings = |app: &App| {
            let session = &app.state.session;
            crate::playlist::clips(session).iter().map(|clip| {
                let os_model::ClipSource::Channel(channel) = clip.source else { panic!("audio clip") };
                let source = session.project.channel(channel).unwrap().sample_path.as_ref().unwrap();
                let audio = os_engine::sample::load(std::path::Path::new(source)).unwrap();
                (clip.position, clip.timeline_length, audio.left.clone(), audio.right.clone())
            }).collect::<Vec<_>>()
        };
        let takes = recordings(&app);
        assert_eq!(takes.iter().map(|(tick, span, left, _)| (*tick, *span, left.len())).collect::<Vec<_>>(),
            [(0, Some(2), 387), (96, Some(2), 387)], "each take ends in the partial block that was captured before the action");
        for (take, value) in takes.iter().zip([0.2, 0.6]) {
            assert!(take.2.iter().all(|&sample| sample == value));
            assert!(take.3[..250].iter().all(|&sample| sample == value));
            assert!(take.3[250..].iter().all(|&sample| sample == -value));
        }
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(RECORDED));
        assert_eq!(recordings(&app), takes[..1]);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(RECORDED));
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();
        let mut reopened = self::app();
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(recordings(&reopened), takes);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closing_waits_for_canceled_quick_recordings_without_placing_them() {
        use std::time::{Duration, Instant};

        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        for reopen in [false, true] {
            let dir = std::env::temp_dir().join(format!("lemon-cancel-input-{}-{reopen}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("Before recording.lemon");
            let mut app = app();
            app.state.set_song_mode(true);
            let session = &mut app.state.session;
            session.project.get_mut().ppq = 96;
            session.project.get_mut().tempo = Some(120.0);
            session.project.get_mut().data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
            crate::project_io::save(session, &path).0.unwrap();
            let channels = session.project.channels.len();
            let history = session.history.done();
            app.one_click_begin(Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true }, None, false).unwrap();
            app.state.session.transport.pretend_at(0.0, true);
            app.state.session.rec.armed = true;
            capture().push(17, |_, _| 0.99);
            for tick in 0..16 {
                app.state.session.transport.pretend_input_tick(tick, tick * 250, 48_000);
                capture().push(250, |channel, _| if channel == 0 { 0.2 } else { -0.4 });
            }
            assert!(app.cancel_recording().contains("Captured audio is kept"));
            assert!(!capture().on());
            if reopen {
                crate::project_io::open_headless(&mut app.state.session, &path).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while app.state.session.loading.is_some() && Instant::now() < deadline {
                    crate::project_io::host_tick(&mut app.state.session);
                    std::thread::sleep(Duration::from_millis(2));
                }
                assert!(app.state.session.loading.is_none());
            }
            app.ask_discard("closing", crate::dialog::Next::Close);
            assert!(!app.want_exit, "Cancel must still send its WAV writer through the close gate");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !app.want_exit && Instant::now() < deadline {
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(app.want_exit);
            let session = &app.state.session;
            assert!(!crate::one_click::busy(session));
            assert_eq!(session.project.channels.len(), channels);
            assert!(crate::playlist::clips(session).is_empty());
            assert_eq!(session.history.done(), history);
            let files: Vec<_> = std::fs::read_dir(dir.join("Recorded")).unwrap().map(|entry| entry.unwrap().path()).collect();
            assert_eq!(files.len(), 1, "the capture has been finalized with no part file");
            assert_eq!(files[0].extension().unwrap(), "wav");
            let pcm = os_engine::sample::load(&files[0]).unwrap();
            assert_eq!(pcm.frames(), 4000);
            assert!(pcm.left.iter().all(|&v| v == 0.2));
            assert!(pcm.right.iter().all(|&v| v == -0.4));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn closing_finishes_quick_record_before_asking_to_save() {
        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = app();
        let channels = app.state.session.project.channels.len();
        app.state.set_song_mode(true);
        app.mark_saved();
        let input = Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true };
        app.one_click_begin(input, None, false).unwrap();
        app.state.session.transport.pretend_at(0.0, true);
        app.state.session.rec.armed = true;
        app.one_click_tick();
        capture().push(4800, |_, _| 0.25);
        assert!(!app.unsaved());

        crate::dialog::fake::live(true);
        app.close_requested();
        assert!(!app.want_exit && !app.modal_open());
        assert!(!app.state.session.transport.playing());
        for _ in 0..500 {
            app.tick();
            if app.modal_open() { break; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        crate::dialog::fake::live(false);

        assert!(!app.want_exit && app.unsaved());
        assert!(app.top_message().is_some_and(|(_, body)| body.contains("before closing")));
        assert_eq!(app.state.session.project.channels.len(), channels + 1);
        let sample = app.state.session.project.channels[channels].sample_path.as_ref().unwrap();
        assert_eq!(std::fs::metadata(sample).unwrap().len(), 44 + 4800 * 8);
        std::fs::remove_file(sample).unwrap();
    }

    #[test]
    fn one_click_loop_passes_trim_preplay_audio_and_share_a_mixer_track() {
        let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = app();
        let settings = &app.state.session.settings;
        let looping = crate::record::Opt::Loop;
        if !looping.on(settings) {
            looping.toggle(settings);
        }
        crate::edit::playlist::arr_mut(&mut app.state.session).tracks[0].enabled = false;
        let before = app.state.session.project.channels.len();
        app.one_click_begin(Input { device: "Test ASIO".into(), asio: true, first: 0, stereo: true }, None, false).unwrap();
        app.state.session.transport.pretend_at(96.0, true);
        app.state.session.rec.armed = true;
        capture().push(100, |_, _| 0.99);
        for (i, (tick, value)) in [(96, 0.1), (97, 0.1), (96, 0.2), (97, 0.2), (96, 0.3)].into_iter().enumerate() {
            app.state.session.transport.pretend_input_tick(tick, i as u64 * 2400, 48000);
            capture().push(2400, |_, _| value);
        }
        app.state.session.transport.stop();
        for _ in 0..500 {
            app.one_click_tick();
            if app.state.session.audio_rec.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let channels = &app.state.session.project.channels[before..];
        assert_eq!(channels.len(), 3, "{:?}", app.state.message);
        assert!(channels.iter().all(|c| c.mixer_track == channels[0].mixer_track));
        let clips = crate::playlist::clips(&app.state.session);
        assert!(clips.iter().all(|c| c.position == 96 && c.track != 0 && c.recording.is_some()));
        assert_eq!(clips.iter().map(|c| c.muted).collect::<Vec<_>>(), [true, false, true]);
        for (channel, value) in channels.iter().zip([0.1f32, 0.2, 0.3]) {
            let path = channel.sample_path.as_deref().unwrap();
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(&bytes[44..48], &value.to_le_bytes());
            std::fs::remove_file(path).unwrap();
        }
    }
}
