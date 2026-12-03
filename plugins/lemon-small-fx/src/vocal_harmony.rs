// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Vocal Harmony's built-in effect and parameter editor.

use nih_plug::prelude::*;
use os_ui::Rect;

use crate::params::leading_number;
use crate::vocal_harmony_dsp::{Settings, VocalHarmony};
use crate::{Card, Control, Kind, Mark, Setting, SmallFx, Sound, Spec};

const ROOTS: [&str; 12] = ["C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B"];
const SCALES: [&str; 3] = ["Chromatic", "Major", "Minor"];

const SETTINGS: [Setting; 6] = [
    Setting { id: "root", name: "Key", range: (0, 11), start: 0, magnet: None },
    Setting { id: "scale", name: "Scale", range: (0, 2), start: 0, magnet: None },
    Setting { id: "correction", name: "Correction", range: (0, 100), start: 100, magnet: None },
    Setting { id: "response", name: "Response", range: (10, 250), start: 45, magnet: Some(45) },
    Setting { id: "interval", name: "Harmony interval", range: (-12, 12), start: 7, magnet: Some(0) },
    Setting { id: "harmony", name: "Harmony level", range: (0, 100), start: 30, magnet: None },
];

pub const NAME: &str = "Lemon Vocal Harmony";

pub const SPEC: &Spec = &Spec {
    name: NAME,
    word: "VOCAL HARMONY",
    about: "Live monophonic pitch correction and a separate harmony voice",
    settings: &SETTINGS,
    version: Some(1),
    any_version: false,
    fields: &[],
    tail: &[],
    blank: None,
    locate: None,
    size: (484, 204),
    cards: &[
        Card { x0: 9.0, x1: 238.0, y0: 24.0, y1: 160.0, heading: "PITCH CORRECTION" },
        Card { x0: 246.0, x1: 475.0, y0: 24.0, y1: 160.0, heading: "HARMONY" },
    ],
    controls: &[
        Control::Knob { id: "root", cx: 48.0, cy: 70.0, r: 18.0, caption: "Key", bipolar: false },
        Control::Choice { id: "scale", x: 105.0, top: 49.0, names: &SCALES },
        Control::Knob { id: "correction", cx: 62.0, cy: 122.0, r: 17.0, caption: "Correction", bipolar: false },
        Control::Knob { id: "response", cx: 163.0, cy: 122.0, r: 17.0, caption: "Response", bipolar: false },
        Control::Knob { id: "interval", cx: 307.0, cy: 91.0, r: 23.0, caption: "Interval", bipolar: true },
        Control::Knob { id: "harmony", cx: 414.0, cy: 91.0, r: 23.0, caption: "Level", bipolar: false },
    ],
    display: None,
    mark: Mark { x: 475.0, y: 183.0, anchor: 1.0, stacked: false },
    hint: Some(Rect::new(9.0, 172.0, 466.0, 22.0)),
    labels: &[],
    text,
    parse,
    sound,
    rings: true,
};

fn text(k: usize, v: i32) -> String {
    match k {
        0 => ROOTS[v.clamp(0, 11) as usize].into(),
        1 => SCALES[v.clamp(0, 2) as usize].into(),
        3 => format!("{v} ms"),
        4 => format!("{v:+} st"),
        _ => format!("{v}%"),
    }
}

fn parse(k: usize, raw: &str) -> Option<i32> {
    let typed = raw.trim().replace('#', "♯");
    let values: &[&str] = match k {
        0 => &ROOTS,
        1 => &SCALES,
        _ => &[],
    };
    let setting = SETTINGS.get(k)?;
    values.iter().position(|name| name.eq_ignore_ascii_case(&typed)).map(|i| i as i32)
        .or_else(|| leading_number(&typed).map(|v| (v.round() as i32).clamp(setting.range.0, setting.range.1)))
}

fn settings(values: &[i32]) -> Settings {
    let get = |i: usize| {
        let s = &SETTINGS[i];
        values.get(i).copied().unwrap_or(s.start).clamp(s.range.0, s.range.1)
    };
    Settings {
        root: get(0), scale: get(1), strength: f64::from(get(2)) / 100.0,
        response_ms: f64::from(get(3)), interval: get(4), harmony: get(5) as f32 / 100.0,
    }
}

struct VocalSound(VocalHarmony);

impl Sound for VocalSound {
    fn set(&mut self, values: &[i32]) {
        self.0.settings = settings(values);
    }
    fn set_sample_rate(&mut self, rate: u32) {
        self.0 = VocalHarmony::new(rate, self.0.settings);
    }
    fn reset(&mut self) {
        self.0.reset();
    }
    fn latency(&self) -> u32 {
        self.0.latency()
    }
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.0.process(left, right);
    }
}

fn sound(rate: u32, values: &[i32]) -> Box<dyn Sound> {
    Box::new(VocalSound(VocalHarmony::new(rate, settings(values))))
}

pub struct VocalHarmonyKind;

impl Kind for VocalHarmonyKind {
    const SPEC: &'static Spec = SPEC;
    const CLAP_ID: &'static str = "org.lemonstudio.lemon-vocal-harmony";
    const CLAP_DESCRIPTION: &'static str = "Realtime monophonic tuning and vocal harmony";
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::PitchShifter, ClapFeature::Stereo];
    const VST3_CLASS_ID: [u8; 16] = *b"LemonStudioVocal";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::PitchShift];
}

pub type LemonVocalHarmony = SmallFx<VocalHarmonyKind>;

os_plugkit::linked_clap_entry!(LemonVocalHarmony);
