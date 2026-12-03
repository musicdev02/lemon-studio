// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The plugin editor: a child of the host's window (Win32, X11 on Linux, an NSView on macOS) that paints `view` with
//! the os-ui canvas, and the editor logic (platform independent): knob drags with the cursor held in place, the
//! switches, the loop's tempo and length, loading a loop, the slicing and dump menus, choosing and playing a slice,
//! its key and reverse switch. Parameter edits show and sound at once (`os_plugkit::vals`); the loop's edits change
//! the saved state the voices play.
//!
// spec: plugins/lemon-slicer.md §3–§5, plugins/host-link.md

use std::hash::BuildHasher;
use std::any::Any;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;

use nih_plug::prelude::*;
use os_hostlink::NoteOut;
use os_plugkit::vals::Vals;
use os_plugkit::MenuDef;
use os_ui::kit::menu::{Mark, MenuItem, MenuStyle};

use crate::params::{self, SlicerParams, NAMES};
use crate::state::{Slice, State, H_BEATS, H_BPM, H_METHOD, STRETCH_METHODS, T_AUTO_DUMP};
use crate::view::{self, Target, ViewState};
use crate::{dump, slicing, Deck, Shared, Source, SECOND_KEYS};

pub struct SlicerEditor {
    pub params: Arc<SlicerParams>,
    pub shared: Arc<Shared>,
    /// DPI scale as f32 bits.
    pub scale: AtomicU32,
    /// The open editor window (0 = closed): parameter changes post a repaint to it.
    #[cfg_attr(not(windows), allow(dead_code))]
    hwnd: Arc<AtomicIsize>,
    /// Linux and macOS: the open editor's thread waker, for the same.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    slot: os_plugkit::gui::Slot,
}

impl SlicerEditor {
    pub fn new(params: Arc<SlicerParams>, shared: Arc<Shared>) -> Self {
        SlicerEditor {
            params,
            shared,
            scale: AtomicU32::new(1f32.to_bits()),
            hwnd: Arc::new(AtomicIsize::new(0)),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            slot: Default::default(),
        }
    }

    fn notify(&self) {
        #[cfg(windows)]
        win32::post_changed(self.hwnd.load(Ordering::Acquire));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        os_plugkit::gui::notify(&self.slot);
    }
}

impl Editor for SlicerEditor {
    fn spawn(&self, parent: ParentWindowHandle, context: Arc<dyn GuiContext>) -> Box<dyn Any + Send> {
        let scale = f32::from_bits(self.scale.load(Ordering::Relaxed));
        match parent {
            #[cfg(windows)]
            ParentWindowHandle::Win32Hwnd(hwnd) => {
                Box::new(win32::open(hwnd, scale, self.params.clone(), self.shared.clone(), context, self.hwnd.clone()))
            }
            #[cfg(target_os = "linux")]
            ParentWindowHandle::X11Window(window) => Box::new(gui::open(window, scale, self.params.clone(), self.shared.clone(), context, &self.slot)),
            // macOS hosts set no scale (sizes are points): the editor paints at its window's backing scale.
            #[cfg(target_os = "macos")]
            ParentWindowHandle::AppKitNsView(view) => {
                let scale = os_plugkit::gui::backing_scale(view as usize);
                Box::new(gui::open(view as usize, scale, self.params.clone(), self.shared.clone(), context, &self.slot))
            }
            _ => {
                let _ = (context, scale);
                Box::new(())
            }
        }
    }

    fn size(&self) -> (u32, u32) {
        (view::W, view::H)
    }

    fn set_scale_factor(&self, factor: f32) -> bool {
        self.scale.store(factor.to_bits(), Ordering::Relaxed);
        true
    }

