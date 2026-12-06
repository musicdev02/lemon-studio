// Copyright (C) 2026 Lemon Studio Dev
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! **Lemon Convolver**: a zero-latency partitioned FFT stereo convolution reverb with
//! 10 built-in stereo impulse response spaces, IR stretch/decay/reverse shaping, pre-delay,
//! wet low/high-cut filters, M/S width, and a live stereo IR waveform display.

use nih_plug::prelude::*;
use os_ui::{Canvas, Color, Rect};

use crate::convolver_dsp::{
    preview_ir_envelope, Convolver, Settings, REVERSE_NAMES, SPACE_NAMES,
};
use crate::params::leading_number;
use crate::{Card, Control, Display, Kind, Mark, Setting, SmallFx, Sound, Spec};

const SPACE: usize = 0;
const STRETCH: usize = 1;
const DECAY: usize = 2;
const REVERSE: usize = 3;
const PREDELAY: usize = 4;
const LOW_CUT: usize = 5;
const HIGH_CUT: usize = 6;
const WIDTH: usize = 7;
const DRY: usize = 8;
const WET: usize = 9;
const PARAMS: usize = 10;

const SETTINGS: [Setting; PARAMS] = [
    Setting { id: "space", name: "IR space", range: (0, SPACE_NAMES.len() as i32 - 1), start: 0, magnet: Some(0) },
    Setting { id: "stretch", name: "Stretch", range: (25, 200), start: 100, magnet: Some(100) },
    Setting { id: "decay", name: "Decay", range: (10, 100), start: 100, magnet: Some(100) },
    Setting { id: "reverse", name: "Direction", range: (0, 1), start: 0, magnet: Some(0) },
    Setting { id: "predelay", name: "Pre-delay", range: (0, 250), start: 12, magnet: Some(0) },
    Setting { id: "low-cut", name: "Low cut", range: (20, 1000), start: 80, magnet: Some(80) },
    Setting { id: "high-cut", name: "High cut", range: (1000, 20000), start: 12000, magnet: Some(12000) },
    Setting { id: "width", name: "Width", range: (0, 200), start: 100, magnet: Some(100) },
    Setting { id: "dry", name: "Dry", range: (0, 100), start: 100, magnet: Some(100) },
    Setting { id: "wet", name: "Wet", range: (0, 100), start: 35, magnet: Some(35) },
];

const CONTROLS: [Control; PARAMS] = [
    Control::Tile { id: "space", x0: 8.0, y0: 150.0, x1: 230.0, y1: 193.0, caption: "IR space" },
    Control::Tile { id: "stretch", x0: 238.0, y0: 150.0, x1: 345.0, y1: 193.0, caption: "Stretch" },
    Control::Tile { id: "decay", x0: 353.0, y0: 150.0, x1: 460.0, y1: 193.0, caption: "Decay" },
    Control::Choice { id: "reverse", x: 356.0, top: 57.0, names: &REVERSE_NAMES },
    Control::Tile { id: "predelay", x0: 8.0, y0: 201.0, x1: 152.0, y1: 244.0, caption: "Pre-delay" },
    Control::Tile { id: "low-cut", x0: 160.0, y0: 201.0, x1: 306.0, y1: 244.0, caption: "Low cut" },
    Control::Tile { id: "high-cut", x0: 314.0, y0: 201.0, x1: 460.0, y1: 244.0, caption: "High cut" },
    Control::Tile { id: "width", x0: 8.0, y0: 252.0, x1: 152.0, y1: 295.0, caption: "Width" },
    Control::Tile { id: "dry", x0: 160.0, y0: 252.0, x1: 306.0, y1: 295.0, caption: "Dry" },
    Control::Tile { id: "wet", x0: 314.0, y0: 252.0, x1: 460.0, y1: 295.0, caption: "Wet" },
];

pub const NAME: &str = "Lemon Convolver";

