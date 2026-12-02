// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::step_edit` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::borrow::Cow;
use crate::keys::KeyCode;
use crate::app::{App, State, HINT_RECT};
use crate::playlist::Snap;
#[allow(unused_imports)]
use crate::step_edit::*;

/// The step edit step in ticks: each note's length and the position's move, one main snap step (ui/global-snap.md).
/// Line counts as one step whatever the zoom shows; Cell and (none), which have no length of their own, do too.
pub fn step(s: &State) -> u32 {
    let unit = match s.global_snap.now {
        Snap::Line | Snap::Cell | Snap::None => Snap::Step,
        sn => sn,
    };
    unit.ticks(u32::from(s.session.project.ppq.max(4)), 0.0)
}

impl App {
    /// Step edit switch (toolbar, OPTIONS menu, Ctrl+E); a chord being collected is dropped.
    pub fn toggle_step_edit(&mut self) {
        toggle(&self.state.session.settings);
        self.step_chord.clear();
        self.invalidate();
    }

    /// Whether step editing takes notes now: the switch is on and the transport is stopped (while playing it writes
    /// nothing: Lemon Studio's choice).
    pub(crate) fn step_edit_live(&self) -> bool {
        on(&self.state.session.settings) && !self.state.session.transport.playing()
    }

    /// Keypad controls also work when notes come from MIDI and the typing keyboard is turned off.
    pub fn step_edit_key(&mut self, code: KeyCode, pressed: bool) -> bool {
        let back = code == KeyCode::NumpadDivide;
        if !(back || matches!(code, KeyCode::NumpadMultiply | KeyCode::NumpadStar)) || !self.step_edit_live() {
            return false;
        }
        if pressed {
            self.step_edit_move(back);
        }
        true
    }

    /// One cursor step, or one more step of gate time for a held chord.
    pub(crate) fn step_edit_move(&mut self, back: bool) {
        if !self.step_edit_live() {
            return;
        }
        let len = step(&self.state);
        if self.step_chord.is_held() {
            if !back {
                let extra = self.step_chord.extend(len);
                self.say(format!("Step edit note length {} ticks", len.saturating_add(extra)));
            }
        } else {
            let now = crate::song_pos_ui::stored(&self.state);
            let to = if back { now.saturating_sub(len) } else { now.saturating_add(len) };
            self.step_edit_seek(to);
        }
    }

    /// A note started sounding (typing keyboard or MIDI): collected while step editing takes notes.
    pub fn step_edit_down(&mut self, src: Src, key: u16, velocity: u8) {
        self.step_edit_down_with(src, key, velocity, crate::record::Extra::default());
    }

    /// `step_edit_down` for a note with more than a key and velocity (a MIDI note's Mod X / Y, another channel).
    pub fn step_edit_down_with(&mut self, src: Src, key: u16, velocity: u8, extra: crate::record::Extra) {
        // While playing, Record takes the note instead (spec: ui/recording.md §2 Taking notes).
        self.record_down_with(src, key, velocity, extra);
        if self.step_edit_live() && extra.channel.is_none() {
            self.step_chord.down(src, key, velocity);
        }
    }

    /// A note was released: the release of the last held one writes the chord.
    pub fn step_edit_up(&mut self, src: Src) {
        self.step_edit_up_with(src, None, None);
    }

    /// `step_edit_up` with the note's release velocity and when it arrived, when it has them.
    pub fn step_edit_up_with(&mut self, src: Src, release: Option<u8>, at: Option<std::time::Instant>) {
        self.record_up_with(src, release, at);
        let Some(entry) = self.step_chord.up(src) else { return };
        if self.step_edit_live() && !entry.keys.is_empty() {
            self.step_edit_write(entry);
        }
    }

