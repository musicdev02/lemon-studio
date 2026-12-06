// Copyright (C) 2026 Lemon Studio Dev
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! **Lemon Gross Beat**: a tempo-synced Time & Volume envelope shaper with 12 time-manipulation
//! slots (Half Speed, Tape Stop, Reverse, Stutter, Scratch, Beat Skip) and 10 volume-shaping
//! slots (Sidechain, Gates, Trance Gate, Swell, Tremolo), complete with dual-curve visualization.

use nih_plug::prelude::*;
use os_ui::{Canvas, Color, Rect};

use crate::gross_beat_dsp::{
    eval_time_delay_beats, eval_volume_gain, GrossBeat, Settings, SYNC_LEN_BEATS, SYNC_LEN_NAMES,
    TIME_SLOT_NAMES, VOL_SLOT_NAMES,
};
use crate::params::leading_number;
use crate::{Card, Control, Display, Kind, Mark, Setting, SmallFx, Sound, Spec};

const TIME_SLOT: usize = 0;
const VOL_SLOT: usize = 1;
const TIME_MIX: usize = 2;
const VOL_MIX: usize = 3;
const ATTACK: usize = 4;
const RELEASE: usize = 5;
const DECLICK: usize = 6;
const TENSION: usize = 7;
const SYNC_LEN: usize = 8;
const WET_MIX: usize = 9;
const PARAMS: usize = 10;

const SETTINGS: [Setting; PARAMS] = [
    Setting { id: "time-slot", name: "Time slot", range: (0, TIME_SLOT_NAMES.len() as i32 - 1), start: 0, magnet: Some(0) },
    Setting { id: "vol-slot", name: "Volume slot", range: (0, VOL_SLOT_NAMES.len() as i32 - 1), start: 0, magnet: Some(0) },
    Setting { id: "time-mix", name: "Time mix", range: (0, 100), start: 100, magnet: Some(100) },
    Setting { id: "vol-mix", name: "Volume mix", range: (0, 100), start: 100, magnet: Some(100) },
    Setting { id: "attack", name: "Attack", range: (0, 50), start: 5, magnet: Some(5) },
    Setting { id: "release", name: "Release", range: (0, 50), start: 10, magnet: Some(10) },
    Setting { id: "declick", name: "De-click", range: (1, 30), start: 5, magnet: Some(5) },
    Setting { id: "tension", name: "Tension", range: (-100, 100), start: 0, magnet: Some(0) },
    Setting { id: "sync-len", name: "Length", range: (0, SYNC_LEN_NAMES.len() as i32 - 1), start: 2, magnet: Some(2) },
    Setting { id: "wet-mix", name: "Mix", range: (0, 100), start: 100, magnet: Some(100) },
];

const CONTROLS: [Control; PARAMS] = [
    Control::Tile { id: "time-slot", x0: 8.0, y0: 150.0, x1: 230.0, y1: 193.0, caption: "Time slot" },
    Control::Tile { id: "vol-slot", x0: 238.0, y0: 150.0, x1: 460.0, y1: 193.0, caption: "Volume slot" },
    Control::Tile { id: "time-mix", x0: 8.0, y0: 201.0, x1: 115.0, y1: 244.0, caption: "Time mix" },
    Control::Tile { id: "vol-mix", x0: 123.0, y0: 201.0, x1: 230.0, y1: 244.0, caption: "Volume mix" },
    Control::Tile { id: "attack", x0: 238.0, y0: 201.0, x1: 345.0, y1: 244.0, caption: "Attack" },
    Control::Tile { id: "release", x0: 353.0, y0: 201.0, x1: 460.0, y1: 244.0, caption: "Release" },
    Control::Tile { id: "declick", x0: 8.0, y0: 252.0, x1: 115.0, y1: 295.0, caption: "De-click" },
    Control::Tile { id: "tension", x0: 123.0, y0: 252.0, x1: 230.0, y1: 295.0, caption: "Tension" },
    Control::Tile { id: "sync-len", x0: 238.0, y0: 252.0, x1: 345.0, y1: 295.0, caption: "Length" },
    Control::Tile { id: "wet-mix", x0: 353.0, y0: 252.0, x1: 460.0, y1: 295.0, caption: "Mix" },
];

pub const NAME: &str = "Lemon Gross Beat";

pub const SPEC: &Spec = &Spec {
    name: NAME,
    word: "GROSS BEAT",
    about: "Tempo-synced time-manipulation and volume-shaping envelope processor",
    settings: &SETTINGS,
    version: Some(1),
    any_version: false,
    fields: &[],
    tail: &[],
    blank: None,
    locate: None,
    size: (468, 332),
    cards: &[Card { x0: 8.0, x1: 460.0, y0: 26.0, y1: 142.0, heading: "TIME (AMBER) & VOLUME (GREEN) ENVELOPES" }],
    controls: &CONTROLS,
    display: Some(Display { r: Rect::new(15.0, 45.0, 438.0, 88.0), draw: curves }),
    mark: Mark { x: 459.0, y: 312.0, anchor: 1.0, stacked: false },
    hint: Some(Rect::new(8.0, 302.0, 444.0, 22.0)),
    labels: &[],
    text,
    parse,
    sound,
    rings: false,
};

fn text(id: usize, value: i32) -> String {
    match id {
        TIME_SLOT => TIME_SLOT_NAMES[value.clamp(0, TIME_SLOT_NAMES.len() as i32 - 1) as usize].into(),
        VOL_SLOT => VOL_SLOT_NAMES[value.clamp(0, VOL_SLOT_NAMES.len() as i32 - 1) as usize].into(),
        SYNC_LEN => SYNC_LEN_NAMES[value.clamp(0, SYNC_LEN_NAMES.len() as i32 - 1) as usize].into(),
        ATTACK | RELEASE | DECLICK => format!("{value} ms"),
        TENSION => {
            if value > 0 {
                format!("+{value}%")
            } else {
                format!("{value}%")
            }
        }
        _ => format!("{value}%"),
    }
}

