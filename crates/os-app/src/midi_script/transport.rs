// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use serde::Serialize;

use crate::{app::State, song_pos_ui};

#[derive(Clone, Copy, Serialize)]
pub(super) struct Snapshot {
    song: bool,
    ppq: u16,
    recording: bool,
    metronome: bool,
    pattern: Timeline,
    arrangement: Timeline,
}

#[derive(Clone, Copy, Serialize)]
struct Timeline {
    #[serde(skip)]
    id: Option<(u16, u32)>,
    #[serde(skip)]
    stored: u32,
    position: u32,
    length: u32,
}

pub(super) enum Edit {
    Mode(bool),
    Position { song: bool, ticks: u32 },
    Record,
    Metronome,
    StepEdit,
    Overdub,
    LoopRecord,
    CountDown,
    WaitForInput,
}

impl Snapshot {
    pub(super) fn take(s: &State) -> Self {
        let session = &s.session;
        let project = &session.project;
        let transport = &session.transport;
        let song = s.song_mode();
        let timeline = |song_mode, id, stored| Timeline {
            id,
            stored,
            position: if transport.playing() && transport.song() == song_mode {
                transport.tick().max(0.0) as u32
            } else {
                stored
            },
            length: song_pos_ui::range_in(s, song_mode).unwrap_or_default(),
        };
        Self {
            song,
            ppq: project.ppq,
            recording: s.session.rec.armed,
            metronome: crate::metronome::on(),
            pattern: timeline(false, Some((s.pattern(), project.pattern(s.pattern()).map_or(0, |p| p.id.0))), session.pat_pos),
            arrangement: timeline(true, project.arrangement().map(|a| (a.number, a.id.0)), session.song_pos),
        }
    }

    pub(super) fn validate<'a>(&self, s: &State, mut edits: impl Iterator<Item = &'a Edit>) -> Result<(), String> {
        let Some(first) = edits.next() else { return Ok(()) };
        let now = Self::take(s);
        let mut song = self.song;
        let mut checked_mode = false;
        for edit in std::iter::once(first).chain(edits) {
            match *edit {
                Edit::Mode(next) => {
                    if !checked_mode && song != now.song {
                        return Err("Playback mode changed while the MIDI script ran".into());
                    }
                    checked_mode = true;
                    song = next;
                }
                Edit::Position { song: target, ticks } => {
                    if !checked_mode && song != now.song {
                        return Err("Playback mode changed while the MIDI script ran".into());
                    }
                    checked_mode = true;
                    let (old, current) = if song { (self.arrangement, now.arrangement) } else { (self.pattern, now.pattern) };
                    if target != song || self.ppq != now.ppq || old.id != current.id
                        || old.length != current.length || old.stored != current.stored {
                        return Err("Playback position or timeline changed while the MIDI script ran".into());
                    }
                    if ticks >= old.length {
                        return Err("MIDI script playback position is outside the current timeline".into());
                    }
                }
                Edit::Record
                | Edit::Metronome
                | Edit::StepEdit
                | Edit::Overdub
                | Edit::LoopRecord
                | Edit::CountDown
                | Edit::WaitForInput => {}
            }
        }
        Ok(())
    }
}