pub const SPEC: &Spec = &Spec {
    name: NAME,
    word: "CONVOLVER",
    about: "Zero-latency partitioned FFT stereo convolution reverb",
    settings: &SETTINGS,
    version: Some(1),
    any_version: false,
    fields: &[],
    tail: &[],
    blank: None,
    locate: None,
    size: (468, 332),
    cards: &[
        Card { x0: 8.0, x1: 334.0, y0: 26.0, y1: 142.0, heading: "IMPULSE RESPONSE" },
        Card { x0: 342.0, x1: 460.0, y0: 26.0, y1: 142.0, heading: "DIRECTION" },
    ],
    controls: &CONTROLS,
    display: Some(Display { r: Rect::new(15.0, 45.0, 312.0, 88.0), draw: waveform }),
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
        SPACE => SPACE_NAMES[value.clamp(0, SPACE_NAMES.len() as i32 - 1) as usize].into(),
        REVERSE => REVERSE_NAMES[value.clamp(0, 1) as usize].into(),
        PREDELAY => format!("{value} ms"),
        LOW_CUT | HIGH_CUT => format!("{value} Hz"),
        _ => format!("{value}%"),
    }
}

fn parse(id: usize, value: &str) -> Option<i32> {
    let trimmed = value.trim();
    match id {
        SPACE => SPACE_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(trimmed))
            .map(|i| i as i32),
        REVERSE => REVERSE_NAMES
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

fn waveform(canvas: &mut Canvas, r: Rect, values: &[i32]) {
    let s = state(values);
    canvas.fill_rect(r, Color::rgb(0x1b2124));
    let mid_y = r.y + r.h * 0.5;
    canvas.fill_rect(Rect::new(r.x, mid_y.round(), r.w, 1.0), Color::rgb(0x2c363b));

    let bins = 96usize;
    let env = preview_ir_envelope(s.space, s.stretch, s.decay, s.reverse, bins);
    let col_w = (r.w / bins as f32).max(1.0);
    let half_h = (r.h * 0.5 - 3.0).max(1.0);

    for (i, &(pl, pr)) in env.iter().enumerate() {
        let x = r.x + i as f32 * col_w;
        let hl = (pl * half_h).max(0.5);
        let hr = (pr * half_h).max(0.5);
        canvas.fill_rect(Rect::new(x, mid_y - hl, (col_w - 0.5).max(1.0), hl), Color::rgb(0xf0a64b));
        canvas.fill_rect(Rect::new(x, mid_y + 1.0, (col_w - 0.5).max(1.0), hr), Color::rgb(0x52c8b0));
    }
}

fn state(values: &[i32]) -> Settings {
    let get = |i: usize| {
        let setting = &SETTINGS[i];
        values.get(i).copied().unwrap_or(setting.start).clamp(setting.range.0, setting.range.1)
    };
    Settings {
        space: get(SPACE) as u8,
        stretch: get(STRETCH) as u16,
        decay: get(DECAY) as u8,
        reverse: get(REVERSE) != 0,
        predelay_ms: get(PREDELAY) as u16,
        low_cut_hz: get(LOW_CUT) as u16,
        high_cut_hz: get(HIGH_CUT) as u16,
        width: get(WIDTH) as u16,
        dry: get(DRY) as u8,
        wet: get(WET) as u8,
    }
}

impl Sound for Convolver {
    fn set(&mut self, values: &[i32]) {
        Convolver::set(self, state(values));
    }

    fn set_sample_rate(&mut self, rate: u32) {
        self.set_rate(rate);
    }

    fn reset(&mut self) {
        Convolver::reset(self);
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        Convolver::process(self, left, right);
    }
}

fn sound(rate: u32, values: &[i32]) -> Box<dyn Sound> {
    Box::new(Convolver::new(rate, state(values)))
}

pub struct ConvolverKind;

impl Kind for ConvolverKind {
    const SPEC: &'static Spec = SPEC;
    const CLAP_ID: &'static str = "org.lemonstudio.lemon-convolver";
    const CLAP_DESCRIPTION: &'static str = "Zero-latency partitioned FFT stereo convolution reverb";
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Reverb,
        ClapFeature::Stereo,
    ];
    const VST3_CLASS_ID: [u8; 16] = *b"LemonStudioCnvRv";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Reverb];
    const USES_TRANSPORT: bool = false;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;
}

pub type LemonConvolver = SmallFx<ConvolverKind>;

os_plugkit::linked_clap_entry!(LemonConvolver);
