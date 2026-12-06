// Copyright (C) 2026 Lemon Studio Dev
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! **Lemon WaveShaper**: an oversampled (1x / 2x / 4x) nonlinear transfer-function
//! waveshaper with 8 curve modes, pre/post gain, tension, asymmetry bias, bipolar/unipolar
//! polarity, automatic DC blocking, and a live transfer-function curve display.

use nih_plug::prelude::*;
use os_ui::{Canvas, Color, Rect};

use crate::params::leading_number;
use crate::waveshaper_dsp::{
    shape_sample, Settings, WaveShaper, CURVE_NAMES, OVERSAMPLE_NAMES, POLARITY_NAMES,
};
use crate::{Card, Control, Display, Kind, Mark, Setting, SmallFx, Sound, Spec};

const CURVE: usize = 0;
const PRE: usize = 1;
const TENSION: usize = 2;
const BIAS: usize = 3;
const OVERSAMPLE: usize = 4;
const POLARITY: usize = 5;
const POST: usize = 6;
const MIX: usize = 7;
const PARAMS: usize = 8;

const SETTINGS: [Setting; PARAMS] = [
    Setting { id: "curve", name: "Curve", range: (0, CURVE_NAMES.len() as i32 - 1), start: 0, magnet: Some(0) },
    Setting { id: "pre", name: "Pre-amp", range: (0, 24), start: 6, magnet: Some(0) },
    Setting { id: "tension", name: "Tension", range: (-100, 100), start: 0, magnet: Some(0) },
    Setting { id: "bias", name: "Bias", range: (-100, 100), start: 0, magnet: Some(0) },
    Setting { id: "oversample", name: "Oversampling", range: (0, 2), start: 2, magnet: Some(2) },
    Setting { id: "polarity", name: "Polarity", range: (0, 1), start: 0, magnet: Some(0) },
    Setting { id: "post", name: "Post gain", range: (-24, 12), start: 0, magnet: Some(0) },
    Setting { id: "mix", name: "Mix", range: (0, 100), start: 100, magnet: Some(100) },
];

const CONTROLS: [Control; PARAMS] = [
    Control::Tile { id: "curve", x0: 8.0, y0: 158.0, x1: 230.0, y1: 201.0, caption: "Curve" },
    Control::Tile { id: "pre", x0: 238.0, y0: 158.0, x1: 345.0, y1: 201.0, caption: "Pre-amp" },
    Control::Tile { id: "tension", x0: 353.0, y0: 158.0, x1: 460.0, y1: 201.0, caption: "Tension" },
    Control::Tile { id: "bias", x0: 8.0, y0: 209.0, x1: 152.0, y1: 252.0, caption: "Bias" },
    Control::Choice { id: "oversample", x: 356.0, top: 53.0, names: &OVERSAMPLE_NAMES },
    Control::Choice { id: "polarity", x: 356.0, top: 109.0, names: &POLARITY_NAMES },
    Control::Tile { id: "post", x0: 160.0, y0: 209.0, x1: 306.0, y1: 252.0, caption: "Post gain" },
    Control::Tile { id: "mix", x0: 314.0, y0: 209.0, x1: 460.0, y1: 252.0, caption: "Mix" },
];

pub const NAME: &str = "Lemon WaveShaper";

pub const SPEC: &Spec = &Spec {
    name: NAME,
    word: "WAVESHAPER",
    about: "Oversampled nonlinear transfer-function waveshaper and saturator",
    settings: &SETTINGS,
    version: Some(1),
    any_version: false,
    fields: &[],
    tail: &[],
    blank: None,
    locate: None,
    size: (468, 290),
    cards: &[
        Card { x0: 8.0, x1: 334.0, y0: 26.0, y1: 150.0, heading: "TRANSFER FUNCTION" },
        Card { x0: 342.0, x1: 460.0, y0: 26.0, y1: 150.0, heading: "QUALITY / MODE" },
    ],
    controls: &CONTROLS,
    display: Some(Display { r: Rect::new(15.0, 45.0, 312.0, 96.0), draw: transfer_curve }),
    mark: Mark { x: 459.0, y: 270.0, anchor: 1.0, stacked: false },
    hint: Some(Rect::new(8.0, 260.0, 444.0, 22.0)),
    labels: &[],
    text,
    parse,
    sound,
    rings: false,
};

