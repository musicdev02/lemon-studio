// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Step Repeat: a tempo-synced pattern for repeating or reversing the preceding stereo step.

use nih_plug::prelude::*;
use os_ui::{Canvas, Color, Rect};

use crate::params::leading_number;
use crate::step_repeat_dsp::{Repeat, Settings};
use crate::{Card, Control, Display, Kind, Mark, Setting, SmallFx, Sound, Spec};

const SUBDIVISION: usize = 0;
const AMOUNT: usize = 1;
const EDGE: usize = 2;
const FIRST_STEP: usize = 3;
const RATES: [u8; 6] = [1, 2, 3, 4, 6, 8];
const STEP_IDS: [&str; 16] = [
    "step-01", "step-02", "step-03", "step-04", "step-05", "step-06", "step-07", "step-08",
    "step-09", "step-10", "step-11", "step-12", "step-13", "step-14", "step-15", "step-16",
];
const STEP_NAMES: [&str; 16] = [
    "Step 1", "Step 2", "Step 3", "Step 4", "Step 5", "Step 6", "Step 7", "Step 8",
    "Step 9", "Step 10", "Step 11", "Step 12", "Step 13", "Step 14", "Step 15", "Step 16",
];
const DEFAULT_STEPS: [i32; 16] = [0, 100, 0, 0, 0, 0, 100, 50, 0, 100, 0, 0, 0, 100, 0, 100];
const DIRECTION: usize = FIRST_STEP + STEP_IDS.len();
const PARAMS: usize = DIRECTION + 1;
const DIRECTIONS: [&str; 2] = ["Repeat", "Reverse"];

const fn settings() -> [Setting; PARAMS] {
    let mut values = [const { Setting { id: "", name: "", range: (0, 100), start: 0, magnet: None } }; PARAMS];
    values[SUBDIVISION] = Setting {
        id: "subdivision", name: "Step rate", range: (0, RATES.len() as i32 - 1), start: 3, magnet: Some(3),
    };
    values[AMOUNT] = Setting { id: "amount", name: "Amount", range: (0, 100), start: 100, magnet: None };
    values[EDGE] = Setting { id: "edge", name: "Edge fade", range: (0, 30), start: 2, magnet: None };
    let mut i = 0;
    while i < STEP_IDS.len() {
        values[FIRST_STEP + i] = Setting {
            id: STEP_IDS[i], name: STEP_NAMES[i], range: (0, 100), start: DEFAULT_STEPS[i], magnet: None,
        };
        i += 1;
    }
    values[DIRECTION] = Setting { id: "direction", name: "Direction", range: (0, 1), start: 0, magnet: None };
    values
}

const SETTINGS: [Setting; PARAMS] = settings();

const fn controls() -> [Control; PARAMS] {
    let mut controls = [const { Control::Tile { id: "", x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0, caption: "" } }; PARAMS];
    controls[SUBDIVISION] = Control::Tile { id: "subdivision", x0: 8.0, y0: 118.0, x1: 150.0, y1: 161.0, caption: "Step rate" };
    controls[AMOUNT] = Control::Tile { id: "amount", x0: 158.0, y0: 118.0, x1: 300.0, y1: 161.0, caption: "Amount" };
    controls[EDGE] = Control::Tile { id: "edge", x0: 308.0, y0: 118.0, x1: 450.0, y1: 161.0, caption: "Edge fade" };
    let mut i = 0;
    while i < STEP_IDS.len() {
        let x = 8.0 + (i % 4) as f32 * 112.0;
        let y = 170.0 + (i / 4) as f32 * 47.0;
        controls[FIRST_STEP + i] = Control::Tile {
            id: STEP_IDS[i], x0: x, y0: y, x1: x + 106.0, y1: y + 41.0, caption: STEP_NAMES[i],
        };
        i += 1;
    }
    controls[DIRECTION] = Control::Choice { id: "direction", x: 349.0, top: 57.0, names: &DIRECTIONS };
    controls
}

const CONTROLS: [Control; PARAMS] = controls();

pub const NAME: &str = "Lemon Step Repeat";