    /// Writes a chord at the song position and advances by its length. Its notes become the selection in one undo step.
    /// In SONG mode the notes go where the pattern plays at the song position, as the piano roll shows it
    /// (`piano::pattern_tick_in_song`); where no clip of it plays, nothing is written.
    fn step_edit_write(&mut self, entry: Entry) {
        let s = &mut self.state;
        let Some(ch) = crate::piano::channel(s) else { return };
        let pos = crate::song_pos_ui::stored(s);
        let at = if s.song_mode() {
            let Some(t) = crate::edit::notes::pattern_tick_in_song(&s.session, f64::from(pos)) else {
                let m = format!("Step edit: {} does not play at the song position", crate::edit::patterns::name_of(&s.session, s.pattern()));
                return self.say(m);
            };
            t as u32
        } else {
            pos
        };
        let len = step(s).saturating_add(entry.extra_ticks).min(u32::MAX - at);
        if len == 0 {
            return;
        }
        let snap = crate::history::Snap::pattern(&s.session, s.pattern());
        crate::history::record(&mut s.session, crate::history::STEP_EDIT, snap);
        let mut new = Vec::with_capacity(entry.keys.len());
        for (key, velocity) in entry.keys {
            let i = crate::piano::add_note(s, ch, at, i32::from(key));
            let n = &mut crate::edit::notes::pattern_mut(&mut s.session).notes[i];
            (n.length, n.velocity) = (len, velocity);
            new.push(i);
        }
        s.piano.select(s.pattern(), ch, new);
        crate::piano::finish_edit(s);
        s.session.dirty = true;
        self.step_edit_seek(pos.saturating_add(len));
    }

    fn step_edit_seek(&mut self, to: u32) {
        let s = &mut self.state;
        if s.song_mode() {
            s.session.song_pos = to;
            // The initial values follow a song position move, as with the slider (`App::set_song_pos`).
            crate::init::apply(&mut s.session);
        } else {
            s.session.pat_pos = to;
            s.piano.marker_placed = true;
        }
        self.hint = Cow::Owned(crate::song_pos_ui::hint(&self.state, to));
        self.damage_band(HINT_RECT);
        self.invalidate();
    }
}