fn text(id: usize, value: i32) -> String {
    match id {
        CURVE => CURVE_NAMES[value.clamp(0, CURVE_NAMES.len() as i32 - 1) as usize].into(),
        OVERSAMPLE => OVERSAMPLE_NAMES[value.clamp(0, 2) as usize].into(),
        POLARITY => POLARITY_NAMES[value.clamp(0, 1) as usize].into(),
        PRE | POST => {
            if value > 0 {
                format!("+{value} dB")
            } else {
                format!("{value} dB")
            }
        }
        TENSION | BIAS => {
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
        CURVE => CURVE_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(trimmed))
            .map(|i| i as i32),
        OVERSAMPLE => OVERSAMPLE_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(trimmed))
            .map(|i| i as i32),
        POLARITY => POLARITY_NAMES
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

fn transfer_curve(canvas: &mut Canvas, r: Rect, values: &[i32]) {
    let s = state(values);
    canvas.fill_rect(r, Color::rgb(0x1b2124));

    // Grid & center axes.
    let grid = Color::rgb(0x283136);
    let axis = Color::rgb(0x3a464d);
    for q in 1..4 {
        let gx = r.x + r.w * (q as f32 / 4.0);
        let gy = r.y + r.h * (q as f32 / 4.0);
        let c = if q == 2 { axis } else { grid };
        canvas.fill_rect(Rect::new(gx.round(), r.y, 1.0, r.h), c);
        canvas.fill_rect(Rect::new(r.x, gy.round(), r.w, 1.0), c);
    }

    // Diagonal 1:1 linear reference line.
    let pad = 4.0;
    let iw = (r.w - pad * 2.0).max(1.0);
    let ih = (r.h - pad * 2.0).max(1.0);
    canvas.polyline(
        &[(r.x + pad, r.bottom() - pad), (r.right() - pad, r.y + pad)],
        1.0,
        Color::rgb(0x415058),
    );

    // Shaped transfer curve (input X in [-1, 1] -> output Y in [-1, 1]).
    const SAMPLES: usize = 96;
    let mix = f32::from(s.mix) / 100.0;
    let mut pts = Vec::with_capacity(SAMPLES + 1);
    for i in 0..=SAMPLES {
        let u = i as f32 / SAMPLES as f32;
        let x_in = if s.unipolar { u } else { u * 2.0 - 1.0 };
        let y_shaped = shape_sample(x_in, s);
        let y_out = (x_in + (y_shaped - x_in) * mix).clamp(-1.0, 1.0);
        let px = r.x + pad + u * iw;
        let ny = if s.unipolar {
            y_out.abs().clamp(0.0, 1.0)
        } else {
            (y_out + 1.0) * 0.5
        };
        let py = r.bottom() - pad - ny * ih;
        pts.push((px, py));
    }
    canvas.polyline(&pts, 2.0, Color::rgb(0xf2a14a));
}

fn state(values: &[i32]) -> Settings {
    let get = |i: usize| {
        let setting = &SETTINGS[i];
        values.get(i).copied().unwrap_or(setting.start).clamp(setting.range.0, setting.range.1)
    };
    Settings {
        curve: get(CURVE) as u8,
        pre_db: get(PRE) as i8,
        tension: get(TENSION) as i8,
        bias: get(BIAS) as i8,
        oversample: get(OVERSAMPLE) as u8,
        unipolar: get(POLARITY) != 0,
        post_db: get(POST) as i8,
        mix: get(MIX) as u8,
    }
}

impl Sound for WaveShaper {
    fn set(&mut self, values: &[i32]) {
        WaveShaper::set(self, state(values));
    }

    fn set_sample_rate(&mut self, rate: u32) {
        self.set_rate(rate);
    }

    fn reset(&mut self) {
        WaveShaper::reset(self);
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        WaveShaper::process(self, left, right);
    }
}

fn sound(rate: u32, values: &[i32]) -> Box<dyn Sound> {
    Box::new(WaveShaper::new(rate, state(values)))
}

pub struct WaveShaperKind;

impl Kind for WaveShaperKind {
    const SPEC: &'static Spec = SPEC;
    const CLAP_ID: &'static str = "org.lemonstudio.lemon-waveshaper";
    const CLAP_DESCRIPTION: &'static str = "Oversampled nonlinear transfer-function waveshaper";
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Distortion,
        ClapFeature::Stereo,
    ];
    const VST3_CLASS_ID: [u8; 16] = *b"LemonStudioWvShp";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Distortion];
    const USES_TRANSPORT: bool = false;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;
}

pub type LemonWaveShaper = SmallFx<WaveShaperKind>;

os_plugkit::linked_clap_entry!(LemonWaveShaper);