    fn param_value_changed(&self, _id: &str, _normalized_value: f32) {
        self.notify();
    }
    fn param_modulation_changed(&self, _id: &str, _modulation_offset: f32) {
        self.notify();
    }
    fn param_values_changed(&self) {
        self.notify();
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Laws

/// Pixels of drag for a knob's whole range.
pub const KNOB_PX: f32 = 200.0;
const FINE: f32 = 0.25;
/// The velocity a click on the well plays its slice at.
const PREVIEW_VELOCITY: f32 = 100.0 / 127.0;

// ---------------------------------------------------------------------------------------------------------------
// Menus

/// The slicing menu's entries (spec: plugins/fruity-slicer.md §3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slicing {
    BuiltIn,
    /// Dull, Medium, Sharp.
    Auto(usize),
    /// Slices to a beat: 6, 4, 3, 2, 1.
    Beats(u32),
    None,
    ZeroCross,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    None,
    Reset(String),
    CopyValue(String),
    PasteValue(String),
    TypeIn(String),
    Automate(String),
    Slice(Slicing),
    Method(i32),
    Dump(dump::Mode),
    AutoDump,
    SplitAt(u32),
    JoinPrevious(usize),
    SaveSlice,
    SaveLoop,
    ClearSecond,
    SendSlice,
    /// The chosen slice's root key (−1 = its own).
    Root(i32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuReq {
    Param(String),
    Slicing,
    Method,
    Dump,
    Key,
    SliceAudio(usize),
    SecondSource,
    About,
}

// ---------------------------------------------------------------------------------------------------------------
// Editor logic

/// The type-in ids of the loop's tempo and length (not parameters).
pub const BPM_ID: &str = "bpm";
pub const BEATS_ID: &str = "beats";
const NAME_ID: &str = "slice-name";

/// Something the window has to do after an event.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Repaint,
    /// Hide the cursor and hold it in place (knob drags).
    Lock,
    Menu(MenuReq, f32, f32),
    TypeIn(String, f32, f32),
    /// Ask the host for an automation clip of parameter `index` (host link).
    Automate(usize),
    OpenDialog,
    SaveSlice(usize),
    SaveLoop,
    SendSlice(usize),
    /// Send these notes to the host for the channel's current pattern (host link `Notes`).
    Notes { notes: Vec<NoteOut>, automatic: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Btn {
    Left,
    Right,
    Middle,
}

enum Drag {
    Knob { id: String, v: f32 },
    Marker { index: usize, frame: f64, limits: (u32, u32), kit_version: u64 },
}

pub struct Logic {
    pub vals: Vals,
    pub params: Arc<SlicerParams>,
    pub shared: Arc<Shared>,
    pub view: ViewState,
    pub hits: Vec<view::Hit>,
    drag: Option<Drag>,
    /// Hint text (a tab before the right-aligned part).
    pub hint: String,
    copied: Option<f32>,
    pub hosted: bool,
    /// Writes to the state from the editor, and how many of them the host was told of (`take_edit`).
    made: std::cell::Cell<u64>,
    told: u64,
    /// The key a click on the well is playing.
    playing: Option<(Source, u8)>,
    chosen: [usize; 2],
    /// The waveform's columns and the kit version they were made for.
    peaks: (u64, Vec<(f32, f32)>),
}

impl Logic {
    /// The parameters, for a write to the state from the editor: counted for the host (`take_edit`).
    fn raw(&self) -> &Arc<SlicerParams> {
        self.made.set(self.made.get() + 1);
        &self.params
    }

    /// Whether the host is to be told of edits made since the last call (host link `Edited`): once a drag is let go,
    /// so a drag is one edit.
    pub fn take_edit(&mut self) -> bool {
        if self.made.get() == self.told || self.drag.is_some() {
            return false;
        }
        self.told = self.made.get();
        true
    }

    pub fn new(params: Arc<SlicerParams>, shared: Arc<Shared>, ctx: Option<Arc<dyn GuiContext>>) -> Self {
        let vals = Vals::new(&*params, params.live.clone(), ctx);
        Logic { vals, params, shared, view: ViewState::default(), hits: Vec::new(), drag: None, hint: String::new(), copied: None, hosted: false, made: std::cell::Cell::new(0), told: 0, playing: None, chosen: [0; 2], peaks: (u64::MAX, Vec::new()) }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn hit(&self, x: f32, y: f32) -> Option<Target> {
        self.hits.iter().rev().find(|h| h.r.contains(x, y)).map(|h| h.t.clone())
    }

    fn name(id: &str) -> String {
        NAMES.iter().find(|(i, _)| *i == id).map_or_else(|| id.to_string(), |(_, n)| n.to_string())
    }

    fn state(&self) -> State {
        match self.view.source {
            Source::A => self.params.state(),
            Source::B => self.params.second_state().unwrap_or_default(),
        }
    }

    fn deck(&self) -> &Deck {
        self.shared.deck(self.view.source)
    }

    fn has_second(&self) -> bool {
        self.params.has_second()
    }

    fn frames(&self) -> usize {
        self.deck().sample().map_or(0, |s| s.frames())
    }

    fn slice_limit(&self) -> usize {
        match self.view.source {
            Source::A => 128 - SECOND_KEYS,
            Source::B => SECOND_KEYS,
        }
    }

    fn choose_source(&mut self, source: Source) {
        if source != self.view.source && !self.dragging() {
            self.play(None);
            self.chosen[self.view.source.index()] = self.view.chosen;
            self.view.source = source;
            self.view.chosen = self.chosen[source.index()].min(self.state().slices.len().saturating_sub(1));
            self.peaks.0 = u64::MAX;
        }
    }

    fn chosen(&self, st: &State) -> usize {
        self.view.chosen.min(st.slices.len().saturating_sub(1))
    }

    /// The loop changed: store it and play it.
    fn commit(&mut self, st: &State) {
        match self.view.source {
            Source::A => self.shared.set_state(self.raw(), st),
            Source::B => self.shared.set_second_state(self.raw(), st, true),
        }
    }

    fn can_assign(&self, st: &State, key: i32) -> bool {
        match self.view.source {
            Source::A => key == -1 || (0..128).contains(&key) && (!self.has_second() || key >= SECOND_KEYS as i32),
            Source::B => (0..SECOND_KEYS as i32).contains(&key)
                && st.slices.iter().enumerate().all(|(index, slice)| index == self.chosen(st) || slice.root != key),
        }
    }

    fn hint_for(&self, t: Option<&Target>) -> String {
        let st = self.state();
        match t {
            Some(Target::Knob(id)) => format!("{}: {}", Self::name(id), self.vals.text(id)),
            Some(Target::Switch(id)) => format!("{}\t{}", Self::name(id), if self.vals.norm(id) > 0.5 { "on" } else { "off" }),
            Some(Target::Source(Source::A)) => "Edit source A".into(),
            Some(Target::Source(Source::B)) => "Edit source B · Right-click for options".into(),
            Some(Target::Bpm) => format!("Loop tempo: {:.3} BPM", st.bpm()),
            Some(Target::Beats) => format!("Loop length: {:.2} beats", st.beats()),
            Some(Target::Load) => "Load a loop".into(),
            Some(Target::Slicing) => format!("Slicing\t{} slices", st.slices.len()),
            Some(Target::Method) => STRETCH_METHODS.get(st.i32(H_METHOD) as usize).copied().unwrap_or("Transient").into(),
            Some(Target::Dump) => {
                if self.hosted { "Dump to piano roll".into() } else { "Dump to piano roll\tin Lemon Studio".into() }
            }
            Some(Target::Well) => {
                let i = self.view.mouse.map_or(0, |(x, _)| slice_at(&st, view::frame_at(x, self.frames())));
                match st.slices.get(i) {
                    Some(s) => format!("Slice {}{}\t{}", i + 1, if s.name.is_empty() { String::new() } else { format!(": {}", s.name()) }, view::key_name(st.key_of(i))),
                    None => "No slices".into(),
                }
            }
            Some(Target::Marker(i)) => {
                let frame = match self.drag {
                    Some(Drag::Marker { frame, .. }) => frame.round() as u32,
                    _ => st.slices.get(*i).map_or(0, |slice| slice.start),
                };
                format!("Drag slice {} start\tFrame {frame}", i + 1)
            }
            Some(Target::Name) => "Rename the selected slice".into(),
            Some(Target::Key) => {
                let i = self.chosen(&st);
                match st.slices.get(i) {
                    Some(s) => format!("Slice key: {}{}", view::key_name(st.key_of(i)), if s.root < 0 { " (default)" } else { "" }),
                    None => String::new(),
                }
            }
            Some(Target::Rev) => {
                let i = self.chosen(&st);
                format!("Reverse slice\t{}", if st.slices.get(i).is_some_and(|s| s.reversed()) { "on" } else { "off" })
            }
            Some(Target::Logo) => "Lemon Slicer".into(),
            None => String::new(),
        }
    }

    fn reset(&mut self, id: &str) {
        let d = self.vals.default_norm(id);
        self.vals.edit(id, d);
    }

    fn play(&mut self, key: Option<u8>) {
        if let Ok(mut q) = self.shared.previews.lock() {
            if let Some((source, key)) = self.playing.take() {
                q.push((source, key, 0.0, false));
            }
            if let Some(key) = key {
                let source = self.view.source;
                q.push((source, key, PREVIEW_VELOCITY, true));
                self.playing = Some((source, key));
            }
        }
    }

    pub fn down(&mut self, x: f32, y: f32, btn: Btn, m: Mods, _dbl: bool) -> Vec<Act> {
        self.view.mouse = Some((x, y));
        let Some(mut t) = self.hit(x, y) else { return vec![] };
        if btn == Btn::Right && matches!(t, Target::Marker(_)) {
            t = Target::Well;
        }
        let mut acts = vec![Act::Repaint];
        let has = self.frames() > 0;
        match (&t, btn) {
            (Target::Knob(id) | Target::Switch(id), Btn::Left) if m.alt => self.reset(id),
            (Target::Knob(id) | Target::Switch(id), Btn::Middle) => self.reset(id),
            (Target::Knob(id), Btn::Left) => {
                self.vals.begin(id);
                self.drag = Some(Drag::Knob { id: id.clone(), v: self.vals.norm(id) });
                self.view.pressed = Some(t.clone());
                acts.push(Act::Lock);
            }
            (Target::Switch(id), Btn::Left) => {
                let on = self.vals.norm(id) > 0.5;
                self.vals.edit(id, if on { 0.0 } else { 1.0 });
            }
            (Target::Knob(id) | Target::Switch(id), Btn::Right) => acts.push(Act::Menu(MenuReq::Param(id.clone()), x, y)),
            (Target::Source(source), Btn::Left) => self.choose_source(*source),
            (Target::Source(Source::B), Btn::Right) => acts.push(Act::Menu(MenuReq::SecondSource, x, y)),
            (Target::Bpm, Btn::Left | Btn::Right) if has => acts.push(Act::TypeIn(BPM_ID.into(), x, y)),
            (Target::Beats, Btn::Left | Btn::Right) if has => acts.push(Act::TypeIn(BEATS_ID.into(), x, y)),
            (Target::Load, Btn::Left) => acts.push(Act::OpenDialog),
            (Target::Slicing, Btn::Left | Btn::Right) if has => acts.push(Act::Menu(MenuReq::Slicing, view::SLICE.x, view::SLICE.bottom())),
            (Target::Method, Btn::Left | Btn::Right) => acts.push(Act::Menu(MenuReq::Method, view::METHOD.x, view::METHOD.bottom())),
            (Target::Dump, Btn::Left | Btn::Right) => acts.push(Act::Menu(MenuReq::Dump, view::DUMP.x, view::DUMP.bottom())),
            (Target::Marker(index), Btn::Left) => {
                let st = self.state();
                if let Some(limits) = st.marker_bounds(*index, self.frames()) {
                    self.view.chosen = *index;
                    self.view.pressed = Some(t.clone());
                    self.drag = Some(Drag::Marker {
                        index: *index,
                        frame: f64::from(st.slices[*index].start),
                        limits,
                        kit_version: self.deck().kit_version.load(Ordering::Acquire),
                    });
                    acts.push(Act::Lock);
                }
            }
            (Target::Well, Btn::Left | Btn::Right) if has => {
                let st = self.state();
                let frame = view::frame_at(x, self.frames());
                let i = slice_at(&st, frame);
                if i < st.slices.len() {
                    self.view.chosen = i;
                    if btn == Btn::Right {
                        acts.push(Act::Menu(MenuReq::SliceAudio(frame), x, y));
                    } else {
                        self.view.pressed = Some(Target::Well);
                        let key = u8::try_from(st.key_of(i)).ok().filter(|&k| k < 128);
                        self.play(key);
                    }
                }
            }
            (Target::Name, Btn::Left) if !self.state().slices.is_empty() => {
                acts.push(Act::TypeIn(NAME_ID.into(), view::NAME.x, view::NAME.y));
            }
            (Target::Key, Btn::Left | Btn::Right) if !self.state().slices.is_empty() => acts.push(Act::Menu(MenuReq::Key, view::KEY_BOX.x, view::KEY_BOX.bottom())),
            (Target::Rev, Btn::Left) => {
                let mut st = self.state();
                let i = self.chosen(&st);
                if let Some(s) = st.slices.get_mut(i) {
                    s.flags ^= 1;
                    self.commit(&st);
                }
            }
            (Target::Logo, Btn::Left | Btn::Right) => acts.push(Act::Menu(MenuReq::About, x, y)),
            _ => {}
        }
        self.hint = self.hint_for(Some(&t));
        acts
    }

    /// Mouse movement during a locked drag (logical px since the last event).
    pub fn delta(&mut self, dx: f32, dy: f32, m: Mods) -> Vec<Act> {
        let marker_frames = matches!(self.drag, Some(Drag::Marker { .. })).then(|| self.frames());
        match self.drag.as_mut() {
            Some(Drag::Knob { id, v }) => {
                let f = if m.ctrl { FINE } else { 1.0 };
                *v = (*v - dy * f / KNOB_PX).clamp(0.0, 1.0);
                self.vals.set(id, *v);
            }
            Some(Drag::Marker { frame, limits: (min, max), .. }) => {
                let scale = if m.ctrl {
                    1.0
                } else {
                    marker_frames.unwrap_or(0) as f64 / f64::from(view::WAVE.w)
                };
                *frame = (*frame + f64::from(dx) * scale).clamp(f64::from(*min), f64::from(*max));
            }
            None => return vec![],
        }
        self.hint = self.hint_for(self.view.pressed.as_ref());
        vec![Act::Repaint]
    }

    pub fn up(&mut self, _btn: Btn) -> Vec<Act> {
        self.play(None);
        match self.drag.take() {
            Some(Drag::Knob { id, .. }) => self.vals.end(&id),
            Some(Drag::Marker { index, frame, kit_version, .. })
                if kit_version == self.deck().kit_version.load(Ordering::Acquire) =>
            {
                let mut st = self.state();
                let frame = frame.round() as u32;
                if let Some(slice) = st.slices.get_mut(index).filter(|slice| slice.start != frame) {
                    slice.start = frame;
                    self.commit(&st);
                }
            }
            _ => {}
        }
        self.view.pressed = None;
        vec![Act::Repaint]
    }

    pub fn moved(&mut self, x: f32, y: f32, _m: Mods) -> Vec<Act> {
        self.view.mouse = Some((x, y));
        if self.drag.is_none() {
            let t = self.hit(x, y);
            self.hint = self.hint_for(t.as_ref());
        }
        vec![Act::Repaint]
    }

    pub fn leave(&mut self) -> Vec<Act> {
        self.view.mouse = None;
        self.hint.clear();
        vec![Act::Repaint]
    }

    /// Wheel: a knob moves a step (10 cents / 1 ms; ctrl: 1), a switch flips, the tempo and length move by one.
    pub fn wheel(&mut self, x: f32, y: f32, notches: f32, m: Mods) -> Vec<Act> {
        let Some(t) = self.hit(x, y) else { return vec![] };
        let d = notches.signum();
        let mut acts = vec![Act::Repaint];
        match &t {
            Target::Knob(id) => {
                let step = if !m.ctrl && [params::PITCH_ID, params::STRETCH_ID].contains(&id.as_str()) { 10.0 } else { 1.0 };
                let plain = self.vals.plain(id) + d * step;
                self.vals.edit_plain(id, plain);
            }
            Target::Switch(id) => self.vals.edit(id, if d > 0.0 { 1.0 } else { 0.0 }),
            Target::Bpm if self.frames() > 0 => {
                let st = self.state();
                acts.extend(self.set_tempo(Some(st.bpm() + f64::from(d)), None));
            }
            Target::Beats if self.frames() > 0 => {
                let st = self.state();
                acts.extend(self.set_tempo(None, Some(st.beats() + f64::from(d))));
            }
            _ => return vec![],
        }
        self.hint = self.hint_for(Some(&t));
        acts
    }

    /// Sets the loop's tempo or length; the other follows, so the loop keeps its length in seconds (spec:
    /// plugins/fruity-slicer.md §1.1).
    pub fn set_tempo(&mut self, bpm: Option<f64>, beats: Option<f64>) -> Option<Act> {
        let mut st = self.state();
        let secs = self.deck().sample().map(|s| s.frames() as f64 / f64::from(s.rate.max(1))).filter(|s| *s > 0.0);
        let secs = secs?;
        let (bpm, beats) = match (bpm, beats) {
            (Some(t), _) => {
                let t = t.clamp(10.0, 522.0);
                (t, t * secs / 60.0)
            }
            (None, Some(b)) => {
                // The length's own range, then the one that keeps the tempo it gives in the tempo's range.
                let b = b.clamp(0.25, 512.0).clamp(10.0 * secs / 60.0, 522.0 * secs / 60.0);
                ((b * 60.0 / secs).clamp(10.0, 522.0), b)
            }
            (None, None) => return None,
        };
        if st.bpm() == f64::from(bpm as f32) && st.beats() == f64::from(beats as f32) {
            return None;
        }
        st.set_f32(H_BPM, bpm as f32);
        st.set_f32(H_BEATS, beats as f32);
        self.commit(&st);
        self.auto_dump()
    }

    pub fn menu(&self, req: &MenuReq) -> MenuDef<Cmd> {
        let mut m = MenuDef::new(MenuStyle::Context);
        match req {
            MenuReq::Param(id) => {
                m.head(&Self::name(id), Cmd::None);
                m.add(MenuItem::item("Reset"), Cmd::Reset(id.clone()));
                m.sep(Cmd::None);
                m.add(MenuItem::item("Copy value"), Cmd::CopyValue(id.clone()));
                m.add(MenuItem::item("Paste value").enabled(self.copied.is_some()), Cmd::PasteValue(id.clone()));
                if [params::PITCH_ID, params::ATTACK_ID, params::DECAY_ID, params::STRETCH_ID].contains(&id.as_str()) {
                    m.add(MenuItem::item("Enter value..."), Cmd::TypeIn(id.clone()));
                }
                m.sep(Cmd::None);
                m.add(MenuItem::item("Create automation clip").enabled(self.hosted), Cmd::Automate(id.clone()));
            }
            MenuReq::Slicing => {
                let has_cues = self.deck().loaded_path().to_lowercase().ends_with(".wav");
                m.head("Slicing", Cmd::None);
                m.add(MenuItem::item("Use sample built-in slicing").enabled(has_cues), Cmd::Slice(Slicing::BuiltIn));
                m.sep(Cmd::None);
                for (i, name) in ["Dull auto-slicing", "Medium auto-slicing", "Sharp auto-slicing"].into_iter().enumerate() {
                    m.add(MenuItem::item(name), Cmd::Slice(Slicing::Auto(i)));
                }
                m.sep(Cmd::None);
                for (n, name) in [(6, "1/6 beat"), (4, "1/4 beat"), (3, "1/3 beat"), (2, "1/2 beat"), (1, "Beat")] {
                    m.add(MenuItem::item(name), Cmd::Slice(Slicing::Beats(n)));
                }
                m.sep(Cmd::None);
                m.add(MenuItem::item("No slicing"), Cmd::Slice(Slicing::None));
                m.sep(Cmd::None);
                m.add(MenuItem::item("Zero-cross check slices"), Cmd::Slice(Slicing::ZeroCross));
            }
            MenuReq::Method => {
                let method = self.state().i32(H_METHOD) as usize;
                m.head("Stretching method", Cmd::None);
                for (i, name) in STRETCH_METHODS.into_iter().enumerate() {
                    m.add(MenuItem::item(name).mark(Mark::Radio(i == method)), Cmd::Method(i as i32));
                }
            }
            MenuReq::Dump => {
                let ok = self.hosted && self.frames() > 0 && !self.state().slices.is_empty();
                m.head("Dump to piano roll", Cmd::None);
                for (name, mode) in dump::Mode::MENU {
                    m.add(MenuItem::item(name).enabled(ok), Cmd::Dump(mode));
                }
                m.sep(Cmd::None);
                let auto = self.hosted && self.view.source == Source::A && !self.has_second();
                m.add(MenuItem::item("Auto dump").enabled(auto).mark(Mark::Check(auto && self.state().switch(T_AUTO_DUMP))), Cmd::AutoDump);
            }
            MenuReq::Key => {
                let st = self.state();
                let i = self.chosen(&st);
                let root = st.slices.get(i).map_or(-1, |s| s.root);
                m.head("Slice key", Cmd::None);
                if self.view.source == Source::A {
                    m.add(MenuItem::item(&format!("Default ({})", view::key_name(60 + i as i32))).mark(Mark::Radio(root < 0)), Cmd::Root(-1));
                    m.sep(Cmd::None);
                }
                for oct in 0..=10 {
                    let mut sub = MenuDef::new(MenuStyle::Context);
                    for k in (oct * 12..(oct * 12 + 12).min(128)).filter(|&k| self.can_assign(&st, k)) {
                        sub.add(MenuItem::item(&view::key_name(k)).mark(Mark::Radio(k == root)), Cmd::Root(k));
                    }
                    if !sub.items.is_empty() {
                        m.submenu(&format!("Octave {oct}"), sub, Cmd::None);
                    }
                }
            }
            MenuReq::SliceAudio(frame) => {
                let st = self.state();
                let frames = self.frames();
                let index = slice_at(&st, *frame);
                let split = u32::try_from(*frame).ok().filter(|&f| split_index(&st, frames, f, self.slice_limit()).is_some());
                m.add(MenuItem::item("Split slice here").enabled(split.is_some()),
                    split.map_or(Cmd::None, Cmd::SplitAt));
                m.add(MenuItem::item("Join with previous slice").enabled(can_join(&st, frames, index)), Cmd::JoinPrevious(index));
                m.sep(Cmd::None);
                m.add(MenuItem::item("Save slice as WAV…"), Cmd::SaveSlice);
                m.add(MenuItem::item("Save loop with markers…"), Cmd::SaveLoop);
                if self.hosted {
                    m.add(MenuItem::item("Send slice to Sampler"), Cmd::SendSlice);
                }
            }
            MenuReq::SecondSource => {
                m.add(MenuItem::item("Remove source B").enabled(self.has_second()), Cmd::ClearSecond);
            }
            MenuReq::About => {
                m.head("Lemon Slicer", Cmd::None);
                m.add(MenuItem::item(&format!("Version {}", env!("CARGO_PKG_VERSION"))).enabled(false), Cmd::None);
                m.add(MenuItem::item("Lemon Studio's recreation of Fruity Slicer").enabled(false), Cmd::None);
            }
        }
        m
    }

    pub fn pick(&mut self, _req: &MenuReq, cmd: Cmd, x: f32, y: f32) -> Vec<Act> {
        match cmd {
            Cmd::None => {}
            Cmd::Reset(id) => self.reset(&id),
            Cmd::CopyValue(id) => self.copied = Some(self.vals.norm(&id)),
            Cmd::PasteValue(id) => {
                if let Some(v) = self.copied {
                    self.vals.edit(&id, v);
                }
            }
            Cmd::TypeIn(id) => return vec![Act::TypeIn(id, x, y)],
            Cmd::Automate(id) => return NAMES.iter().position(|(i, _)| *i == id).map(Act::Automate).into_iter().collect(),
            Cmd::Slice(s) => self.slice(s),
            Cmd::Method(method) => {
                let mut st = self.state();
                st.set_i32(H_METHOD, method);
                self.commit(&st);
            }
            Cmd::Dump(original) => return self.dump(original).map(|notes| Act::Notes { notes, automatic: false }).into_iter().collect(),
            Cmd::AutoDump if self.view.source == Source::A && !self.has_second() => {
                let mut st = self.state();
                st.set_switch(T_AUTO_DUMP, !st.switch(T_AUTO_DUMP));
                self.commit(&st);
            }
            Cmd::SplitAt(frame) => {
                let mut st = self.state();
                if let Some(index) = split_index(&st, self.frames(), frame, self.slice_limit()) {
                    let mut slice = Slice::at(frame);
                    slice.flags = u8::from(st.slices[index - 1].reversed());
                    st.slices.insert(index, slice);
                    if self.view.source == Source::B {
                        crate::assign_second_keys(&mut st);
                    }
                    self.view.chosen = index;
                    self.commit(&st);
                }
            }
            Cmd::JoinPrevious(index) => {
                let mut st = self.state();
                if can_join(&st, self.frames(), index) {
                    st.slices.remove(index);
                    self.view.chosen = index - 1;
                    self.commit(&st);
                }
            }
            Cmd::SaveSlice => return vec![Act::SaveSlice(self.chosen(&self.state()))],
            Cmd::SaveLoop => return vec![Act::SaveLoop],
            Cmd::ClearSecond if self.has_second() => {
                self.choose_source(Source::A);
                self.shared.clear_second(self.raw());
            }
            Cmd::ClearSecond | Cmd::AutoDump => {},
            Cmd::SendSlice if self.hosted => return vec![Act::SendSlice(self.chosen(&self.state()))],
            Cmd::SendSlice => {},
            Cmd::Root(k) => {
                let mut st = self.state();
                let i = self.chosen(&st);
                if self.can_assign(&st, k) && let Some(s) = st.slices.get_mut(i) {
                    s.root = k;
                    self.commit(&st);
                }
            }
        }
        vec![Act::Repaint]
    }

    /// Cuts the loop again (the slicing menu).
    pub fn slice(&mut self, how: Slicing) {
        let Some(s) = self.deck().sample() else { return };
        let mut st = self.state();
        let frames = s.frames();
        st.slices = match how {
            Slicing::BuiltIn => {
                let info = std::fs::read(self.deck().loaded_path()).map(|b| slicing::wav_info(&b)).unwrap_or_default();
                let b = slicing::builtin(&info, frames);
                if b.is_empty() {
                    return;
                }
                b
            }
            Slicing::Auto(i) => slicing::auto(&s.left, &s.right, s.rate, slicing::AUTO_DB[i.min(2)]),
            Slicing::Beats(n) => {
                let beats = if st.beats() > 0.0 { st.beats() } else { f64::from(slicing::guess_tempo(frames, s.rate).0) };
                slicing::by_beats(frames, beats, n)
            }
            Slicing::None => {
                let path = st.path().replace('\\', "/");
                let name = path.rsplit('/').next().unwrap_or("").to_string();
                let stem = name.rsplit_once('.').map_or(name.as_str(), |(a, _)| a).to_string();
                slicing::whole(&stem)
            }
            Slicing::ZeroCross => {
                let mut sl = st.slices.clone();
                slicing::zero_cross(&mut sl, &s.left, &s.right, s.rate);
                sl
            }
        };
        if self.view.source == Source::B && !crate::assign_second_keys(&mut st) {
            self.hint = "Source B supports up to 60 slices".into();
            return;
        }
        self.view.chosen = self.view.chosen.min(st.slices.len().saturating_sub(1));
        self.commit(&st);
    }

    /// Dump the loop's slices at the project tempo, or at the loop's tempo if the host gave none.
    pub fn dump(&self, mode: dump::Mode) -> Option<Vec<NoteOut>> {
        let s = self.deck().sample()?;
        let st = self.state();
        let tempo = self.shared.tempo().unwrap_or_else(|| if st.bpm() > 0.0 { st.bpm() } else { 120.0 });
        let seed = std::hash::RandomState::new().hash_one(());
        let notes = dump::apply(&st, s.frames(), s.rate, tempo, mode, seed);
        (!notes.is_empty()).then_some(notes)
    }

    fn auto_dump(&self) -> Option<Act> {
        // The host's automatic dump replaces the whole channel. Dual-source patterns may contain notes for both.
        if !self.hosted || self.view.source == Source::B || self.has_second() {
            return None;
        }
        let notes = dump::automatic(&self.state(), self.frames());
        (!notes.is_empty()).then_some(Act::Notes { notes, automatic: true })
    }

    fn send_notes(&mut self, notes: Vec<NoteOut>, automatic: bool, send: impl Fn(os_hostlink::Cmd, isize) -> isize) {
        // Consume the edit notification here when the host takes its automatically generated notes.
        let editor_edit = automatic && self.take_edit();
        let token = os_hostlink::post_note_batch(os_hostlink::NoteBatch { notes, editor_edit });
        if token == 0 || send(os_hostlink::Cmd::Notes, token) == 0 {
            os_hostlink::take_note_batch(token);
            if editor_edit {
                send(os_hostlink::Cmd::Edited, 0);
            }
        }
    }

    /// The value text a type-in box starts with.
    pub fn value_text(&self, id: &str) -> String {
        let st = self.state();
        match id {
            BPM_ID => format!("{:.3}", st.bpm()),
            BEATS_ID => format!("{:.2}", st.beats()),
            NAME_ID => st.slices.get(self.chosen(&st)).map_or_else(String::new, Slice::name),
            _ => self.vals.text(id),
        }
    }

    /// Applies a typed value.
    pub fn typed(&mut self, id: &str, text: &str) -> Option<Act> {
        let num = || text.trim().trim_end_matches(|c: char| c.is_alphabetic() || c.is_whitespace()).parse::<f64>().ok();
        match id {
            BPM_ID => return self.set_tempo(num(), None),
            BEATS_ID => return self.set_tempo(None, num()),
            NAME_ID => {
                let mut st = self.state();
                let index = self.chosen(&st);
                let Some(slice) = st.slices.get_mut(index) else { return None };
                if slice.name() == text {
                    return None;
                }
                if text.len() > u8::MAX as usize || text.contains(['\r', '\n', '\0']) {
                    self.hint = "Slice names must fit within 255 bytes on one line".into();
                    return Some(Act::Repaint);
                }
                slice.name = text.as_bytes().to_vec();
                // Names are saved metadata. Keep the active kit and its voices playing.
                match self.view.source {
                    Source::A => self.raw().set_raw(st.to_bytes()),
                    Source::B => self.shared.set_second_state(self.raw(), &st, false),
                }
                return Some(Act::Repaint);
            }
            params::STRETCH_ID => {
                if let Some(v) = params::parse_stretch(text) {
                    self.vals.edit_plain(id, v as f32);
                }
            }
            _ => {
                if let Some(n) = self.vals.parse(id, text) {
                    self.vals.edit(id, n);
                }
            }
        }
        None
    }

    /// Loads a loop (the open dialog's file).
    pub fn load(&mut self, path: &str) -> Option<Act> {
        if let Err(e) = self.shared.load_source(self.view.source, path, &self.params) {
            self.hint = e;
            return None;
        }
        self.raw();
        self.view.chosen = 0;
        self.auto_dump()
    }

    fn save_slice(&mut self, index: usize, path: &Path) {
        let result = save_wav(path, |file| self.write_slice(index, file));
        self.hint = wav_notice(result, format!("Saved slice {}", index + 1), "slice");
    }

    fn save_loop(&mut self, path: &Path) {
        let result = save_wav(path, |file| {
            let sample = self.deck().sample().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The loop file is unavailable"))?;
            let mut writer = BufWriter::new(file);
            slicing::write_marked_loop(&mut writer, &sample, &self.state().slices)?;
            writer.flush()?;
            writer.get_ref().sync_all()
        });
        self.hint = wav_notice(result, "Saved loop with markers".into(), "loop with markers");
    }

    fn write_slice(&self, index: usize, file: &mut std::fs::File) -> io::Result<()> {
        let source = self.deck().sample().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The loop file is unavailable"))?;
        let mut writer = BufWriter::new(file);
        crate::dsp::write_slice_wav(&mut writer, &source, &self.state(), index)?;
        writer.flush()?;
        writer.get_ref().sync_all()
    }

    /// A published slice lives in the user folder so a saved project can reopen it after the editor closes.
    fn send_slice(&mut self, index: usize, directory: Option<&Path>, send: impl FnOnce(os_hostlink::Cmd, isize) -> isize) {
        if !self.hosted {
            self.hint = "Sending a slice requires Lemon Studio".into();
            return;
        }
        let publish = || {
            let directory = directory.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Lemon Studio's user folder is unavailable"))?;
            std::fs::create_dir_all(directory)?;
            let prefix = format!("Slice {}-", index + 1);
            let mut staged = tempfile::Builder::new().prefix(&prefix).suffix(".wav").tempfile_in(directory)?;
            self.write_slice(index, staged.as_file_mut())?;
            let path = staged.path().to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The slice path is not UTF-8"))?.to_owned();
            staged.keep().map_err(|e| e.error)?;
            Ok::<_, io::Error>(path)
        };
        let path = match publish() {
            Ok(path) => path,
            Err(error) => {
                self.hint = format!("Could not send slice ({error})");
                return;
            }
        };
        let destination = os_hostlink::AudioTo::Channel;
        os_hostlink::post_audio(&path, destination);
        if send(os_hostlink::Cmd::Audio, destination as isize) == 1 {
            self.hint = format!("Sent slice {} to Sampler", index + 1);
        } else {
            if os_hostlink::cancel_audio(&path) {
                let _ = std::fs::remove_file(&path);
            }
            self.hint = "Lemon Studio did not take the slice".into();
        }
    }

    /// The waveform's columns for the well (made again when the sample changes).
    fn peaks(&mut self) -> &[(f32, f32)] {
        let v = self.deck().kit_version.load(Ordering::Acquire);
        if self.peaks.0 != v {
            let cols = view::WAVE.w as usize;
            self.peaks = (v, self.deck().sample().map_or_else(Vec::new, |s| peaks(&s.left, &s.right, cols)));
        }
        &self.peaks.1
    }

    /// Paints the editor; `hint` is drawn when the host does not show it.
    pub fn paint(&mut self, c: &mut os_ui::Canvas, palette: &os_theme::Palette) {
        let mut st = self.state();
        if let Some(Drag::Marker { index, frame, kit_version, .. }) = self.drag
            && kit_version == self.deck().kit_version.load(Ordering::Acquire)
            && let Some(slice) = st.slices.get_mut(index)
        {
            slice.start = frame.round() as u32;
        }
        let frames = self.frames();
        let can_dump = self.hosted;
        self.view.chosen = self.chosen(&st);
        let hint = if self.hosted { String::new() } else { self.hint.clone() };
        self.peaks();
        let look = view::Look { state: &st, frames, peaks: &self.peaks.1, can_dump, has_second: self.has_second() };
        self.hits = view::paint(c, palette, &self.vals, &self.view, &look, &hint);
    }
}

/// Stage the WAV in the destination directory and publish it only after a complete write.
fn save_wav(path: &Path, write: impl FnOnce(&mut std::fs::File) -> io::Result<()>) -> io::Result<()> {
    let path = if path.extension().is_none() { path.with_extension("wav") } else { path.to_path_buf() };
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let mut staged = tempfile::Builder::new().prefix(".lemon-slice-").tempfile_in(parent)?;
    write(staged.as_file_mut())?;
    staged.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

fn wav_notice(result: io::Result<()>, success: String, what: &str) -> String {
    match result {
        Ok(()) => success,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => "A file with that name already exists".into(),
        Err(error) => format!("Could not save {what} ({error})"),
    }
}

/// The slice the frame is in (the last one starting at or before it).
pub fn slice_at(st: &State, frame: usize) -> usize {
    st.slices.iter().rposition(|s| s.start as usize <= frame).unwrap_or(0)
}

/// The location of a playable new slice, strictly inside its parent range.
fn split_index(st: &State, frames: usize, frame: u32, limit: usize) -> Option<usize> {
    if st.slices.len() >= limit || frame as usize >= frames {
        return None;
    }
    let index = slice_at(st, frame as usize);
    let slice = st.slices.get(index)?;
    let next = st.slices.get(index + 1);
    (frame > slice.start && next.is_none_or(|s| frame < s.start)).then_some(index + 1)
}

fn can_join(st: &State, frames: usize, index: usize) -> bool {
    let Some(previous) = index.checked_sub(1).and_then(|i| st.slices.get(i)) else { return false };
    st.slices.get(index).is_some_and(|s| (s.start as usize) < frames && s.start > previous.start)
}

/// The low and high of the summed channels in `cols` columns.
pub fn peaks(left: &[f32], right: &[f32], cols: usize) -> Vec<(f32, f32)> {
    let n = left.len().min(right.len());
    if n == 0 || cols == 0 {
        return Vec::new();
    }
    (0..cols)
        .map(|c| {
            let (a, b) = (c * n / cols, ((c + 1) * n / cols).max(c * n / cols + 1).min(n));
            (a..b).fold((0.0f32, 0.0f32), |(lo, hi), i| {
                let v = (left[i] + right[i]) * 0.5;
                (lo.min(v), hi.max(v))
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// The window

#[cfg(windows)]
mod win32 {
    use std::path::PathBuf;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::Arc;

    use nih_plug::prelude::GuiContext;
    use os_plugkit::win::{self as pw, CursorLock};
    use os_theme::Palette;
    use os_ui::Canvas;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OPENFILENAMEW};
    use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    use super::{Act, Btn, Logic, Mods};
    use crate::params::SlicerParams;
    use crate::view;
    use crate::Shared;

    const TIMER: usize = 1;
    const WM_CHANGED: u32 = WM_APP + 1;

    struct Win {
        hwnd: HWND,
        canvas: Canvas,
        buf: Vec<u32>,
        scale: f32,
        size: (u32, u32),
        logic: Logic,
        palette: Palette,
        last_hint: String,
        lock: CursorLock,
        tracking: bool,
        slot: Arc<AtomicIsize>,
        /// What was painted last (repaint when it changes): the values, the saved state.
        last_sig: u64,
        last_raw: u64,
    }

    /// Owns the window; dropping it closes the editor.
    pub struct Handle(isize, Arc<AtomicIsize>, Arc<Shared>);

    // SAFETY: the handle is only an HWND value; the wrapper drops it on the GUI thread.
    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            self.1.store(0, Ordering::Release);
            self.2.editor_open.store(false, Ordering::Relaxed);
            unsafe { DestroyWindow(self.0 as HWND) };
        }
    }

    pub fn post_changed(hwnd: isize) {
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_CHANGED, 0, 0) };
        }
    }

    fn mods() -> Mods {
        let (ctrl, shift, alt) = pw::mods();
        Mods { ctrl, shift, alt }
    }

    pub fn open(parent: *mut c_void, scale: f32, params: Arc<SlicerParams>, shared: Arc<Shared>, ctx: Arc<dyn GuiContext>, slot: Arc<AtomicIsize>) -> Handle {
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let px = |v: u32| (v as f32 * scale).round() as u32;
        let size = (px(view::W), px(view::H));
        shared.editor_open.store(true, Ordering::Relaxed);
        unsafe {
            let class = pw::register("LemonSlicerView", Some(wndproc));
            let win = Box::new(Win {
                hwnd: std::ptr::null_mut(),
                canvas: Canvas::new(size.0, size.1, scale).expect("canvas"),
                buf: vec![0; (size.0 * size.1) as usize],
                scale,
                size,
                logic: Logic::new(params, shared.clone(), Some(ctx)),
                palette: os_plugkit::palette(),
                last_hint: String::new(),
                lock: CursorLock::default(),
                tracking: false,
                slot: slot.clone(),
                last_sig: 0,
                last_raw: u64::MAX,
            });
            let title = pw::wide("Lemon Slicer");
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                size.0 as i32,
                size.1 as i32,
                parent as HWND,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                Box::into_raw(win) as *const c_void,
            );
            slot.store(hwnd as isize, Ordering::Release);
            SetTimer(hwnd, TIMER, 50, None);
            Handle(hwnd as isize, slot, shared)
        }
    }

    unsafe fn state(hwnd: HWND) -> Option<&'static mut Win> {
        let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Win;
        if p.is_null() { None } else { Some(unsafe { &mut *p }) }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            if msg == WM_NCCREATE {
                let cs = lp as *const CREATESTRUCTW;
                let w = (*cs).lpCreateParams as *mut Win;
                (*w).hwnd = hwnd;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, w as isize);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            if msg == WM_NCDESTROY {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Win;
                if !p.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    (*p).slot.store(0, Ordering::Release);
                    drop(Box::from_raw(p));
                }
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let Some(w) = state(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
            if msg == os_hostlink::message() {
                return w.host_link(wp, lp);
            }
            match msg {
                WM_PAINT => {
                    w.paint();
                    0
                }
                WM_ERASEBKGND => 1,
                WM_TIMER | WM_CHANGED => {
                    w.poll();
                    0
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN => {
                    SetFocus(hwnd);
                    let (x, y) = w.mouse(lp);
                    let btn = match msg {
                        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => Btn::Right,
                        WM_MBUTTONDOWN => Btn::Middle,
                        _ => Btn::Left,
                    };
                    let acts = w.logic.down(x, y, btn, mods(), msg == WM_LBUTTONDBLCLK);
                    if !acts.contains(&Act::Lock) {
                        SetCapture(hwnd);
                    }
                    w.run(acts);
                    0
                }
                WM_MOUSEMOVE => {
                    if !w.tracking {
                        let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        TrackMouseEvent(&mut tme);
                        w.tracking = true;
                    }
                    if let Some((dx, dy)) = w.lock.delta() {
                        if dx != 0 || dy != 0 {
                            let acts = w.logic.delta(dx as f32 / w.scale, dy as f32 / w.scale, mods());
                            w.run(acts);
                        }
                        return 0;
                    }
                    let (x, y) = w.mouse(lp);
                    let acts = w.logic.moved(x, y, mods());
                    w.run(acts);
                    0
                }
                WM_MOUSELEAVE => {
                    w.tracking = false;
                    if !w.lock.locked() && !w.logic.dragging() {
                        let acts = w.logic.leave();
                        w.run(acts);
                    }
                    0
                }
                WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                    w.lock.unlock();
                    ReleaseCapture();
                    let acts = w.logic.up(Btn::Left);
                    w.run(acts);
                    0
                }
                WM_CAPTURECHANGED => {
                    if w.logic.dragging() && lp as HWND != hwnd {
                        w.lock.unlock();
                        let acts = w.logic.up(Btn::Left);
                        w.run(acts);
                    }
                    0
                }
                WM_MOUSEWHEEL => {
                    let mut r: RECT = std::mem::zeroed();
                    GetWindowRect(hwnd, &mut r);
                    let (sx, sy) = pw::xy(lp);
                    let (x, y) = ((sx - r.left) as f32 / w.scale, (sy - r.top) as f32 / w.scale);
                    let notches = ((wp >> 16) & 0xffff) as u16 as i16 as f32 / 120.0;
                    let acts = w.logic.wheel(x, y, notches, mods());
                    w.run(acts);
                    0
                }
                WM_DESTROY => {
                    KillTimer(hwnd, TIMER);
                    w.lock.unlock();
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }

    impl Win {
        fn mouse(&self, l: LPARAM) -> (f32, f32) {
            let (x, y) = pw::xy(l);
            (x as f32 / self.scale, y as f32 / self.scale)
        }

        fn screen(&self, x: f32, y: f32) -> (i32, i32) {
            pw::to_screen(self.hwnd, (x * self.scale) as i32, (y * self.scale) as i32)
        }

        fn invalidate(&self) {
            unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
        }

        /// Timer / parameter change: expire confirmed overlay values; repaint when something changed.
        fn poll(&mut self) {
            let gone = self.logic.vals.expire();
            let sig = self.logic.vals.signature();
            let raw = self.logic.params.raw_version.load(Ordering::Acquire);
            if gone || sig != self.last_sig || raw != self.last_raw {
                self.invalidate();
            }
            if self.logic.hint != self.last_hint {
                self.last_hint = self.logic.hint.clone();
                if self.logic.hosted {
                    os_hostlink::to_host(self.hwnd as isize, os_hostlink::Cmd::Changed, 0);
                }
            }
            if self.logic.take_edit() && self.logic.hosted {
                os_hostlink::to_host(self.hwnd as isize, os_hostlink::Cmd::Edited, 0);
            }
        }

        fn run(&mut self, acts: Vec<Act>) {
            let mut repaint = false;
            for a in acts {
                match a {
                    Act::Repaint => repaint = true,
                    Act::Lock => self.lock.lock(self.hwnd),
                    Act::Menu(req, x, y) => {
                        let def = self.logic.menu(&req);
                        let (sx, sy) = self.screen(x, y);
                        if let Some(cmd) = pw::popup(self.hwnd, sx, sy, &def, &self.palette, self.scale) {
                            let acts = self.logic.pick(&req, cmd, x, y);
                            self.run(acts);
                        }
                        repaint = true;
                    }
                    Act::TypeIn(id, x, y) => {
                        let (sx, sy) = self.screen(x, y);
                        let cur = self.logic.value_text(&id);
                        if let Some(t) = pw::type_in(self.hwnd, sx, sy, &cur, self.scale)
                            && let Some(act) = self.logic.typed(&id, &t)
                        {
                            self.run(vec![act]);
                        }
                        repaint = true;
                    }
                    Act::Automate(i) => {
                        os_hostlink::to_host(self.hwnd as isize, os_hostlink::Cmd::Automate, i as isize);
                    }
                    Act::OpenDialog => {
                        if let Some(path) = file_dialog(self.hwnd, None)
                            && let Some(act) = self.logic.load(&path.to_string_lossy())
                        {
                            self.run(vec![act]);
                        }
                        repaint = true;
                    }
                    Act::SaveSlice(index) => {
                        if let Some(path) = file_dialog(self.hwnd, Some(("Save slice as WAV", format!("Slice {}.wav", index + 1)))) {
                            self.logic.save_slice(index, &path);
                        }
                        repaint = true;
                    }
                    Act::SaveLoop => {
                        if let Some(path) = file_dialog(self.hwnd, Some(("Save loop with markers", "Loop with markers.wav".into()))) {
                            self.logic.save_loop(&path);
                        }
                        repaint = true;
                    }
                    Act::SendSlice(index) => {
                        let directory = os_paths::user_file("Slicer slices");
                        let hwnd = self.hwnd as isize;
                        self.logic.send_slice(index, directory.as_deref(), |cmd, arg| os_hostlink::to_host(hwnd, cmd, arg));
                        repaint = true;
                    }
                    Act::Notes { notes, automatic } => {
                        let hwnd = self.hwnd as isize;
                        self.logic.send_notes(notes, automatic, |cmd, arg| os_hostlink::to_host(hwnd, cmd, arg));
                    }
                }
            }
            if repaint {
                self.invalidate();
            }
        }

        /// Answers the host (spec `plugins/host-link.md`): one page, the hint line. Unknown commands return 0.
        unsafe fn host_link(&mut self, wp: WPARAM, lp: LPARAM) -> LRESULT {
            use os_hostlink::{Cmd, PageIcon};
            let Some(cmd) = Cmd::from_usize(wp) else { return 0 };
            match cmd {
                Cmd::Hello => {
                    self.logic.hosted = true;
                    self.invalidate();
                    os_hostlink::VERSION as LRESULT
                }
                Cmd::PageCount => 1,
                Cmd::PageIcon => PageIcon::Sample as LRESULT,
                Cmd::GetPage | Cmd::SetPage => 0,
                Cmd::Metrics => os_hostlink::pack_size(view::W, view::H),
                Cmd::Hint => {
                    if lp != 0 {
                        // SAFETY: the host passes a `HintBuf` of its own process (spec: host-link.md).
                        unsafe { &mut *(lp as *mut os_hostlink::HintBuf) }.set(&self.logic.hint);
                    }
                    1
                }
                Cmd::Changed | Cmd::Note | Cmd::Automate | Cmd::Audio | Cmd::Resizable | Cmd::SetSize | Cmd::Notes | Cmd::Edited => 0,
            }
        }

        fn paint(&mut self) {
            let (hdc, ps) = pw::begin_paint(self.hwnd);
            self.logic.paint(&mut self.canvas, &self.palette);
            self.last_sig = self.logic.vals.signature();
            self.last_raw = self.logic.params.raw_version.load(Ordering::Acquire);
            self.buf.resize((self.size.0 * self.size.1) as usize, 0);
            self.canvas.copy_to_xrgb(&mut self.buf);
            pw::blit(hdc, &self.buf, self.size.0, self.size.1);
            pw::end_paint(self.hwnd, &ps);
        }
    }

    /// The native file dialog. Returns None when cancelled.
    fn file_dialog(owner: HWND, save_as: Option<(&'static str, String)>) -> Option<PathBuf> {
        if os_plugkit::no_modal() {
            return None;
        }
        let mut file = vec![0u16; 1024];
        let save = save_as.is_some();
        let title = pw::wide(save_as.as_ref().map_or("Loop to slice", |&(title, _)| title));
        if let Some((_, name)) = save_as {
            let name = pw::wide(&name);
            file[..name.len()].copy_from_slice(&name);
        }
        let filter: Vec<u16> = if save { "WAV files\0*.wav\0\0" } else { "Audio files\0*.wav;*.flac;*.ogg;*.wv;*.aif;*.aiff;*.mp3;*.m4a\0All files\0*.*\0\0" }.encode_utf16().collect();
        let wav = pw::wide("wav");
        unsafe {
            let mut ofn: OPENFILENAMEW = std::mem::zeroed();
            ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
            ofn.hwndOwner = owner;
            ofn.lpstrFilter = filter.as_ptr();
            ofn.lpstrFile = file.as_mut_ptr();
            ofn.nMaxFile = file.len() as u32;
            ofn.lpstrTitle = title.as_ptr();
            ofn.Flags = OFN_NOCHANGEDIR;
            let confirmed = if save {
                ofn.lpstrDefExt = wav.as_ptr();
                GetSaveFileNameW(&mut ofn)
            } else {
                ofn.Flags |= OFN_FILEMUSTEXIST;
                GetOpenFileNameW(&mut ofn)
            };
            if confirmed == 0 {
                return None;
            }
        }
        let end = file.iter().position(|&c| c == 0).unwrap_or(file.len());
        use std::os::windows::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_wide(&file[..end])))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod gui {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use nih_plug::prelude::GuiContext;
    use os_hostlink::{Cmd, PageIcon, Peer};
    use os_plugkit::gui::{self as px, Button, Input, Window};
    use os_theme::Palette;
    use os_ui::Canvas;

    use super::{Act, Btn, Logic, Mods};
    use crate::params::SlicerParams;
    use crate::view;
    use crate::Shared;

    struct Ed {
        win: Window,
        canvas: Canvas,
        buf: Vec<u32>,
        scale: f32,
        size: (u32, u32),
        logic: Logic,
        palette: Palette,
        last_hint: String,
        dirty: bool,
        link: Arc<Peer>,
    }

    impl Drop for Ed {
        fn drop(&mut self) {
            self.link.unregister();
        }
    }

    /// Owns the editor thread; dropping it closes the editor.
    pub struct Handle(Option<px::EditorThread>, Arc<Shared>);

    impl Drop for Handle {
        fn drop(&mut self) {
            self.0.take();
            self.1.editor_open.store(false, Ordering::Relaxed);
        }
    }

    pub fn open(parent: px::Parent, scale: f32, params: Arc<SlicerParams>, shared: Arc<Shared>, ctx: Arc<dyn GuiContext>, slot: &px::Slot) -> Handle {
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let size = ((view::W as f32 * scale).round() as u32, (view::H as f32 * scale).round() as u32);
        let sh = shared.clone();
        let wake = slot.clone();
        let link = Peer::register(parent as u64, vec![PageIcon::Sample], (view::W, view::H), move || px::notify(&wake));
        let peer = link.clone();
        let thread = px::spawn(parent, size, slot, move |win| {
            let Ok(canvas) = Canvas::new(size.0, size.1, scale) else { return };
            let logic = Logic::new(params, shared, Some(ctx));
            let ed = Ed { win, canvas, buf: Vec::new(), scale, size, logic, palette: os_plugkit::palette(), last_hint: String::new(), dirty: true, link: peer };
            ed.run();
        });
        if thread.is_none() {
            link.unregister();
        }
        sh.editor_open.store(thread.is_some(), Ordering::Relaxed);
        Handle(thread, sh)
    }

    fn btn(b: Button) -> Btn {
        match b {
            Button::Left => Btn::Left,
            Button::Right => Btn::Right,
            Button::Middle => Btn::Middle,
        }
    }

    impl Ed {
        fn run(mut self) {
            while let Some(input) = self.win.next() {
                match input {
                    Input::Expose => self.dirty = true,
                    Input::Tick => self.poll(),
                    Input::Down { x, y, btn: b, dbl } => {
                        let (x, y) = (x / self.scale, y / self.scale);
                        let acts = self.logic.down(x, y, btn(b), self.mods(), dbl && b == Button::Left);
                        self.act(acts);
                    }
                    Input::Move { x, y } => {
                        let acts = self.logic.moved(x / self.scale, y / self.scale, self.mods());
                        self.act(acts);
                    }
                    Input::Delta { dx, dy } => {
                        let acts = self.logic.delta(dx / self.scale, dy / self.scale, self.mods());
                        self.act(acts);
                    }
                    Input::Up { .. } => {
                        self.win.unlock();
                        let acts = self.logic.up(Btn::Left);
                        self.act(acts);
                    }
                    Input::Leave => {
                        if !self.win.locked() && !self.logic.dragging() {
                            let acts = self.logic.leave();
                            self.act(acts);
                        }
                    }
                    Input::Wheel { x, y, notches } => {
                        let acts = self.logic.wheel(x / self.scale, y / self.scale, notches, self.mods());
                        self.act(acts);
                    }
                    Input::Key { .. } | Input::Drop { .. } => {}
                }
                if self.dirty && self.win.idle() {
                    self.paint();
                }
            }
        }

        fn mods(&self) -> Mods {
            let (ctrl, shift, alt) = self.win.mods();
            Mods { ctrl, shift, alt }
        }

        fn screen(&self, x: f32, y: f32) -> (i32, i32) {
            self.win.to_root((x * self.scale) as i32, (y * self.scale) as i32)
        }

        fn poll(&mut self) {
            self.logic.vals.expire();
            self.dirty = true;
            if self.logic.hint != self.last_hint {
                self.last_hint.clone_from(&self.logic.hint);
                self.link.set_hint(&self.logic.hint);
                self.link.to_host(Cmd::Changed, 0);
            }
            if self.logic.take_edit() {
                self.link.to_host(Cmd::Edited, 0);
            }
            self.logic.hosted = self.link.hosted();
        }

        fn act(&mut self, acts: Vec<Act>) {
            for a in acts {
                match a {
                    Act::Repaint => self.dirty = true,
                    Act::Lock => self.win.lock(),
                    Act::Menu(req, x, y) => {
                        let def = self.logic.menu(&req);
                        let (sx, sy) = self.screen(x, y);
                        if let Some(cmd) = self.win.popup(sx, sy, &def, &self.palette, self.scale) {
                            let acts = self.logic.pick(&req, cmd, x, y);
                            self.act(acts);
                        }
                        self.dirty = true;
                    }
                    Act::TypeIn(id, x, y) => {
                        let (sx, sy) = self.screen(x, y);
                        let cur = self.logic.value_text(&id);
                        if let Some(t) = self.win.type_in(sx, sy, &cur, self.scale)
                            && let Some(act) = self.logic.typed(&id, &t)
                        {
                            self.act(vec![act]);
                        }
                        self.dirty = true;
                    }
                    Act::Automate(i) => {
                        self.link.to_host(Cmd::Automate, i as isize);
                    }
                    Act::OpenDialog => {
                        if let Some(path) = file_dialog(&self.win, None)
                            && let Some(act) = self.logic.load(&path.to_string_lossy())
                        {
                            self.act(vec![act]);
                        }
                        self.dirty = true;
                    }
                    Act::SaveSlice(index) => {
                        if let Some(path) = file_dialog(&self.win, Some(("Save slice as WAV", format!("Slice {}.wav", index + 1)))) {
                            self.logic.save_slice(index, &path);
                        }
                        self.dirty = true;
                    }
                    Act::SaveLoop => {
                        if let Some(path) = file_dialog(&self.win, Some(("Save loop with markers", "Loop with markers.wav".into()))) {
                            self.logic.save_loop(&path);
                        }
                        self.dirty = true;
                    }
                    Act::SendSlice(index) => {
                        let directory = os_paths::user_file("Slicer slices");
                        self.logic.send_slice(index, directory.as_deref(), |cmd, arg| self.link.to_host(cmd, arg));
                        self.dirty = true;
                    }
                    Act::Notes { notes, automatic } => {
                        self.logic.send_notes(notes, automatic, |cmd, arg| self.link.to_host(cmd, arg));
                    }
                }
            }
        }

        fn paint(&mut self) {
            self.dirty = false;
            self.logic.paint(&mut self.canvas, &self.palette);
            self.buf.resize((self.size.0 * self.size.1) as usize, 0);
            self.canvas.copy_to_xrgb(&mut self.buf);
            self.win.blit(&self.buf, self.size.0, self.size.1);
        }
    }

    /// The desktop's own file dialog (through its portal on Linux; on macOS AppKit's).
    fn file_dialog(win: &Window, save_as: Option<(&'static str, String)>) -> Option<PathBuf> {
        if os_plugkit::no_modal() {
            return None;
        }
        win.dialog(move || {
            let dialog = rfd::FileDialog::new();
            if let Some((title, name)) = save_as {
                dialog.set_title(title).set_file_name(name).add_filter("WAV files", &["wav"]).save_file()
            } else {
                dialog.set_title("Loop to slice").add_filter("Audio files", &["wav", "flac", "ogg", "wv", "aif", "aiff", "mp3", "m4a"]).pick_file()
            }
        }).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::loop_file;

    fn logic() -> Logic {
        let mut l = Logic::new(Arc::new(SlicerParams::default()), Arc::new(Shared::default()), None);
        paint(&mut l);
        l
    }

    fn paint(l: &mut Logic) {
        let mut c = os_ui::Canvas::new(view::W, view::H, 1.0).unwrap();
        l.paint(&mut c, &os_plugkit::palette());
    }

    fn centre(l: &Logic, t: &Target) -> (f32, f32) {
        let h = l.hits.iter().rev().find(|h| &h.t == t).unwrap_or_else(|| panic!("no hit {t:?}"));
        (h.r.cx(), h.r.cy())
    }

    /// A loop loaded into the editor, from a file of its own (`name`), as the tests run side by side.
    fn loaded(name: &str) -> (Logic, std::path::PathBuf) {
        let p = loop_file(name, &[]);
        let mut l = logic();
        l.load(&p.to_string_lossy());
        paint(&mut l);
        (l, p)
    }

    #[test]
    fn the_source_tabs_load_and_audition_independent_named_cues() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("First.wav");
        let second = dir.path().join("Second.wav");
        let a = slicing::tests_support::wav(128, &slicing::tests_support::cue_chunks(&[(0, "First"), (64, "A tail")]));
        let b = slicing::tests_support::wav(128, &slicing::tests_support::cue_chunks(&[(0, "Second"), (32, "B tail")]));
        std::fs::write(&first, a).unwrap();
        std::fs::write(&second, b).unwrap();
        let mut editor = logic();
        editor.hosted = true;
        editor.load(first.to_str().unwrap());
        let primary = editor.params.raw_copy();
        assert!(editor.take_edit());
        paint(&mut editor);
        let (x, y) = centre(&editor, &Target::Source(Source::B));
        editor.down(x, y, Btn::Left, Mods::default(), false);
        assert_eq!(editor.view.source, Source::B);
        assert_eq!(editor.frames(), 0);
        assert!(!editor.take_edit());
        assert_eq!(editor.load(second.to_str().unwrap()), None, "loading B does not replace A's pattern notes");
        assert!(editor.take_edit());
        assert_eq!(editor.params.raw_copy(), primary);
        let state = editor.state();
        assert_eq!((state.slices[1].name().as_str(), state.slices[1].start, state.key_of(1)), ("B tail", 32, 1));
        let kit = editor.deck().kit.lock().unwrap().clone().unwrap();
        assert_eq!((kit.keys[1], kit.keys[60]), (Some(1), None));
        paint(&mut editor);
        let x = view::WAVE.cx();
        let y = view::WAVE.cy();
        editor.down(x, y, Btn::Left, Mods::default(), false);
        editor.up(Btn::Left);
        assert_eq!(*editor.shared.previews.lock().unwrap(), [(Source::B, 1, PREVIEW_VELOCITY, true), (Source::B, 1, 0.0, false)]);

        let (x, y) = centre(&editor, &Target::Source(Source::A));
        editor.down(x, y, Btn::Left, Mods::default(), false);
        paint(&mut editor);
        editor.down(view::WAVE.x + 5.0, view::WAVE.cy(), Btn::Left, Mods::default(), false);
        assert_eq!(editor.shared.previews.lock().unwrap().last(), Some(&(Source::A, 60, PREVIEW_VELOCITY, true)));
        editor.up(Btn::Left);
        editor.pick(&MenuReq::Key, Cmd::Root(5), x, y);
        assert_eq!(editor.params.raw_copy(), primary, "A keeps the upper range while B is loaded");
        assert!(!editor.take_edit());

        let fields = editor.params.serialize_fields();
        let restored = SlicerParams::default();
        restored.deserialize_fields(&fields);
        assert_eq!(restored.second_state().unwrap().to_bytes(), state.to_bytes());
        assert_eq!(restored.second_path().as_deref(), second.to_str());
        let req = MenuReq::SecondSource;
        let command = editor.menu(&req).find("Remove source B").unwrap();
        editor.pick(&req, command, x, y);
        assert!(editor.take_edit() && !editor.take_edit());
        assert!(editor.params.second_state().is_none());
        assert_eq!(editor.params.raw_copy(), primary);
        assert!(editor.shared.deck(Source::B).kit.lock().unwrap().is_none());
        restored.deserialize_fields(&editor.params.serialize_fields());
        assert!(restored.second_state().is_none());
        assert_eq!(restored.raw_copy(), primary);

        editor.pick(&MenuReq::Key, Cmd::Root(5), x, y);
        assert!(editor.take_edit());
        editor.choose_source(Source::B);
        editor.load(second.to_str().unwrap());
        assert_eq!(editor.params.state().key_of(0), 5);
        assert!(!editor.params.has_second());
        assert!(!editor.take_edit());
        assert!(editor.hint.contains("keys below MIDI 60"));
    }

    #[test]
    fn every_parameter_has_a_control() {
        let l = logic();
        for (id, _) in NAMES {
            assert!(l.hits.iter().any(|h| matches!(&h.t, Target::Knob(i) | Target::Switch(i) if i == id)), "{id}");
        }
        for t in [Target::Load, Target::Slicing, Target::Dump, Target::Well, Target::Key, Target::Rev, Target::Bpm, Target::Beats, Target::Logo] {
            centre(&l, &t);
        }
    }

    #[test]
    fn knobs_switches_and_hints() {
        let mut l = logic();
        let (x, y) = centre(&l, &Target::Knob(params::DECAY_ID.into()));
        assert!(l.down(x, y, Btn::Left, Mods::default(), false).contains(&Act::Lock));
        // 200 px = 0..1000 ms: 4 px up = +20.
        for _ in 0..4 {
            l.delta(0.0, -1.0, Mods::default());
        }
        l.up(Btn::Left);
        assert_eq!(l.params.values().decay, 24);
        assert_eq!(l.hint, "Decay: 24ms");
        l.wheel(x, y, 1.0, Mods::default());
        assert_eq!(l.params.values().decay, 25);
        let (x, y) = centre(&l, &Target::Knob(params::PITCH_ID.into()));
        l.wheel(x, y, 1.0, Mods::default());
        assert_eq!(l.params.values().pitch, 10);
        assert_eq!(l.hint, "Pitch shift: +10 cents");
        let (x, y) = centre(&l, &Target::Switch(params::TO_END_ID.into()));
        l.down(x, y, Btn::Left, Mods::default(), false);
        assert!(l.params.values().to_end);
        assert_eq!(l.hint, "Play to end\ton");
        assert_eq!(l.pick(&MenuReq::Param("toend".into()), Cmd::Automate("toend".into()), 0.0, 0.0), vec![Act::Automate(4)]);
    }

    #[test]
    fn built_in_slicing_uses_source_cues_when_playlist_orders_them_differently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Playlist cues.wav");
        let mut extra = crate::slicing::tests_support::cue_chunks(&[(0, "Kick"), (32, "Tone")]);
        // The playlist plays 64 frames from Tone before Kick. The source offsets remain 0 and 32.
        extra[0][16..20].copy_from_slice(&64u32.to_le_bytes());
        extra[0][40..44].copy_from_slice(&0u32.to_le_bytes());
        let mut playlist = b"plst".to_vec();
        playlist.extend(28u32.to_le_bytes());
        for value in [2u32, 2, 64, 0, 1, 32, 0] {
            playlist.extend(value.to_le_bytes());
        }
        extra.push(playlist);
        let mut wav = crate::slicing::tests_support::wav(128, &extra);
        let data = wav.windows(4).position(|tag| tag == b"data").unwrap() + 8;
        wav[data..data + 2].copy_from_slice(&8192i16.to_le_bytes());
        wav[data + 72..data + 74].copy_from_slice(&16384i16.to_le_bytes());
        std::fs::write(&path, &wav).unwrap();

        let mut l = logic();
        l.load(path.to_str().unwrap());
        let cmd = l.menu(&MenuReq::Slicing).find("Use sample built-in slicing").unwrap();
        l.pick(&MenuReq::Slicing, cmd, 10.0, 10.0);
        let kit = l.deck().kit.lock().unwrap().clone().unwrap();
        let render = |key| {
            let mut engine = crate::dsp::Engine::new(44100.0);
            let (mut left, mut right) = ([0.0; 16], [0.0; 16]);
            let settings = crate::dsp::Block { decay_ms: 0.0, declick: false, ..Default::default() };
            engine.note_on(Some(&kit), Some(0), key, 1.0, None);
            engine.render(Some(&kit), &mut left, &mut right, &settings);
            left.into_iter().enumerate().find(|(_, gain)| *gain != 0.0)
        };
        let played = [render(60), render(61)];
        eprintln!("Editor built-in cue playback (first frame, amplitude): {played:?}");
        assert_eq!(played, [Some((0, 0.25)), Some((4, 0.5))]);
        let state = l.state();
        assert_eq!((state.slices[0].start, state.slices[0].name().as_str()), (0, "Kick"));
        assert_eq!((state.slices[1].start, state.slices[1].name().as_str()), (32, "Tone"));
        assert_eq!(std::fs::read(path).unwrap(), wav);
    }

    #[test]
    fn renaming_a_slice_preserves_playback_and_unedited_label_bytes() {
        let (mut editor, source) = loaded("rename-slice");
        let mut before = editor.state();
        before.slices[0].name = vec![0xff, b'A'];
        editor.commit(&before);
        assert!(editor.take_edit());
        let version = editor.deck().kit_version.load(Ordering::Acquire);
        let (x, y) = centre(&editor, &Target::Name);
        assert!(editor.down(x, y, Btn::Left, Mods::default(), false)
            .contains(&Act::TypeIn(NAME_ID.into(), view::NAME.x, view::NAME.y)));
        let display = editor.value_text(NAME_ID);
        editor.typed(NAME_ID, &display);
        editor.typed(NAME_ID, &"é".repeat(128));
        assert!(!editor.take_edit());
        assert_eq!(editor.state().to_bytes(), before.to_bytes());
        editor.typed(NAME_ID, "Départ");
        before.slices[0].name = "Départ".as_bytes().to_vec();
        assert!(editor.take_edit() && !editor.take_edit());
        assert_eq!(editor.state().to_bytes(), before.to_bytes());
        assert_eq!(editor.deck().kit_version.load(Ordering::Acquire), version);
        std::fs::remove_file(source).unwrap();
    }

    #[test]
    fn marker_drag_moves_the_slice_without_remapping_its_key() {
        let (mut editor, source) = loaded("move-marker");
        let mut original = editor.state();
        original.slices[1].name = b"Movable".to_vec();
        original.slices[1].root = 75;
        original.slices[1].flags = 0xa0;
        editor.commit(&original);
        paint(&mut editor);
        assert!(editor.take_edit());
        let start = original.slices[1].start;
        let (x, y) = centre(&editor, &Target::Marker(1));
        let mods = Mods { ctrl: true, ..Default::default() };
        assert!(editor.down(x, y, Btn::Left, mods, false).contains(&Act::Lock));
        editor.delta(1.0, 0.0, mods);
        editor.delta(2.0, 0.0, mods);
        paint(&mut editor);
        assert_eq!(editor.state().to_bytes(), original.to_bytes());
        assert!(!editor.take_edit());
        assert!(editor.hint.ends_with(&format!("Frame {}", start + 3)));
        editor.up(Btn::Left);
        assert!(editor.take_edit() && !editor.take_edit());

        let mut expected = original;
        expected.slices[1].start = start + 3;
        assert_eq!(editor.state().to_bytes(), expected.to_bytes());
        let kit = editor.deck().kit.lock().unwrap().clone().unwrap();
        assert_eq!(kit.keys[75], Some(1));
        assert_eq!(kit.spans[1].start, start as usize + 3);
        assert_eq!(kit.spans[0].next, kit.spans[1].start);

        paint(&mut editor);
        let (x, y) = centre(&editor, &Target::Marker(1));
        assert!(editor.down(x, y, Btn::Left, mods, false).contains(&Act::Lock));
        editor.delta(-100_000.0, 0.0, mods);
        assert!(editor.hint.ends_with("Frame 1"));
        // A restored kit invalidates the in-progress drag, even if its boundaries match.
        editor.shared.rebuild(&editor.params);
        editor.up(Btn::Left);
        assert!(!editor.take_edit());
        assert_eq!(editor.state().to_bytes(), expected.to_bytes());
        std::fs::remove_file(source).unwrap();
    }

    #[test]
    fn waveform_split_and_join_edit_the_audible_slice_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Manual markers.wav");
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo_header(&mut wav, 44100, 128).unwrap();
        for frame in 0..128 {
            let amplitude: f32 = if frame < 32 { 0.25 } else if frame < 64 { 0.5 } else { 0.75 };
            wav.extend_from_slice(&amplitude.to_le_bytes());
            wav.extend_from_slice(&(-amplitude).to_le_bytes());
        }
        std::fs::write(&path, &wav).unwrap();
        let mut editor = logic();
        editor.load(path.to_str().unwrap());
        let mut original = editor.state();
        original.slices = vec![Slice::at(0), Slice::at(64)];
        original.slices[1].name = b"Third sound".to_vec();
        original.slices[1].root = 79;
        original.slices[1].flags = 0xa0;
        original.tail.extend_from_slice(&[0xf4, 0x50, 0xc1]);
        editor.commit(&original);
        assert!(editor.take_edit());

        let render = |editor: &Logic, key| {
            let kit = editor.deck().kit.lock().unwrap().clone().unwrap();
            let mut engine = crate::dsp::Engine::new(44100.0);
            let (mut left, mut right) = ([0.0; 48], [0.0; 48]);
            let settings = crate::dsp::Block { decay_ms: 0.0, declick: false, ..Default::default() };
            engine.note_on(Some(&kit), Some(0), key, 1.0, None);
            engine.render(Some(&kit), &mut left, &mut right, &settings);
            (left, right)
        };
        assert_eq!(render(&editor, 61), ([0.0; 48], [0.0; 48]));
        assert_eq!(render(&editor, 60).0[32], 0.5);
        let y = view::WAVE.cy();
        let x = view::WAVE.x + view::WAVE.w * 0.25;
        let split = MenuReq::SliceAudio(32);
        assert!(editor.down(x, y, Btn::Right, Mods::default(), false).contains(&Act::Menu(split.clone(), x, y)));
        let command = editor.menu(&split).find("Split slice here").unwrap();
        editor.pick(&split, command, x, y);
        assert!(editor.take_edit());
        assert!(!editor.take_edit());

        let state = editor.state();
        assert_eq!(editor.view.chosen, 1);
        assert_eq!(state.slices, [original.slices[0].clone(), Slice::at(32), original.slices[1].clone()]);
        assert_eq!(state.header, original.header);
        assert_eq!(state.path, original.path);
        assert_eq!(state.tail, original.tail);
        assert_eq!(State::parse(&state.to_bytes()).unwrap(), state);
        let (left, right) = render(&editor, 61);
        assert_eq!((left[0], right[0]), (0.5, -0.5));
        assert_eq!(render(&editor, 60).0[32], 0.0);
        assert_eq!(render(&editor, 79).0[0], 0.75);

        let command = editor.menu(&split).find("Split slice here").unwrap();
        assert_eq!(command, Cmd::None);
        editor.pick(&split, Cmd::SplitAt(32), x, y);
        editor.pick(&split, Cmd::SplitAt(128), x, y);
        editor.pick(&split, Cmd::JoinPrevious(0), x, y);
        assert!(!editor.take_edit());
        let command = editor.menu(&split).find("Join with previous slice").unwrap();
        editor.pick(&split, command, x, y);
        assert!(editor.take_edit());
        assert!(!editor.take_edit());
        assert_eq!(editor.state().to_bytes(), original.to_bytes());
        assert_eq!(editor.view.chosen, 0);
        assert_eq!(render(&editor, 60).0[32], 0.5);
        assert_eq!(render(&editor, 61), ([0.0; 48], [0.0; 48]));
        assert_eq!(std::fs::read(path).unwrap(), wav);
    }

    #[test]
    fn loop_export_keeps_dry_source_and_named_wav_markers() {
        let (mut editor, source) = loaded("export-loop-cues");
        let mut state = editor.state();
        state.slices[1].name = "Départ".as_bytes().to_vec();
        state.slices[1].start += 3;
        state.slices[1].flags = 1;
        editor.commit(&state);
        assert!(editor.take_edit());

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("Marked loop");
        let x = view::WAVE.cx();
        let y = view::WAVE.cy();
        let req = MenuReq::SliceAudio(view::frame_at(x, editor.frames()));
        assert!(editor.down(x, y, Btn::Right, Mods::default(), false).contains(&Act::Menu(req.clone(), x, y)));
        let selection = editor.menu(&req).find("Save loop with markers…").unwrap();
        assert_eq!(editor.pick(&req, selection, x, y), [Act::SaveLoop]);
        let src = std::fs::read(&source).unwrap();
        editor.save_loop(&source);
        assert_eq!(editor.hint, "A file with that name already exists");
        assert_eq!(std::fs::read(&source).unwrap(), src);

        editor.save_loop(&out);
        assert_eq!(editor.hint, "Saved loop with markers");
        let wav = out.with_extension("wav");
        let before = editor.shared.sample().unwrap();
        let mut reopened = logic();
        reopened.load(wav.to_str().unwrap());
        let after = reopened.shared.sample().unwrap();
        assert_eq!(after.rate, before.rate);
        assert_eq!(after.left, before.left);
        assert_eq!(after.right, before.right);
        let read = reopened.state();
        assert_eq!(read.slices.len(), state.slices.len());
        for (saved, reopened) in state.slices.iter().zip(&read.slices) {
            assert_eq!((&saved.name, saved.start), (&reopened.name, reopened.start));
            assert!(!reopened.reversed());
        }
        assert_eq!(editor.state().to_bytes(), state.to_bytes());
        assert!(!editor.take_edit());
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        std::fs::remove_file(source).unwrap();
    }

    #[test]
    fn the_waveform_menu_exports_only_the_selected_slice_as_a_new_file() {
        let (mut l, source) = loaded("export-slice");
        assert!(l.take_edit()); // The source load was an editor change.
        let dir = tempfile::tempdir().unwrap();
        let original = std::fs::read(&source).unwrap();
        let state = l.state().to_bytes();
        let x = view::WAVE.x + view::WAVE.w * 0.3;
        let y = view::WAVE.cy();
        let req = MenuReq::SliceAudio(view::frame_at(x, l.frames()));
        let acts = l.down(x, y, Btn::Right, Mods::default(), false);
        assert!(acts.contains(&Act::Menu(req.clone(), x, y)));
        let acts = l.pick(&req, Cmd::SaveSlice, x, y);
        assert_eq!(acts, [Act::SaveSlice(1)]);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);

        l.save_slice(1, &source);
        assert_eq!(std::fs::read(&source).unwrap(), original);
        let path = dir.path().join("Selected");
        l.save_slice(1, &path);
        assert_eq!(l.hint, "Saved slice 2");
        let path = path.with_extension("wav");
        let exported = os_engine::sample::load_shared(&path).unwrap();
        let sample = l.shared.sample().unwrap();
        assert_eq!(exported.rate, 44100);
        assert_eq!(exported.left, sample.left[22050..44100]);
        assert_eq!(exported.right, sample.right[22050..44100]);
        assert_eq!(os_engine::sample::wav_tags(&path).unity_note, Some(61));

        let complete = std::fs::read(&path).unwrap();
        l.save_slice(0, &path);
        assert_eq!(l.hint, "A file with that name already exists");
        assert_eq!(std::fs::read(&path).unwrap(), complete);
        l.save_slice(99, &dir.path().join("Empty.wav"));
        assert!(l.hint.contains("has no audio"));
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        assert_eq!(l.state().to_bytes(), state);
        assert!(!l.take_edit());
        std::fs::remove_file(source).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn a_hosted_waveform_menu_can_send_the_selected_slice_to_sampler() {
        use os_hostlink::{AudioTo, Cmd as LinkCmd, Link, Peer};

        let (mut editor, source) = loaded("send-slice");
        let original = std::fs::read(&source).unwrap();
        let transfer_row = |menu: &MenuDef<Cmd>| menu.items.iter().position(|item|
            matches!(item, MenuItem::Item { label, .. } if label == "Send slice to Sampler"));
        assert!(transfer_row(&editor.menu(&MenuReq::SliceAudio(0))).is_none());
        const PARENT: u64 = 987_654;
        let peer = Peer::register(PARENT, Vec::new(), (view::W, view::H), || {});
        let _host = Link::connect(PARENT as isize).unwrap();
        editor.hosted = peer.hosted();
        let x = view::WAVE.x + view::WAVE.w * 0.3;
        let y = view::WAVE.cy();
        let req = MenuReq::SliceAudio(view::frame_at(x, editor.frames()));
        assert!(editor.down(x, y, Btn::Right, Mods::default(), false).contains(&Act::Menu(req.clone(), x, y)));
        editor.pick(&MenuReq::Key, Cmd::Root(72), x, y);
        assert!(editor.take_edit());
        let menu = editor.menu(&req);
        let row = transfer_row(&menu).unwrap();
        let acts = editor.pick(&req, menu.cmds[row].clone(), x, y);
        let [Act::SendSlice(index)] = acts.as_slice() else { panic!("{acts:?}") };
        assert_eq!(*index, 1);
        let dir = tempfile::tempdir().unwrap();
        let target = Some(dir.path());
        os_hostlink::post_audio("Another transfer.wav", AudioTo::Playlist);
        editor.send_slice(*index, target, |_, _| 0);
        assert_eq!(editor.hint, "Lemon Studio did not take the slice");
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert_eq!(os_hostlink::take_audio(), [("Another transfer.wav".to_owned(), AudioTo::Playlist)]);

        let state = editor.state().to_bytes();
        for _ in 0..2 {
            editor.send_slice(*index, target, |cmd, arg| peer.to_host(cmd, arg));
        }
        assert_eq!(os_hostlink::take_host_messages(), [(PARENT, LinkCmd::Audio, AudioTo::Channel as isize); 2]);
        let transferred = os_hostlink::take_audio();
        assert_eq!(transferred.len(), 2);
        assert_ne!(transferred[0].0, transferred[1].0);
        assert!(!editor.take_edit());
        assert_eq!(editor.state().to_bytes(), state);
        let sample = editor.shared.sample().unwrap();
        drop(editor);
        for (path, destination) in transferred {
            assert_eq!(destination, AudioTo::Channel);
            let path = Path::new(&path);
            assert_eq!(path.parent(), target);
            let exported = os_engine::sample::load_shared(path).unwrap();
            assert_eq!(os_engine::sample::wav_tags(path).unity_note, Some(72));
            assert_eq!(exported.left, sample.left[22050..44100]);
            assert_eq!(exported.right, sample.right[22050..44100]);
        }
        peer.unregister();
        assert_eq!(std::fs::read(&source).unwrap(), original);
        std::fs::remove_file(source).unwrap();
    }

    #[test]
    fn slicing_choosing_and_the_slices_settings() {
        let (mut l, p) = loaded("slicing");
        assert_eq!(l.state().slices.len(), 4);
        l.pick(&MenuReq::Slicing, Cmd::Slice(Slicing::Beats(2)), 0.0, 0.0);
        let st = l.state();
        assert_eq!(st.slices.len(), 8);
        assert_eq!(st.slices[2].name(), "3 - Beat 2");
        l.pick(&MenuReq::Slicing, Cmd::Slice(Slicing::None), 0.0, 0.0);
        assert_eq!(l.state().slices[0].name(), p.file_stem().unwrap().to_string_lossy());
        l.pick(&MenuReq::Slicing, Cmd::Slice(Slicing::Auto(1)), 0.0, 0.0);
        paint(&mut l);
        // A click on the well's third quarter chooses slice 3 and plays its key; letting go ends the note.
        let x = view::WAVE.x + view::WAVE.w * 0.6;
        l.down(x, view::WAVE.cy(), Btn::Left, Mods::default(), false);
        assert_eq!(l.view.chosen, 2);
        assert_eq!(*l.shared.previews.lock().unwrap(), vec![(Source::A, 62, PREVIEW_VELOCITY, true)]);
        l.up(Btn::Left);
        assert_eq!(l.shared.previews.lock().unwrap().last(), Some(&(Source::A, 62, 0.0, false)));
        assert_eq!(l.hint, "Slice 3\tD5");
        // Its key and its reverse switch.
        l.pick(&MenuReq::Key, Cmd::Root(36), 0.0, 0.0);
        let (x, y) = centre(&l, &Target::Rev);
        let _ = l.take_edit();
        l.down(x, y, Btn::Left, Mods::default(), false);
        assert!(l.take_edit(), "the host hears of it");
        let st = l.state();
        assert_eq!((st.slices[2].root, st.slices[2].reversed()), (36, true));
        assert_eq!(l.deck().kit.lock().unwrap().as_ref().unwrap().keys[36], Some(2));
        assert!(l.menu(&MenuReq::Key).find("C3").is_some());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn tempo_and_length_move_together() {
        let (mut l, p) = loaded("tempo");
        // 2 s at 4 beats, 120 BPM; 9 beats make 270 BPM; 60 BPM make 2 beats.
        l.typed(BEATS_ID, "9");
        assert_eq!((l.state().beats(), l.state().bpm()), (9.0, 270.0));
        l.typed(BPM_ID, "60 bpm");
        assert_eq!((l.state().beats(), l.state().bpm()), (2.0, 60.0));
        assert_eq!(l.value_text(BPM_ID), "60.000");
        let _ = std::fs::remove_file(p);
    }

    /// BEATS keeps the tempo it gives in BPM's range (10 to 522): the 2 s loop takes 1/3 to 17.4 beats.
    #[test]
    fn the_length_keeps_the_tempo_in_range() {
        let (mut l, p) = loaded("beats_range");
        l.typed(BEATS_ID, "0.25");
        assert_eq!(l.state().bpm(), 10.0);
        assert!((l.state().beats() - 1.0 / 3.0).abs() < 1e-6, "{}", l.state().beats());
        l.typed(BEATS_ID, "9999");
        assert_eq!(l.state().bpm(), 522.0);
        assert!((l.state().beats() - 17.4).abs() < 1e-5, "{}", l.state().beats());
        // The wheel too.
        let (x, y) = centre(&l, &Target::Beats);
        l.wheel(x, y, 1.0, Mods::default());
        assert_eq!(l.state().bpm(), 522.0);
        let _ = std::fs::remove_file(p);
    }

    /// A file that can't be read: the hint names its path once, then why.
    #[test]
    fn a_bad_file_is_named_once() {
        let p = std::env::temp_dir().join(format!("lemon-slicer-{}-bad.wav", std::process::id()));
        std::fs::write(&p, b"not a wav").unwrap();
        let path = p.to_string_lossy().into_owned();
        let mut l = logic();
        l.load(&path);
        assert!(l.hint.starts_with(&format!("{path}: ")), "{}", l.hint);
        assert_eq!(l.hint.matches(path.as_str()).count(), 1, "{}", l.hint);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn the_dump_is_offered_when_hosted() {
        let (mut l, p) = loaded("dump");
        assert!(!l.menu(&MenuReq::Dump).items.iter().any(|i| matches!(i, MenuItem::Item { enabled: true, .. })));
        l.hosted = true;
        assert_eq!(l.menu(&MenuReq::Dump).find("Normal"), Some(Cmd::Dump(dump::Mode::Normal)));
        let acts = l.pick(&MenuReq::Dump, Cmd::Dump(dump::Mode::Normal), 0.0, 0.0);
        let Some(Act::Notes { notes: n, automatic: false }) = acts.first() else { panic!("{acts:?}") };
        let got: Vec<(f64, f64, u8)> = n.iter().map(|n| (n.start, n.end, n.key)).collect();
        assert_eq!(got, [(0.0, 1.0, 60), (1.0, 2.0, 61), (2.0, 3.0, 62), (3.0, 4.0, 63)]);
        // Original length at the host's 60 BPM: the 2 s loop takes 2 beats.
        l.shared.tempo.store(60f64.to_bits(), Ordering::Relaxed);
        let Some(Act::Notes { notes: n, automatic: false }) = l.pick(&MenuReq::Dump, Cmd::Dump(dump::Mode::Original), 0.0, 0.0).first().cloned() else { panic!() };
        assert_eq!(n.last().map(|n| n.end), Some(2.0));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn auto_dump_uses_the_saved_switch_on_load_and_timing_changes() {
        let (mut l, p) = loaded("auto_dump");
        let path = p.to_string_lossy();
        assert_eq!(l.load(&path), None, "a standalone host cannot accept Lemon's notes");
        l.hosted = true;
        assert!(matches!(l.load(&path), Some(Act::Notes { notes, automatic: true }) if !notes.is_empty()));
        let Some(Act::Notes { notes, automatic: true }) = l.typed(BEATS_ID, "6") else { panic!("adjusting beats should dump") };
        assert_eq!(notes.last().unwrap().end, 6.0);
        l.send_notes(notes, true, |cmd, token| {
            assert_eq!(cmd, os_hostlink::Cmd::Notes);
            let batch = os_hostlink::take_note_batch(token).unwrap();
            assert!(batch.editor_edit);
            assert_eq!(batch.notes.last().unwrap().end, 6.0);
            1
        });
        assert!(!l.take_edit(), "the automatic dump carries the edit notification");
        assert_eq!(l.typed(BEATS_ID, "6"), None, "the same beat length leaves the notes alone");
        let Some(Act::Notes { notes, automatic: true }) = l.typed(BEATS_ID, "7") else { panic!("adjusting beats should dump") };
        let edited = std::cell::Cell::new(false);
        l.send_notes(notes, true, |cmd, _| {
            if cmd == os_hostlink::Cmd::Edited {
                edited.set(true);
            }
            0
        });
        assert!(edited.get(), "a host that declines the dump still receives the edit");

        let cmd = l.menu(&MenuReq::Dump).find("Auto dump").unwrap();
        l.pick(&MenuReq::Dump, cmd, 0.0, 0.0);
        assert!(!l.state().switch(T_AUTO_DUMP));
        assert_eq!(l.typed(BEATS_ID, "8"), None);
        assert_eq!(l.load(&path), None);
        assert!(l.dump(dump::Mode::Normal).is_some());
        let _ = std::fs::remove_file(p);
    }

    /// `SLICER_PNG=<dir> cargo test -p lemon-slicer -- --ignored`: the editor, empty and with a loop, as PNGs.
    #[test]
    #[ignore]
    fn render_editor() {
        let Some(dir) = std::env::var_os("SLICER_PNG") else { return };
        let save = |l: &mut Logic, name: &str, scale: f32| {
            let (w, h) = ((view::W as f32 * scale) as u32, (view::H as f32 * scale) as u32);
            let mut c = os_ui::Canvas::new(w, h, scale).unwrap();
            l.paint(&mut c, &os_plugkit::palette());
            let mut px = vec![0u32; (w * h) as usize];
            c.copy_to_xrgb(&mut px);
            let mut pm = tiny_skia::Pixmap::new(w, h).unwrap();
            for (o, p) in pm.data_mut().chunks_mut(4).zip(&px) {
                o.copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
            }
            pm.save_png(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
        };
        let mut l = logic();
        save(&mut l, "slicer_empty", 1.0);
        let path = std::env::var("SLICER_LOOP").ok();
        let p = loop_file("render", &[]);
        l.load(path.as_deref().unwrap_or(&p.to_string_lossy()));
        l.view.chosen = 1;
        l.hint = "Slice 2\tC#5".into();
        save(&mut l, "slicer_loop", 1.0);
        save(&mut l, "slicer_loop_x2", 2.0);
        let _ = std::fs::remove_file(p);
    }
}
