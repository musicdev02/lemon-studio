// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::collections::BTreeMap;

use serde::Serialize;

use crate::{
    app::{App, State},
    control::command::Command,
    control_ui, meters,
    mixer::{self, MCmd},
};

#[derive(Serialize)]
pub(super) struct Snapshot {
    selected: u16,
    tracks: BTreeMap<u16, Track>,
}

#[derive(Serialize)]
struct Track {
    #[serde(skip)]
    id: u32,
    name: String,
    volume: f64,
    pan: f64,
    muted: bool,
    solo: bool,
    armed: bool,
    peak_l: f64,
    peak_r: f64,
}

pub(super) enum Edit {
    Select { track: u16, scroll: bool },
    Set { track: u16, volume: Option<f64>, pan: Option<f64>, muted: Option<bool> },
    Solo { track: u16 },
    Arm { track: u16, armed: bool },
}

impl Edit {
    pub(super) fn levels(track: u16, volume: Option<f64>, pan: Option<f64>, muted: Option<bool>) -> Result<Self, String> {
        if volume.is_some_and(|v| !(0.0..=1.0).contains(&v))
            || pan.is_some_and(|v| !(-1.0..=1.0).contains(&v)) {
            return Err("Mixer fader must be between 0 and 1, and pan between -1 and 1".into());
        }
        Ok(Self::Set { track, volume, pan, muted })
    }
}

fn linear_peak(db: f32) -> f64 {
    if db <= meters::SILENT || !db.is_finite() {
        0.0
    } else {
        10.0f64.powf(f64::from(db) / 20.0).clamp(0.0, 2.0)
    }
}

impl Snapshot {
    pub(super) fn take(s: &mut State) -> Self {
        mixer::track_ids(s);
        let session = &s.session;
        let max = mixer::inserts(session);
        let enabled_inserts = session
            .project
            .mixer
            .iter()
            .filter(|m| m.index > 0 && m.index <= max && m.enabled)
            .count();
        let tracks: BTreeMap<_, _> = session
            .project
            .mixer
            .iter()
            .filter(|m| m.index <= max)
            .map(|m| {
                let name = mixer::name(session, m.index).chars().take(256).collect();
                let volume = m.volume.unwrap_or(0.8);
                let pan = m.pan.unwrap_or_default();
                let solo = m.index > 0 && m.enabled && enabled_inserts == 1;
                let (peak_l, peak_r) = s
                    .mixer
                    .meters
                    .get(usize::from(m.index))
                    .map_or((0.0, 0.0), |mt| (linear_peak(mt.db[0]), linear_peak(mt.db[1])));
                (
                    m.index,
                    Track {
                        id: m.id.0,
                        name,
                        volume,
                        pan,
                        muted: !m.enabled,
                        solo,
                        armed: m.armed,
                        peak_l,
                        peak_r,
                    },
                )
            })
            .collect();
        let selected = if tracks.contains_key(&s.selected_mixer) { s.selected_mixer } else { 0 };
        Self { selected, tracks }
    }

    pub(super) fn apply<'a>(&self, app: &mut App, edits: impl Iterator<Item = &'a Edit>) -> Result<(), String> {
        let s = &mut app.state;
        let mut commands = BTreeMap::new();
        let mut selection = None;
        let mut solos = Vec::new();
        let mut arms = Vec::new();
        for edit in edits {
            let &track = match edit {
                Edit::Select { track, .. }
                | Edit::Set { track, .. }
                | Edit::Solo { track }
                | Edit::Arm { track, .. } => track,
            };
            let old = self.tracks.get(&track).ok_or_else(|| format!("Mixer track {track} is outside the script snapshot"))?;
            let current = mixer::track(&s.session, track).filter(|m| m.id.0 == old.id && track <= mixer::inserts(&s.session))
                .ok_or_else(|| format!("Mixer track {track} moved or disappeared while the script ran"))?;
            match *edit {
                Edit::Select { scroll, .. } => selection = Some((track, scroll)),
                Edit::Solo { track } => solos.push(track),
                Edit::Arm { track, armed } => arms.push((track, armed)),
                Edit::Set { volume, pan, muted, .. } => {
                    let now = (current.volume.unwrap_or(0.8), current.pan.unwrap_or_default(), !current.enabled);
                    if volume.is_some() && old.volume != now.0 || pan.is_some() && old.pan != now.1 || muted.is_some() && old.muted != now.2 {
                        return Err(format!("Mixer track {track} changed while the script ran"));
                    }
                    let c = commands.entry(track).or_insert_with(|| Command::set_track(old.id));
                    let Command::SetTrack { volume: v, pan: p, enabled, .. } = c else { unreachable!() };
                    if let Some(volume) = volume { *v = (volume != now.0).then_some(volume); }
                    if let Some(pan) = pan { *p = (pan != now.1).then_some(pan); }
                    if let Some(muted) = muted { *enabled = (muted != now.2).then_some(!muted); }
                }
            }
        }
        let commands: Vec<_> = commands.into_values().filter(|c| {
            matches!(c, Command::SetTrack { volume: Some(_), .. } | Command::SetTrack { pan: Some(_), .. } | Command::SetTrack { enabled: Some(_), .. })
        }).collect();
        if !commands.is_empty() {
            control_ui::command(s, "MIDI script mixer edit", None, commands)?;
            app.invalidate();
        }
        for track in solos {
            let _ = mixer::run(app, MCmd::Solo(track));
            app.invalidate();
        }
        for (track, armed) in arms {
            let _ = app.arm_tracks(&[track], armed);
            app.invalidate();
        }
        if let Some((track, scroll)) = selection {
            mixer::select(&mut app.state, track, false);
            if scroll {
                app.scroll_mixer_track_into_view(track);
            }
            app.invalidate();
        }
        Ok(())
    }
}