pub const SPEC: &Spec = &Spec {
    name: NAME,
    word: "STEP REPEAT",
    about: "Replay the previous beat division forward or backward",
    settings: &SETTINGS,
    version: Some(1),
    any_version: false,
    fields: &[],
    tail: &[],
    blank: None,
    locate: None,
    size: (458, 394),
    cards: &[
        Card { x0: 8.0, x1: 322.0, y0: 26.0, y1: 110.0, heading: "WET PATTERN" },
        Card { x0: 330.0, x1: 450.0, y0: 26.0, y1: 110.0, heading: "DIRECTION" },
    ],
    controls: &CONTROLS,
    display: Some(Display { r: Rect::new(15.0, 45.0, 300.0, 56.0), draw: pattern }),
    mark: Mark { x: 449.0, y: 374.0, anchor: 1.0, stacked: false },
    hint: Some(Rect::new(8.0, 363.0, 434.0, 22.0)),
    labels: &[],
    text,
    parse,
    sound,
    rings: false,
};

fn text(id: usize, value: i32) -> String {
    match id {
        SUBDIVISION => format!("{} / beat", RATES[value.clamp(0, RATES.len() as i32 - 1) as usize]),
        DIRECTION => DIRECTIONS[value.clamp(0, 1) as usize].into(),
        EDGE => format!("{value} ms"),
        _ => format!("{value}%"),
    }
}

fn parse(id: usize, value: &str) -> Option<i32> {
    if id == DIRECTION {
        return DIRECTIONS.iter().position(|mode| mode.eq_ignore_ascii_case(value.trim())).map(|i| i as i32);
    }
    let value = leading_number(value)?;
    if id == SUBDIVISION {
        RATES.iter().position(|&n| f64::from(n) == value).map(|i| i as i32)
    } else {
        let (min, max) = SETTINGS[id].range;
        Some(value.round().clamp(f64::from(min), f64::from(max)) as i32)
    }
}

fn pattern(canvas: &mut Canvas, r: Rect, values: &[i32]) {
    let settings = state(values);
    let amount = f32::from(settings.amount) / 100.0;
    let width = r.w / STEP_IDS.len() as f32;
    for (i, level) in settings.levels.into_iter().enumerate() {
        let x = r.x + i as f32 * width;
        let cell = Rect::new(x + 2.0, r.y + 2.0, width - 4.0, r.h - 4.0);
        canvas.fill_rect(cell, Color::rgb(0x293638));
        let gain = amount * f32::from(level) / 100.0;
        let height = gain * cell.h;
        if height > 0.0 {
            let shade = if i % 4 == 0 { 0x7fdab9 } else { 0x4cb4a2 };
            canvas.fill_rect(Rect::new(cell.x, cell.bottom() - height, cell.w, height), Color::rgb(shade));
        }
    }
}

fn state(values: &[i32]) -> Settings {
    let get = |i: usize| {
        let setting = &SETTINGS[i];
        values.get(i).copied().unwrap_or(setting.start).clamp(setting.range.0, setting.range.1) as u8
    };
    Settings {
        levels: std::array::from_fn(|i| get(FIRST_STEP + i)),
        subdivisions: RATES[usize::from(get(SUBDIVISION))],
        amount: get(AMOUNT),
        edge_ms: get(EDGE),
        reverse: get(DIRECTION) != 0,
    }
}

impl Sound for Repeat {
    fn set(&mut self, values: &[i32]) {
        Repeat::set(self, state(values));
    }

    fn set_sample_rate(&mut self, rate: u32) {
        self.set_rate(rate);
    }

    fn reset(&mut self) {
        Repeat::reset(self);
    }

    fn follow_transport(&mut self, transport: &Transport) {
        self.follow(transport.playing, transport.pos_beats(), transport.pos_samples(), transport.tempo);
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        Repeat::process(self, left, right);
    }
}

fn sound(rate: u32, values: &[i32]) -> Box<dyn Sound> {
    Box::new(Repeat::new(rate, state(values)))
}

pub struct StepRepeatKind;

impl Kind for StepRepeatKind {
    const SPEC: &'static Spec = SPEC;
    const CLAP_ID: &'static str = "org.lemonstudio.lemon-step-repeat";
    const CLAP_DESCRIPTION: &'static str = "Sixteen-step, tempo-synced stereo repeat and reverse";
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect, ClapFeature::Delay, ClapFeature::Stereo,
        ClapFeature::Custom("lemonstudio:clocked-effect"),
    ];
    const VST3_CLASS_ID: [u8; 16] = *b"LemonStudioStRep";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Delay];
    const USES_TRANSPORT: bool = true;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;
}

pub type LemonStepRepeat = SmallFx<StepRepeatKind>;

os_plugkit::linked_clap_entry!(LemonStepRepeat);