/// The session's id for typing-keyboard key `code` (`Src::Typing`): the same key gives the same id.
pub fn typing(code: crate::keys::KeyCode) -> crate::step_edit::Src {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut h);
    crate::step_edit::Src::Typing(h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Action, Win};
    use crate::midi_in::Msg;
    use crate::piano;
    use crate::views::menus::{bar_model, item_at, Mark, OPTIONS_MENU};
    use os_ui::{Canvas, Rect};
    use crate::keys::Key;

    /// A new project in PAT mode with the piano roll in front and an empty pattern; the typing keyboard is on and step
    /// edit off, as at start; then Ctrl+E turns step edit on.
    fn app() -> App {
        let mut app = App::new(None);
        app.state.z = vec![Win::PianoRoll];
        app.state.set_song_mode(false);
        app.state.selected_channel = 0;
        app.state.session.project.get_mut().patterns.iter_mut().for_each(|p| p.notes.clear());
        assert!(app.typing_on() && !on(&crate::settings_file::store()), "the typing keyboard is on and step edit off at start");
        ctrl_e(&mut app);
        assert!(on(&crate::settings_file::store()));
        app
    }

    fn ctrl_e(app: &mut App) {
        app.key(&Key::Character("e".into()), true, false);
    }

    /// A typing-keyboard key going down or up, as the shell sends it.
    fn typed(app: &mut App, code: KeyCode, down: bool) {
        assert!(app.typing_key(code, down, false, false), "the typing keyboard takes {code:?}");
    }

    /// A key pressed and released.
    fn tap(app: &mut App, code: KeyCode) {
        typed(app, code, true);
        typed(app, code, false);
    }

    /// The pattern's notes as (position, length, key, velocity).
    fn notes(app: &App) -> Vec<(u32, u32, u16, u8)> {
        piano::notes(&app.state.session).iter().map(|n| (n.position, n.length, n.key, n.velocity)).collect()
    }

    fn selected(app: &App) -> Vec<usize> {
        app.state.piano.selection(app.state.pattern(), piano::channel(&app.state))
    }

    /// One step in ticks.
    fn one_step(app: &App) -> u32 {
        u32::from(app.state.session.project.ppq) / 4
    }

    /// One key gives one note at the song position, one step long at Line, for the selected channel, with the typing
    /// keyboard's velocity; nothing while it is held, and it sounds meanwhile. The position moves on one step, 1:01 to
    /// 1:02 to 1:03; the new note is selected and the earlier one loses that (spec: ui/step-edit.md "Entering notes").
    #[test]
    fn one_key_gives_a_step_long_note_and_the_position_moves_one_step() {
        let mut app = app();
        let (ch, st) = (piano::channel(&app.state).unwrap(), one_step(&app));
        assert_eq!((app.state.global_snap.now, step(&app.state)), (Snap::Line, st), "Line counts as one step");
        typed(&mut app, KeyCode::KeyZ, true);
        assert!(notes(&app).is_empty(), "nothing while the key is held");
        assert_eq!(app.state.piano.typed, [(ch, 48)], "the typing keyboard plays it");
        typed(&mut app, KeyCode::KeyZ, false);
        assert_eq!(notes(&app), [(0, st, 48, 100)]);
        assert_eq!(piano::notes(&app.state.session)[0].channel, ch);
        assert_eq!((app.state.session.pat_pos, selected(&app)), (st, vec![0]));
        assert_eq!(app.hint, "Song position: 1:02:00");
        tap(&mut app, KeyCode::KeyX);
        assert_eq!(notes(&app), [(0, st, 48, 100), (st, st, 50, 100)]);
        assert_eq!((app.state.session.pat_pos, selected(&app)), (2 * st, vec![1]), "the earlier note is deselected");
        assert_eq!(app.hint, "Song position: 1:03:00");
        // In SONG mode the song position is the playlist's, and the notes go where the pattern plays there, as the
        // piano roll shows it: a clip of it at bar 3, the position a beat into it.
        app.state.set_song_mode(true);
        let bar = app.state.session.project.bar_ticks();
        let clip = os_model::Clip::new(2 * bar, bar, 0, os_model::ClipSource::Pattern(app.state.pattern()));
        crate::edit::playlist::arr_mut(&mut app.state.session).clips = vec![clip];
        app.state.session.song_pos = 2 * bar + 4 * st;
        tap(&mut app, KeyCode::KeyC);
        assert_eq!(notes(&app)[2], (4 * st, st, 52, 100));
        assert_eq!((app.state.session.song_pos, app.state.session.pat_pos), (2 * bar + 5 * st, 2 * st));
        // Where no clip of the pattern plays, nothing is written and the position stays.
        app.state.session.song_pos = bar / 2;
        tap(&mut app, KeyCode::KeyV);
        assert_eq!((notes(&app).len(), app.state.session.song_pos), (3, bar / 2));
        let m = "Step edit: Pattern 1 does not play at the song position";
        assert_eq!(app.state.message.as_deref(), Some(m));
        // The hint bar shows it over the hint of what the pointer rests on, until the pointer moves.
        assert_eq!(app.hint, m);
        app.mouse_move(app.mouse.0 + 1.0, app.mouse.1);
        assert_ne!(app.hint, m);
    }

    /// At Beat each note is a beat long and the position moves a beat; the start is where the position was, not
    /// snapped: after two steps at Line, the note starts at 1:03 and the position goes to 1:07 (spec "Entering notes").
    #[test]
    fn beat_snap_gives_beat_long_notes_from_where_the_position_was() {
        let mut app = app();
        let (ppq, st) = (u32::from(app.state.session.project.ppq), one_step(&app));
        tap(&mut app, KeyCode::KeyZ);
        tap(&mut app, KeyCode::KeyX);
        assert_eq!(app.state.session.pat_pos, 2 * st, "1:03");
        crate::snap::set(&mut app.state, Snap::Beat);
        assert_eq!(step(&app.state), ppq);
        tap(&mut app, KeyCode::KeyC);
        assert_eq!(notes(&app)[2], (2 * st, ppq, 52, 100), "from 1:03, a beat long");
        assert_eq!((app.state.session.pat_pos, selected(&app)), (2 * st + ppq, vec![2]));
        assert_eq!(app.hint, "Song position: 1:07:00");
    }

    /// Nothing is written while the switch is off or the transport plays (Lemon Studio's choice), nor when playback
    /// starts or the switch goes off while keys are held; the notes still sound (spec "Lemon Studio").
    #[test]
    fn nothing_while_off_or_playing() {
        let mut app = app();
        let nothing = |app: &App| notes(app).is_empty() && app.state.session.pat_pos == 0;
        ctrl_e(&mut app);
        assert!(!on(&crate::settings_file::store()));
        tap(&mut app, KeyCode::KeyZ);
        assert!(nothing(&app), "off");
        ctrl_e(&mut app);
        app.state.session.transport.pretend_playing();
        typed(&mut app, KeyCode::KeyZ, true);
        assert_eq!(app.state.piano.typed.len(), 1, "the note sounds");
        typed(&mut app, KeyCode::KeyZ, false);
        assert!(nothing(&app), "playing");
        app.state.session.transport.stop();
        typed(&mut app, KeyCode::KeyZ, true);
        app.state.session.transport.pretend_playing();
        typed(&mut app, KeyCode::KeyZ, false);
        assert!(nothing(&app), "playback started while the key was held");
        app.state.session.transport.stop();
        typed(&mut app, KeyCode::KeyZ, true);
        ctrl_e(&mut app);
        ctrl_e(&mut app);
        typed(&mut app, KeyCode::KeyZ, false);
        assert!(nothing(&app), "switched off and on while the key was held");
        tap(&mut app, KeyCode::KeyZ);
        assert_eq!(notes(&app).len(), 1, "stopped and on: written");
    }

    /// The toolbar button's pixels with the pointer away from it.
    fn look(app: &mut App, c: &mut Canvas, r: Rect) -> Vec<u8> {
        app.mouse_move(5.0, 300.0);
        app.paint(c, None);
        let (w, d) = (c.pixmap.width() as usize, c.pixmap.data());
        let (x0, x1) = (r.x as usize, (r.x + r.w) as usize);
        (r.y as usize..(r.y + r.h) as usize).flat_map(|y| d[(y * w + x0) * 4..(y * w + x1) * 4].to_vec()).collect()
    }

    /// Ctrl+E, OPTIONS > Step edit and the toolbar's third mode button toggle the one switch, off at start; the menu
    /// ticks it and the button is lit while it is on (spec "The switch").
    #[test]
    fn ctrl_e_the_menu_and_the_button_toggle_it() {
        let Ok(mut c) = Canvas::new(1920, 1080, 1.0) else { return };
        let mut app = App::new(None);
        app.paint(&mut c, None);
        assert!(!on(&crate::settings_file::store()), "off at start");
        let ticked = |app: &App| {
            let rows = &bar_model(&app.state)[OPTIONS_MENU].rows;
            let row = rows.iter().find(|r| r.label == "Step edit").expect("OPTIONS > Step edit");
            assert!(row.enabled && row.shortcut == "Ctrl+E");
            row.mark == Mark::Check(true)
        };
        assert!(!ticked(&app));
        let r = app.hits.iter().find(|h| h.action == Action::StepEdit).map(|h| h.rect).expect("the button");
        assert_eq!((r.x, r.y), (646.0, 45.0));
        let unlit = look(&mut app, &mut c, r);
        app.mouse_move(r.cx(), r.cy());
        app.mouse_down();
        app.mouse_up();
        assert!(on(&crate::settings_file::store()) && ticked(&app), "the button");
        assert_ne!(look(&mut app, &mut c, r), unlit, "lit while on");
        let opt = (0..60).find(|&i| item_at(OPTIONS_MENU, i).is_some_and(|it| it.label == "Step edit")).unwrap();
        app.menu_item(OPTIONS_MENU, opt);
        assert!(!on(&crate::settings_file::store()) && !ticked(&app), "the menu");
        assert_eq!(look(&mut app, &mut c, r), unlit);
        ctrl_e(&mut app);
        assert!(on(&crate::settings_file::store()) && ticked(&app), "Ctrl+E");
        ctrl_e(&mut app);
        assert!(!on(&crate::settings_file::store()));
    }

    /// Keys held together give one chord, written on the release of the last one with every key pressed since the
    /// first (a MIDI note joins in, with its own velocity): one write, one step on, one undo step "Step edit", and one
    /// undo (Ctrl+Z) removes the whole chord (spec "Entering notes", "Lemon Studio").
    #[test]
    fn a_chord_is_one_write_on_the_last_release_and_one_undo() {
        let mut app = app();
        let st = one_step(&app);
        let at = app.state.session.history.at();
        typed(&mut app, KeyCode::KeyZ, true);
        typed(&mut app, KeyCode::KeyC, true);
        typed(&mut app, KeyCode::KeyZ, false);
        assert!(notes(&app).is_empty(), "a key is still held");
        app.midi_notes(vec![Msg::On { ch: 0, key: 67, vel: 90 }]);
        typed(&mut app, KeyCode::KeyV, true);
        typed(&mut app, KeyCode::KeyC, false);
        typed(&mut app, KeyCode::KeyV, false);
        assert!(notes(&app).is_empty(), "the MIDI key is still held");
        app.midi_notes(vec![Msg::Off { ch: 0, key: 67, vel: 64 }]);
        assert_eq!(notes(&app), [(0, st, 48, 100), (0, st, 52, 100), (0, st, 67, 90), (0, st, 53, 100)]);
        assert_eq!((app.state.session.pat_pos, selected(&app)), (st, vec![0, 1, 2, 3]));
        let h = &app.state.session.history;
        assert_eq!(h.at(), at + 1, "one undo step");
        assert_eq!(h.entries(&crate::settings_file::store()).into_iter().find(|e| e.0 == h.at()).map(|e| e.1), Some("Step edit"));
        app.key(&Key::Character("z".into()), true, false);
        assert!(notes(&app).is_empty(), "one undo removes the chord");
        assert_eq!(app.state.session.history.at(), at);
    }

    #[test]
    fn step_edit_pedal_advances_once_and_preserves_running_sustain() {
        let mut app = app();
        let cc = |v| Msg::Cc { ch: 0, n: 64, v };
        let settings = app.state.session.settings.clone();
        let st = one_step(&app);
        let history = app.state.session.history.at();
        let on = |key| Msg::On { ch: 0, key, vel: 84 };
        let off = |key| Msg::Off { ch: 0, key, vel: 64 };

        app.midi_notes(vec![cc(127), cc(100), on(60), off(60)]);
        assert_eq!(notes(&app), [(st, st, 60, 84)], "one skip, then the key releases normally while the pedal is down");
        assert_eq!(app.state.session.pat_pos, 2 * st);
        assert_eq!(app.state.session.history.at(), history + 1);
        assert!(app.state.session.midi_play.held.is_empty());
        app.midi_notes(vec![cc(0), on(62), cc(127), cc(65), off(62), cc(0)]);
        assert_eq!(notes(&app), [(st, st, 60, 84), (2 * st, 2 * st, 62, 84)], "pedal after note-on extends the pending chord once");
        assert_eq!(app.state.session.pat_pos, 4 * st);
        assert_eq!(app.state.session.history.at(), history + 2);
        app.undo_key(false);
        assert_eq!(notes(&app), [(st, st, 60, 84)]);

        app.midi_notes(vec![cc(127)]);
        let pos = app.state.session.pat_pos;
        app.state.session.transport.pretend_playing();
        app.midi_notes(vec![cc(100), on(64), off(64), cc(0)]);
        assert!(app.state.session.midi_play.held.is_empty(), "the Step Edit press keeps its meaning until release");
        app.midi_notes(vec![cc(127), on(64), off(64)]);
        let play = &app.state.session.midi_play;
        assert!(play.pedal);
        assert_eq!(play.held.len(), 1);
        assert!(play.held[0].up.is_some(), "ordinary sustain keeps the released note while playback runs");
        app.midi_notes(vec![cc(0)]);
        assert!(app.state.session.midi_play.held.is_empty());
        assert_eq!(app.state.session.pat_pos, pos);
        assert_eq!(notes(&app), [(st, st, 60, 84)]);

        // A synced song-position message stops paused playback before the next pedal message in the same batch.
        app.state.session.transport.pause();
        crate::midi_cfg::set_ext_sync(&settings, Some("Test"));
        app.midi_notes(vec![Msg::Spp(8), cc(127), cc(0)]);
        assert!(!app.state.session.transport.playing());
        assert_eq!(app.state.session.pat_pos, 9 * st);
        assert_eq!(app.state.session.history.at(), history + 1);

        settings.set_check(&crate::prefs::FOOT_PEDAL, false);
        app.midi_notes(vec![cc(127), on(65), off(65), cc(0)]);
        assert_eq!(notes(&app), [(st, st, 60, 84), (9 * st, st, 65, 84)], "disabled pedal handling leaves CC64 out of step entry");
        assert_eq!(app.state.session.pat_pos, 10 * st);
    }

    #[test]
    fn keypad_skips_and_extends_a_step_chord_through_playback_and_reopen() {
        use os_engine::{Clock, Engine, PlayMode, SampleLibrary};
        use os_model::{ChannelKind, Envelope};

        const RATE: u32 = 24000;
        let dir = std::env::temp_dir().join(format!("lemon-step-keypad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("step-tone.wav");
        let samples: Vec<_> = (0..RATE).flat_map(|i| {
            let radians = std::f64::consts::TAU * 240.0 * f64::from(i) / f64::from(RATE);
            [0.2 * radians.sin() as f32; 2]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), RATE, &samples).unwrap();

        let mut app = app();
        let pattern = app.state.pattern();
        let ch = &mut app.state.session.project.get_mut().channels[0];
        ch.kind = ChannelKind::Sampler;
        ch.sample_path = Some(wave.to_string_lossy().into_owned());
        ch.plugin = None;
        ch.plugin_state = None;
        ch.enabled = true;
        ch.mixer_track = 0;
        ch.envelopes[Envelope::VOLUME] = Envelope {
            enabled: true, delay: 100, attack: 100, hold: 100, decay: 100, sustain: 128, release: 100,
            ..Envelope::default()
        };
        let st = one_step(&app);
        tap(&mut app, KeyCode::NumpadDivide);
        assert_eq!(app.state.session.pat_pos, 0);
        tap(&mut app, KeyCode::KeyZ);
        let history = app.state.session.history.at();
        let before = notes(&app);
        tap(&mut app, KeyCode::NumpadMultiply);
        assert_eq!(app.state.session.pat_pos, 2 * st);
        assert_eq!(app.state.session.history.at(), history);
        assert_eq!(notes(&app), before);

        typed(&mut app, KeyCode::KeyC, true);
        app.midi_notes(vec![Msg::On { ch: 0, key: 55, vel: 86 }]);
        tap(&mut app, KeyCode::NumpadMultiply);
        tap(&mut app, KeyCode::NumpadStar);
        typed(&mut app, KeyCode::KeyC, false);
        assert_eq!(notes(&app), before);
        assert_eq!(app.state.session.pat_pos, 2 * st);
        app.midi_notes(vec![Msg::Off { ch: 0, key: 55, vel: 64 }]);
        assert_eq!(notes(&app), [(0, st, 48, 100), (2 * st, 3 * st, 52, 100), (2 * st, 3 * st, 55, 86)]);
        assert_eq!((app.state.session.pat_pos, selected(&app)), (5 * st, vec![1, 2]));
        assert_eq!(app.state.session.history.at(), history + 1);

        let render = |app: &App| {
            let project = &app.state.session.project;
            let mut lib = SampleLibrary::new(None);
            let mut engine = Engine::new(project, &mut lib, RATE, PlayMode::Pattern(pattern));
            let frame = |tick| Clock::frame_of_tick(RATE, project.ppq, engine.tempo(), u64::from(tick)) as usize;
            let cuts = [(2, st - 2), (st + 6, 2 * st - 5), (4 * st, 5 * st - 5), (5 * st + 6, 6 * st - 5)]
                .map(|(a, b)| (2 * frame(a), 2 * frame(b)));
            let mut audio = Vec::new();
            engine.render_ticks((6 * st) as usize, &mut audio);
            cuts.map(|(a, b)| audio[a..b].iter().map(|x| x.abs()).fold(0.0, f32::max))
        };
        let heard = render(&app);
        assert!(heard[0] > 0.01 && heard[1] < 1e-5 && heard[2] > 0.01 && heard[3] < 1e-5, "window peaks {heard:?}");
        crate::control_ui::settle_ids(&mut app.state);
        let written = piano::notes(&app.state.session).to_vec();
        let path = dir.join("Steps.lemon");
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        reopened.state.set_pattern(pattern);
        assert_eq!(piano::notes(&reopened.state.session), written);
        assert_eq!(render(&reopened), heard);

        app.undo_key(false);
        assert_eq!(notes(&app), before);
        assert_eq!(app.state.session.history.at(), history);
        assert!(render(&app)[2] < 1e-5);
        for _ in 0..4 {
            tap(&mut app, KeyCode::NumpadDivide);
        }
        assert_eq!(app.state.session.pat_pos, st, "back to the skipped step");
        tap(&mut app, KeyCode::KeyX);
        assert_eq!(notes(&app), [(0, st, 48, 100), (st, st, 50, 100)], "the next chord uses the normal gate again");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod tests_moved {
    use crate::keys::KeyCode;
    use super::*;

    /// The chord is written on the last release only, with every key pressed since the first (spec "Entering notes").
    #[test]
    fn the_last_release_gives_the_chord() {
        let (a, b, m) = (crate::step_edit_ui::typing(KeyCode::KeyZ), crate::step_edit_ui::typing(KeyCode::KeyC), Src::Midi(67));
        let mut c = Chord::default();
        c.down(a, 48, 100);
        c.down(b, 52, 100);
        assert_eq!(c.up(a), None, "a key is still held");
        c.down(m, 67, 90);
        assert_eq!(c.up(b), None);
        assert_eq!(c.up(m), Some(Entry { keys: vec![(48, 100), (52, 100), (67, 90)], extra_ticks: 0 }));
        assert_eq!(c.up(a), None, "a note not held gives nothing");
        c.down(a, 48, 100);
        c.clear();
        assert_eq!(c.up(a), None, "cleared: nothing is written");
    }

}