fn parse(id: usize, value: &str) -> Option<i32> {
    let trimmed = value.trim();
    match id {
        TIME_SLOT => TIME_SLOT_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(trimmed))
            .map(|i| i as i32),
        VOL_SLOT => VOL_SLOT_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(trimmed))
            .map(|i| i as i32),
        SYNC_LEN => SYNC_LEN_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(trimmed))
            .map(|i| i as i32),
        _ => {
            let n = leading_number(trimmed)?;
            let (min, max) = SETTINGS[id].range;
            Some(n.round().clamp(f64::from(min), f64::from(max)) as i32)
        }
    }
}

fn curves(canvas: &mut Canvas, r: Rect, values: &[i32]) {
    let s = state(values);
    let loop_beats = SYNC_LEN_BEATS[(s.sync_len as usize).min(SYNC_LEN_BEATS.len() - 1)];

    // Background and 4-beat / 4-row grid.
    canvas.fill_rect(r, Color::rgb(0x1b2124));
    let grid = Color::rgb(0x2a3338);
    let cols = loop_beats.round() as usize;
    for c in 1..cols.max(1) {
        let x = r.x + r.w * (c as f32 / cols as f32);
        canvas.fill_rect(Rect::new(x.round(), r.y, 1.0, r.h), grid);
    }
    for row in 1..4 {
        let y = r.y + r.h * (row as f32 / 4.0);
        canvas.fill_rect(Rect::new(r.x, y.round(), r.w, 1.0), grid);
    }

    // 1:1 live reference line along top (zero delay).
    const SAMPLES: usize = 96;
    let max_delay = loop_beats.min(4.0).max(1.0);
    let pad = 4.0;
    let inner_h = (r.h - pad * 2.0).max(1.0);

    // Volume envelope curve (green, 0% bottom -> 100% top).
    let vol_mix = f64::from(s.vol_mix) / 100.0;
    let mut vol_pts = Vec::with_capacity(SAMPLES + 1);
    for i in 0..=SAMPLES {
        let p = i as f64 / SAMPLES as f64;
        let g = 1.0 + (eval_volume_gain(s.vol_slot, p, loop_beats, s.tension) - 1.0) * vol_mix;
        let x = r.x + r.w * p as f32;
        let y = r.y + pad + inner_h * (1.0 - g as f32);
        vol_pts.push((x, y));
    }
    canvas.polyline(&vol_pts, 1.75, Color::rgb(0x52d197));

    // Time envelope curve (amber, 0 delay top -> max_delay bottom).
    let time_mix = f64::from(s.time_mix) / 100.0;
    let mut time_pts = Vec::with_capacity(SAMPLES + 1);
    for i in 0..=SAMPLES {
        let p = i as f64 / SAMPLES as f64;
        let d = eval_time_delay_beats(s.time_slot, p, loop_beats, s.tension) * time_mix;
        let norm = (d / max_delay).clamp(0.0, 1.0) as f32;
        let x = r.x + r.w * p as f32;
        let y = r.y + pad + inner_h * norm;
        time_pts.push((x, y));
    }
    canvas.polyline(&time_pts, 2.0, Color::rgb(0xf2a14a));
}

fn state(values: &[i32]) -> Settings {
    let get = |i: usize| {
        let setting = &SETTINGS[i];
        values.get(i).copied().unwrap_or(setting.start).clamp(setting.range.0, setting.range.1)
    };
    Settings {
        time_slot: get(TIME_SLOT) as u8,
        vol_slot: get(VOL_SLOT) as u8,
        time_mix: get(TIME_MIX) as u8,
        vol_mix: get(VOL_MIX) as u8,
        attack_ms: get(ATTACK) as u8,
        release_ms: get(RELEASE) as u8,
        declick_ms: get(DECLICK) as u8,
        tension: get(TENSION) as i8,
        sync_len: get(SYNC_LEN) as u8,
        wet_mix: get(WET_MIX) as u8,
    }
}

impl Sound for GrossBeat {
    fn set(&mut self, values: &[i32]) {
        GrossBeat::set(self, state(values));
    }

    fn set_sample_rate(&mut self, rate: u32) {
        self.set_rate(rate);
    }

    fn reset(&mut self) {
        GrossBeat::reset(self);
    }

    fn follow_transport(&mut self, transport: &Transport) {
        self.follow(transport.playing, transport.pos_beats(), transport.pos_samples(), transport.tempo);
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        GrossBeat::process(self, left, right);
    }
}

fn sound(rate: u32, values: &[i32]) -> Box<dyn Sound> {
    Box::new(GrossBeat::new(rate, state(values)))
}

pub struct GrossBeatKind;

impl Kind for GrossBeatKind {
    const SPEC: &'static Spec = SPEC;
    const CLAP_ID: &'static str = "org.lemonstudio.lemon-gross-beat";
    const CLAP_DESCRIPTION: &'static str = "Tempo-synced time and volume envelope shaper";
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Delay,
        ClapFeature::Stereo,
        ClapFeature::Custom("lemonstudio:clocked-effect"),
    ];
    const VST3_CLASS_ID: [u8; 16] = *b"LemonStudioGrsBt";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Delay];
    const USES_TRANSPORT: bool = true;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;
}

pub type LemonGrossBeat = SmallFx<GrossBeatKind>;

os_plugkit::linked_clap_entry!(LemonGrossBeat);
