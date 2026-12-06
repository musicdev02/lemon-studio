// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use serde::Serialize;

use crate::{
    app::{Action, App, State, Win},
    history_ui, mixer, patterns,
};

/// FL Studio window IDs (`midi.wid*`).
pub(super) const WID_MIXER: u8 = 0;
pub(super) const WID_CHANNEL_RACK: u8 = 1;
pub(super) const WID_PLAYLIST: u8 = 2;
pub(super) const WID_PIANO_ROLL: u8 = 3;
pub(super) const WID_BROWSER: u8 = 4;

fn to_win(wid: u8) -> Option<Win> {
    match wid {
        WID_MIXER => Some(Win::Mixer),
        WID_CHANNEL_RACK => Some(Win::ChannelRack),
        WID_PLAYLIST => Some(Win::Playlist),
        WID_PIANO_ROLL => Some(Win::PianoRoll),
        WID_BROWSER => Some(Win::Browser),
        _ => None,
    }
}

fn from_win(w: Win) -> Option<u8> {
    match w {
        Win::Mixer => Some(WID_MIXER),
        Win::ChannelRack => Some(WID_CHANNEL_RACK),
        Win::Playlist => Some(WID_PLAYLIST),
        Win::PianoRoll => Some(WID_PIANO_ROLL),
        Win::Browser => Some(WID_BROWSER),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Serialize)]
pub(super) struct Snapshot {
    focused: i32,
    visible: [bool; 5],
}

pub(super) enum Edit {
    Show(u8),
    Hide(u8),
    Focus(u8),
    Step(i32),
    Escape,
    Hint(String),
    Undo,
    Redo,
}

impl Snapshot {
    pub(super) fn take(s: &State) -> Self {
        let focused = s
            .z
            .iter()
            .rev()
            .find_map(|&w| from_win(w))
            .map_or(-1, i32::from);
        let visible = [
            s.shown(Win::Mixer),
            s.shown(Win::ChannelRack),
            s.shown(Win::Playlist),
            s.shown(Win::PianoRoll),
            s.shown(Win::Browser),
        ];
        Self { focused, visible }
    }

    pub(super) fn apply<'a>(app: &mut App, edits: impl Iterator<Item = &'a Edit>) {
        for edit in edits {
            match edit {
                Edit::Show(wid) => {
                    if let Some(w) = to_win(*wid) {
                        if !app.state.shown(w) {
                            app.act(Action::ToggleWin(w));
                        }
                        app.state.raise(w);
                        app.invalidate();
                    }
                }
                Edit::Hide(wid) => {
                    if let Some(w) = to_win(*wid)
                        && app.state.shown(w)
                    {
                        app.act(Action::CloseWin(w));
                        app.invalidate();
                    }
                }
                Edit::Focus(wid) => {
                    if let Some(w) = to_win(*wid) {
                        if !app.state.shown(w) {
                            app.act(Action::ToggleWin(w));
                        }
                        app.state.raise(w);
                        app.invalidate();
                    }
                }
                Edit::Step(delta) => {
                    let d = *delta;
                    if d == 0 {
                        continue;
                    }
                    match app.state.z.last().copied() {
                        Some(Win::Mixer) => {
                            let max = mixer::inserts(&app.state.session) as i32;
                            let next = (i32::from(app.state.selected_mixer) + d).clamp(0, max) as u16;
                            mixer::select(&mut app.state, next, false);
                            app.scroll_mixer_track_into_view(next);
                        }
                        Some(Win::ChannelRack) | Some(Win::PianoRoll) => {
                            let count = app.state.session.project.channels.len();
                            if count > 0 {
                                let next = (app.state.selected_channel as i32 + d).clamp(0, (count - 1) as i32) as usize;
                                app.state.selected_channel = next;
                                app.state.rack.select_only(next);
                            }
                        }
                        _ => {
                            let next = (i32::from(app.state.pattern()) + d).clamp(1, 999) as u16;
                            patterns::select(&mut app.state, next);
                        }
                    }
                    app.invalidate();
                }
                Edit::Escape => {
                    app.state.menu_open = None;
                    app.state.menu_sub = None;
                    app.state.playlist.popup = None;
                    app.state.piano.clear_selection();
                    app.invalidate();
                }
                Edit::Hint(msg) => {
                    app.say(msg.chars().take(256).collect());
                }
                Edit::Undo => {
                    let msg = history_ui::undo(&mut app.state);
                    app.say(msg.unwrap_or_else(|| "Nothing to undo".into()));
                    app.invalidate();
                }
                Edit::Redo => {
                    let msg = history_ui::redo(&mut app.state);
                    app.say(msg.unwrap_or_else(|| "Nothing to redo".into()));
                    app.invalidate();
                }
            }
        }
    }
}
