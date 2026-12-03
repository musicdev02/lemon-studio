// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Remote control: MIDI controllers linked to knobs. The links (kept in `settings.txt`, key `midi_links`), how a
//! controller value drives its knob (formula, mode, pickup, smoothing), the Remote control settings box ("Link to
//! controller..." on a knob's menu; drawn by `views::remote_box`) and Multilink to controllers.
// spec: ui/remote-control.md

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::knob_id::KnobId;
use crate::typein::Target;

mod scoped;
pub use scoped::*;

/// How a link treats a button's 127 / 0 (spec §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Default,
    Hold,
    Latch,
    Inc,
    Stay,
}

impl Mode {
    pub const ALL: [Mode; 5] = [Mode::Default, Mode::Hold, Mode::Latch, Mode::Inc, Mode::Stay];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Default => "Default",
            Mode::Hold => "Hold",
            Mode::Latch => "Latch",
            Mode::Inc => "Inc",
            Mode::Stay => "Stay",
        }
    }
}

/// The mapping formula (spec §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Formula {
    #[default]
    Input,
    Inverted,
    Square,
    Root,
}

impl Formula {
    pub const ALL: [Formula; 4] = [Formula::Input, Formula::Inverted, Formula::Square, Formula::Root];

    pub fn name(self) -> &'static str {
        match self {
            Formula::Input => "Input",
            Formula::Inverted => "1 - Input",
            Formula::Square => "Input ^ 2",
            Formula::Root => "Sqrt(Input)",
        }
    }

    /// The note beside the combo.
    pub fn note(self) -> &'static str {
        match self {
            Formula::Input => "(default 1:1 mapping)",
            Formula::Inverted => "(inverted)",
            Formula::Square => "(slow start)",
            Formula::Root => "(fast start)",
        }
    }

    pub fn map(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Formula::Input => x,
            Formula::Inverted => 1.0 - x,
            Formula::Square => x * x,
            Formula::Root => x.sqrt(),
        }
    }
}

/// Smoothing time's range and default, in milliseconds (spec §3).
pub const SMOOTH_MIN: u16 = 10;
pub const SMOOTH_MAX: u16 = 1000;
pub const SMOOTH_DEFAULT: u16 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputKind {
    #[default]
    Cc7,
    Cc14,
    Bend,
    Nrpn,
}

impl InputKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Cc7 => "7-bit CC",
            Self::Cc14 => "14-bit CC",
            Self::Bend => "Pitch bend",
            Self::Nrpn => "NRPN",
        }
    }

    pub fn max_number(self) -> Option<u16> {
        match self {
            Self::Cc7 => Some(127),
            Self::Cc14 => Some(31),
            Self::Bend => None,
            Self::Nrpn => Some(16_382),
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Cc7 => Self::Cc14,
            Self::Cc14 => Self::Bend,
            Self::Bend => Self::Nrpn,
            Self::Nrpn => Self::Cc7,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Controller {
    Cc7(u8),
    Cc14(u8),
    Bend,
    Nrpn(u16),
}

impl Controller {
    pub fn kind(self) -> InputKind {
        match self {
            Self::Cc7(_) => InputKind::Cc7,
            Self::Cc14(_) => InputKind::Cc14,
            Self::Bend => InputKind::Bend,
            Self::Nrpn(_) => InputKind::Nrpn,
        }
    }

    pub fn cc(self) -> Option<u8> {
        match self {
            Self::Cc7(cc) | Self::Cc14(cc) => Some(cc),
            Self::Bend | Self::Nrpn(_) => None,
        }
    }

    pub fn number(self) -> Option<u16> {
        match self {
            Self::Nrpn(parameter) => Some(parameter),
            other => other.cc().map(u16::from),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Cc7(cc) => format!("ctrl {cc}"),
            Self::Cc14(cc) => format!("14-bit CC {cc} / {}", u16::from(cc) + 32),
            Self::Bend => "pitch bend".into(),
            Self::Nrpn(parameter) => format!("NRPN {parameter}"),
        }
    }

    fn text(self) -> String {
        match self {
            Self::Cc7(cc) => cc.to_string(),
            Self::Cc14(cc) => format!("cc14:{cc}"),
            Self::Bend => "bend".into(),
            Self::Nrpn(parameter) => format!("nrpn:{parameter}"),
        }
    }

    fn parse(text: &str) -> Option<Self> {
        if text == "bend" {
            Some(Self::Bend)
        } else if let Some(cc) = text.strip_prefix("cc14:") {
            let cc = cc.parse::<u8>().ok()?;
            (cc < 32).then_some(Self::Cc14(cc))
        } else if let Some(parameter) = text.strip_prefix("nrpn:") {
            let number = parameter.parse::<u16>().ok()?;
            (number < 16_383).then_some(Self::Nrpn(number))
        } else {
            Some(Self::Cc7(text.parse::<u8>().ok()?.min(127)))
        }
    }
}

/// A controller linked to a knob.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Link {
    /// The device's port (Settings > MIDI); `None` = any device.
    pub port: Option<u8>,
    /// MIDI channel 0..15.
    pub ch: u8,
    pub controller: Controller,
    pub mode: Mode,
    pub formula: Formula,
    /// Smoothing time in milliseconds, when on.
    pub smooth: Option<u16>,
    /// Drives the selected channel's knob of the same kind (channel volume / pan targets).
    pub omni: bool,
    pub target: Target,
}

impl Link {
    pub fn new(ch: u8, cc: u8, target: Target) -> Link {
        Link { port: None, ch, controller: Controller::Cc7(cc), mode: Mode::Default, formula: Formula::Input, smooth: None, omni: false, target }
    }

    /// Whether a controller message from a device of port `port` drives it.
    pub fn hears(&self, port: Option<u8>, ch: u8, controller: Controller) -> bool {
        self.ch == ch && self.controller == controller && (self.port.is_none() || self.port == port)
    }

    /// The same controller as `o` (Remove conflicts).
    fn same_controller(&self, o: &Link) -> bool {
        self.ch == o.ch && self.controller == o.controller && self.port == o.port
    }
}

/// Whether `t` can be linked: the piano roll tool dialogs' knobs live only while their dialog is open. A rack row's
/// mixer track box and LED can be (Lemon Studio's design): the controller's travel spans Master to the last insert,
/// and turns the channel on from its middle. So can the effects inside a container, their parameters and their wet
/// and dry levels (Lemon Studio's design: spec plugins/patcher/README.md §4.2).
pub fn linkable(t: Target) -> bool {
    // A member's level knob links as its level (`KnobId::target`).
    !matches!(t, Target::Knob(KnobId::Strum(_) | KnobId::Arp(_) | KnobId::PianoDlg(_) | KnobId::AutoLfo(..) | KnobId::MidiOut(..) | KnobId::Member(..) | KnobId::Macro(..)) | Target::Latency(..))
}

/// A target as `settings.txt` keeps it (`none` for one that is not linkable, which reads back as nothing).
fn target_text(t: Target) -> String {
    match t {
        Target::Knob(k) => match k {
            KnobId::MasterVol => "mainvol".into(),
            KnobId::MasterPitch => "mainpitch".into(),
            KnobId::MixVol(m) => format!("fader:{m}"),
            KnobId::MixPan(m) => format!("mixpan:{m}"),
            KnobId::MixSep(m) => format!("mixsep:{m}"),
            KnobId::SlotMix(m, s) => format!("slotmix:{m}:{s}"),
            KnobId::Send(a, b) => format!("send:{a}:{b}"),
            KnobId::ChanVol(r) => format!("chanvol:{r}"),
            KnobId::ChanPan(r) => format!("chanpan:{r}"),
            KnobId::MidiController(r, slot) => format!("midi-controller:{r}:{slot}"),
            KnobId::Swing => "swing".into(),
            KnobId::Eq(m, b, f) => format!("eq:{m}:{b}:{f}"),
            KnobId::Strum(_) | KnobId::Arp(_) | KnobId::PianoDlg(_) | KnobId::AutoLfo(..) | KnobId::MidiOut(..) | KnobId::Member(..) | KnobId::Macro(..) => "none".into(),
        },
        Target::Fader(m) => format!("fader:{m}"),
        Target::Param(key, i) => format!("param:{key}:{i}"),
        Target::RackTrack(r) => format!("racktrack:{r}"),
        Target::RackLed(r) => format!("rackled:{r}"),
        Target::Member(m, k, id, wet) => format!("{}:{m}:{k}:{id}", if wet { "memberwet" } else { "memberdry" }),
        Target::MemberParam(m, k, id, i) => format!("memberparam:{m}:{k}:{id}:{i}"),
        Target::Latency(..) | Target::MidiInput(_) => "none".into(),
        Target::Tempo => "tempo".into(),
    }
}

fn parse_target(s: &str) -> Option<Target> {
    let mut f = s.split(':');
    let kind = f.next()?;
    let mut n = || f.next().and_then(|v| v.parse::<usize>().ok());
    Some(match kind {
        "mainvol" => Target::Knob(KnobId::MasterVol),
        "mainpitch" => Target::Knob(KnobId::MasterPitch),
        "swing" => Target::Knob(KnobId::Swing),
        "tempo" => Target::Tempo,
        "mixpan" => Target::Knob(KnobId::MixPan(n()? as u16)),
        "mixsep" => Target::Knob(KnobId::MixSep(n()? as u16)),
        "slotmix" => Target::Knob(KnobId::SlotMix(n()? as u16, n()? as u8)),
        "send" => Target::Knob(KnobId::Send(n()? as u16, n()? as u16)),
        "chanvol" => Target::Knob(KnobId::ChanVol(n()?)),
        "chanpan" => Target::Knob(KnobId::ChanPan(n()?)),
        "midi-controller" => {
            let row = n()?;
            let slot = u8::try_from(n()?).ok().filter(|&slot| usize::from(slot) < os_model::midi_out::KNOB_COUNT)?;
            Target::Knob(KnobId::MidiController(row, slot))
        }
        "eq" => Target::Knob(KnobId::Eq(n()? as u16, n()? as u8, n()? as u8)),
        "fader" => Target::Fader(n()? as u16),
        "param" => Target::Param(n()?, n()?),
        "racktrack" => Target::RackTrack(n()?),
        "rackled" => Target::RackLed(n()?),
        "memberwet" | "memberdry" => Target::Member(n()? as u16, n()? as u8, n()? as u32, kind == "memberwet"),
        "memberparam" => Target::MemberParam(n()? as u16, n()? as u8, n()? as u32, n()?),
        _ => return None,
    })
}

/// `port|channel|controller|mode|formula|smoothing ms (0 = off)|omni|target`.
fn link_text(l: &Link) -> String {
    let mode = Mode::ALL.iter().position(|&m| m == l.mode).unwrap_or(0);
    let formula = Formula::ALL.iter().position(|&f| f == l.formula).unwrap_or(0);
    let port = l.port.map_or_else(|| "---".into(), |p| p.to_string());
    format!("{port}|{}|{}|{mode}|{formula}|{}|{}|{}", l.ch, l.controller.text(), l.smooth.unwrap_or(0), u8::from(l.omni), target_text(l.target))
}

fn parse_link(s: &str) -> Option<Link> {
    let f: Vec<&str> = s.split('|').map(str::trim).collect();
    if f.len() != 8 {
        return None;
    }
    let smooth = f[5].parse::<u16>().ok()?;
    Some(Link {
        port: f[0].parse().ok(),
        ch: f[1].parse::<u8>().ok()?.min(15),
        controller: Controller::parse(f[2])?,
        mode: *Mode::ALL.get(f[3].parse::<usize>().ok()?)?,
        formula: *Formula::ALL.get(f[4].parse::<usize>().ok()?)?,
        smooth: (smooth > 0).then(|| smooth.clamp(SMOOTH_MIN, SMOOTH_MAX)),
        omni: f[6] == "1",
        target: parse_target(f[7])?,
    })
}

const KEY: &str = "midi_links";

/// The links kept (spec §5).
pub fn links(st: &crate::settings_file::SettingsStore) -> Vec<Link> {
    st.get(KEY).map(|v| v.split(';').filter_map(parse_link).collect()).unwrap_or_default()
}

pub fn set_links(st: &crate::settings_file::SettingsStore, l: &[Link]) {
    st.write(KEY, &l.iter().map(link_text).collect::<Vec<_>>().join(";"));
}

/// The link of target `t`, if it has one.
pub fn link_of(st: &crate::settings_file::SettingsStore, t: Target) -> Option<Link> {
    links(st).into_iter().find(|l| l.target == t)
}

/// Makes link `l`: it replaces the target's earlier link; with `remove_conflicts`, links of the same controller go too.
pub fn add(st: &crate::settings_file::SettingsStore, l: Link, remove_conflicts: bool) {
    let mut all = links(st);
    all.retain(|o| o.target != l.target && !(remove_conflicts && o.same_controller(&l)));
    all.push(l);
    set_links(st, &all);
}

/// Each link on the first target of a pair goes onto the second (an undo or redo of a wrap into a container, which
/// moved the links of the plugins it wrapped: `crate::container`).
pub fn retarget(st: &crate::settings_file::SettingsStore, pairs: &[(Target, Target)]) {
    let mut all = links(st);
    let mut moved = false;
    for l in &mut all {
        if let Some(&(_, to)) = pairs.iter().find(|p| p.0 == l.target) {
            l.target = to;
            moved = true;
        }
    }
    if moved {
        set_links(st, &all);
    }
}

/// The links follow what they drive as it moves (mixer places, rack rows): `f` gives a target's new one, `None` when
/// what it drove went, and the link with it. The moves join the edit's (`State::link_moves`), so its undo step puts
/// them back; a link that went does not come back.
pub fn follow(s: &mut crate::session::Session, f: impl Fn(Target) -> Option<Target>) {
    let old = links(&s.settings);
    let mut all = old.clone();
    let before = std::mem::take(&mut s.link_moves);
    let mut moves = Vec::new();
    all.retain_mut(|l| {
        let Some(to) = f(l.target) else { return false };
        let from = before.iter().find(|m| m.1 == l.target).map_or(l.target, |m| m.0);
        if from != to {
            moves.push((from, to));
        }
        l.target = to;
        true
    });
    if all != old {
        set_links(&s.settings, &all);
    }
    s.link_moves = moves;
}

pub fn remove(st: &crate::settings_file::SettingsStore, t: Target) {
    let mut all = links(st);
    all.retain(|o| o.target != t);
    set_links(st, &all);
}

/// The menu commands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RCmd {
    Link(Target),
    Unlink(Target),
    Global(Target),
    UnlinkGlobal(Target),
    /// A plugin window menu's Link all parameters...: hosted instance key (spec §6).
    LinkAll(usize),
    /// Mixer options ▸ Link all parameters...: the mixer track's own controls (`track_targets`).
    LinkTrack(u16),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Learn {
    /// The established multi-learn and bulk-link workflows retain their previous settings store.
    #[default]
    Legacy,
    Project(ProjectLink),
    Global(GlobalLink),
}

/// The Remote control settings box (spec §2, §3), while open.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkBox {
    pub target: Target,
    pub learn: Learn,
    /// Its top left.
    pub at: (f32, f32),
    pub port: Option<u8>,
    /// 0..15 (shown 1..16).
    pub ch: u8,
    pub number: Option<u16>,
    pub input: InputKind,
    pub auto: bool,
    pub omni: bool,
    pub mode: Mode,
    pub formula: Formula,
    pub smooth: bool,
    pub time: u16,
    pub conflicts: bool,
    /// Link all parameters... (spec §6): the instance's parameters, or a mixer track's controls (the mixer's Link all
    /// parameters..., Lemon Studio's design), to link in order to the controller set and the ones after it (`target`
    /// is the first); empty for a single link.
    pub all: Vec<Target>,
}

impl LinkBox {
    pub fn new(st: &crate::settings_file::SettingsStore, target: Target, at: (f32, f32)) -> LinkBox {
        Self::for_link(target, at, Learn::Legacy, link_of(st, target))
    }

    pub fn for_link(target: Target, at: (f32, f32), learn: Learn, existing: Option<Link>) -> LinkBox {
        let mut box_ = Self { at, learn, ..Self::new_blank(target) };
        if let Some(link) = existing {
            box_.port = link.port;
            box_.ch = link.ch;
            box_.number = link.controller.number();
            box_.input = link.controller.kind();
            box_.omni = link.omni;
            box_.mode = link.mode;
            box_.formula = link.formula;
            box_.smooth = link.smooth.is_some();
            box_.time = link.smooth.unwrap_or(SMOOTH_DEFAULT);
        }
        box_
    }

    /// Reset the settings while retaining the target and whether the link is project or global.
    pub fn reset(&mut self) {
        *self = LinkBox {
            at: self.at, all: std::mem::take(&mut self.all), learn: std::mem::take(&mut self.learn),
            ..LinkBox::new_blank(self.target)
        };
    }

    fn new_blank(target: Target) -> LinkBox {
        LinkBox {
            target,
            learn: Learn::Legacy,
            at: (0.0, 0.0),
            port: None,
            ch: 0,
            number: None,
            input: InputKind::Cc7,
            auto: true,
            omni: false,
            mode: Mode::Default,
            formula: Formula::Input,
            smooth: false,
            time: SMOOTH_DEFAULT,
            conflicts: true,
            all: Vec::new(),
        }
    }

    /// Link all parameters... of hosted instance `key` (spec §6): its visible parameters `params`, the box blank.
    pub fn all(key: usize, params: Vec<usize>, at: (f32, f32)) -> LinkBox {
        LinkBox::group(params.into_iter().map(|i| Target::Param(key, i)).collect(), at)
    }

    /// Link all parameters... over `targets` (at least one), the box blank.
    pub fn group(targets: Vec<Target>, at: (f32, f32)) -> LinkBox {
        let first = targets.first().copied().unwrap_or(Target::Param(0, 0));
        LinkBox { at, all: targets, ..LinkBox::new_blank(first) }
    }

    /// The links Accept makes: the one link, or for Link all parameters... one per parameter on the controller set and
    /// the ones after it, as far as controller 127 goes.
    pub fn links(&self) -> Vec<Link> {
        let Some(l) = self.link() else { return Vec::new() };
        if self.all.is_empty() {
            return vec![l];
        }
        let Controller::Cc7(first) = l.controller else { return Vec::new() };
        self.all.iter().zip(first..=127).map(|(&target, cc)| Link { controller: Controller::Cc7(cc), target, ..l }).collect()
    }

    /// The link it makes on Accept: none while Ctrl is "---".
    pub fn link(&self) -> Option<Link> {
        let number = || self.number.filter(|&n| self.input.max_number().is_some_and(|max| n <= max));
        Some(Link {
            port: self.port,
            ch: self.ch,
            controller: match self.input {
                InputKind::Cc7 => Controller::Cc7(number()? as u8),
                InputKind::Cc14 => Controller::Cc14(number()? as u8),
                InputKind::Bend => Controller::Bend,
                InputKind::Nrpn => Controller::Nrpn(number()?),
            },
            mode: self.mode,
            formula: self.formula,
            smooth: self.smooth.then_some(self.time),
            omni: self.omni && omni_kind(self.target),
            target: self.target,
        })
    }
}

/// Targets Omni works for: a rack channel's knobs.
pub fn omni_kind(t: Target) -> bool {
    matches!(t, Target::Knob(KnobId::ChanVol(_) | KnobId::ChanPan(_)))
}

/// The box's parts (`Action::Remote`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RAct {
    /// The panel (swallows clicks).
    Body,
    Close,
    Port,
    Channel,
    Ctrl,
    Input,
    Auto,
    Omni,
    Mode,
    Formula,
    Smooth,
    Time,
    Conflicts,
    Reset,
    Accept,
}

impl RAct {
    /// A value box (the wheel and a vertical drag step it).
    pub fn is_value(self) -> bool {
        matches!(self, RAct::Port | RAct::Channel | RAct::Ctrl | RAct::Time)
    }
}

/// Multilink to controllers (spec §4): on, and the knobs changed since, in order.
#[derive(Debug, Default, Clone)]
pub struct Multi {
    pub on: bool,
    pub queue: VecDeque<Target>,
}

/// A link's state while the program runs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Live {
    /// The value this link last gave its knob.
    pub set: Option<f32>,
    /// Its last mapped input.
    pub last_in: Option<f32>,
    /// Pickup: the controller has met the knob.
    pub engaged: bool,
    /// Smoothing: from, to, since, over.
    pub glide: Option<(f32, f32, Instant, Duration)>,
}

#[derive(Debug, Clone, Copy, PartialOrd, Ord, PartialEq, Eq)]
pub enum Priority {
    Project,
    PluginGlobal,
    WindowGlobal,
    Global,
    Legacy,
}

#[derive(Debug, Clone, Copy, Default)]
struct Pair {
    coarse: Option<u8>,
    fine: u8,
}

impl Pair {
    fn put(&mut self, coarse: bool, value: u8) -> Option<u16> {
        if coarse {
            self.coarse = Some(value);
        } else {
            self.fine = value;
        }
        self.coarse.map(|msb| u16::from(msb) << 7 | u16::from(self.fine))
    }
}

/// A selector is complete only after both bytes arrive. Selecting again clears the previous Data Entry.
#[derive(Debug, Clone, Copy, Default)]
enum Nrpn {
    #[default]
    Unselected,
    Msb(u8),
    Lsb(u8),
    Selected(u16),
}

impl Nrpn {
    fn select(self, msb: bool, value: u8) -> Self {
        let (high, low) = match (msb, self) {
            (true, Self::Lsb(low)) => (value, low),
            (false, Self::Msb(high)) => (high, value),
            (true, _) => return Self::Msb(value),
            (false, _) => return Self::Lsb(value),
        };
        let parameter = u16::from(high) << 7 | u16::from(low);
        if parameter == 16_383 { Self::Unselected } else { Self::Selected(parameter) }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ChannelInput {
    pairs: [Pair; 32],
    nrpn: Nrpn,
    data: Pair,
}

/// The currently active mappings and their gesture state.
#[derive(Debug, Default)]
pub struct Remote {
    pub links: Vec<(Priority, Link)>,
    pub live: Vec<Live>,
    devices: std::collections::HashMap<String, [ChannelInput; 16]>,
}

impl Remote {
    /// Interpret one raw CC as high-resolution input when it has a pair or a complete NRPN selector.
    /// The caller can still dispatch the original byte to an ordinary CC link or an instrument.
    pub fn expressive_cc(&mut self, device: &str, ch: u8, cc: u8, value: u8) -> Option<(Controller, Option<u16>)> {
        if (cc >= 64 && !matches!(cc, 98..=101 | 121)) || ch >= 16 {
            return None;
        }
        let channels = match self.devices.get_mut(device) {
            Some(channels) => channels,
            None => self.devices.entry(device.into()).or_default(),
        };
        let input = &mut channels[usize::from(ch)];
        match cc {
            98 | 99 => {
                input.nrpn = input.nrpn.select(cc == 99, value);
                input.data = Pair::default();
                input.pairs[6] = Pair::default();
                None
            }
            100 | 101 => {
                // Either RPN selector byte immediately cancels NRPN ownership.
                input.nrpn = Nrpn::Unselected;
                input.data = Pair::default();
                input.pairs[6] = Pair::default();
                None
            }
            121 => {
                *input = ChannelInput::default();
                None
            }
            6 | 38 if !matches!(input.nrpn, Nrpn::Unselected) => {
                let Nrpn::Selected(parameter) = input.nrpn else { return None };
                Some((Controller::Nrpn(parameter), input.data.put(cc == 6, value)))
            }
            _ => {
                let base = cc & 31;
                Some((Controller::Cc14(base), input.pairs[usize::from(base)].put(cc < 32, value)))
            }
        }
    }

    pub fn clear_midi_input(&mut self) {
        self.devices.clear();
    }

    pub fn sync(&mut self, links: Vec<(Priority, Link)>) {
        if self.links != links {
            self.live = links.iter().map(|link| {
                self.links.iter().position(|l| l == link).map_or_else(Live::default, |i| self.live[i])
            }).collect();
            self.links = links;
        }
    }

    /// A glide is running: the shell keeps ticking.
    pub fn busy(&self) -> bool {
        self.live.iter().any(|l| l.glide.is_some())
    }
}

/// A value close enough to another to count as it.
pub const NEAR: f32 = 1.0 / 127.0;

/// The mixer's Link all parameters... (Lemon Studio's design): track `t`'s own controls in the strip's order: volume,
/// pan, stereo separation, the equaliser's three bands (gain, frequency, width each), the send levels of its routes,
/// then the mix levels of its filled slots.
pub fn track_targets(s: &crate::session::Session, t: u16) -> Vec<Target> {
    let Some(track) = crate::edit::mixer::track(s, t) else { return Vec::new() };
    let mut v = vec![Target::Fader(t), Target::Knob(KnobId::MixPan(t)), Target::Knob(KnobId::MixSep(t))];
    v.extend((0..3).flat_map(|b| (0..3).map(move |f| Target::Knob(KnobId::Eq(t, b, f)))));
    let mut routes: Vec<u16> = track.routes.iter().copied().filter(|&d| d != t).collect();
    routes.sort_unstable();
    routes.dedup();
    v.extend(routes.into_iter().map(|d| Target::Knob(KnobId::Send(t, d))));
    v.extend((0..10u8).filter(|&k| crate::edit::mixer::slot_name(s, t, k).is_some()).map(|k| Target::Knob(KnobId::SlotMix(t, k))));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_kept() {
        let st = &crate::settings_file::SettingsStore::memory();
        let mut l = Link::new(2, 21, Target::Knob(KnobId::ChanVol(3)));
        l.port = Some(4);
        l.mode = Mode::Inc;
        l.smooth = Some(250);
        let p = Link::new(0, 7, Target::Param(1, 12));
        add(st, l, true);
        add(st, p, true);
        assert_eq!(links(st), vec![l, p]);
        // The same controller: the earlier link goes.
        let m = Link { target: Target::Fader(2), ..l };
        add(st, m, true);
        assert_eq!(links(st), vec![p, m]);
        remove(st, Target::Param(1, 12));
        assert_eq!(links(st), vec![m]);
        for t in [Target::Knob(KnobId::Eq(1, 2, 0)), Target::Knob(KnobId::Send(1, 0)), Target::Knob(KnobId::MasterPitch), Target::RackTrack(4), Target::RackLed(2)] {
            assert_eq!(parse_target(&target_text(t)), Some(t));
        }
        // The effects inside a container, by place and id (their hosted keys are the session's).
        for t in [Target::Member(3, 9, 15, true), Target::Member(0, 0, 1, false), Target::MemberParam(2, 4, 7, 1999)] {
            assert!(linkable(t));
            assert_eq!(parse_target(&target_text(t)), Some(t));
        }
        assert_eq!(target_text(Target::MemberParam(2, 4, 7, 19)), "memberparam:2:4:7:19");
    }

    #[test]
    fn legacy_and_expressive_controller_tokens_round_trip() {
        let old = "12|2|74|0|0|0|0|tempo";
        let link = parse_link(old).unwrap();
        assert_eq!((link.port, link.ch, link.controller), (Some(12), 2, Controller::Cc7(74)));
        assert_eq!(link_text(&link), old);
        for (source, controller) in [
            ("cc14:31", Controller::Cc14(31)), ("bend", Controller::Bend), ("nrpn:16382", Controller::Nrpn(16_382)),
        ] {
            let text = format!("12|2|{source}|0|0|0|0|tempo");
            let link = parse_link(&text).unwrap();
            assert_eq!(link.controller, controller);
            assert_eq!(link_text(&link), text);
        }
        assert!(parse_link("12|2|cc14:32|0|0|0|0|tempo").is_none());
        assert!(parse_link("12|2|nrpn:16383|0|0|0|0|tempo").is_none());
    }

    #[test]
    fn formulas() {
        assert_eq!(Formula::Inverted.map(0.25), 0.75);
        assert_eq!(Formula::Square.map(0.5), 0.25);
        assert_eq!(Formula::Root.map(0.25), 0.5);
    }

    /// Link all parameters... (spec §6): one link per parameter, on the controller set and the ones after it, as far as
    /// controller 127; Reset keeps the parameters.
    #[test]
    fn the_box_links_all_parameters() {
        let mut b = LinkBox::all(7, vec![0, 2, 3, 5], (0.0, 0.0));
        assert_eq!(b.target, Target::Param(7, 0));
        assert!(b.links().is_empty(), "no controller yet");
        b.number = Some(20);
        b.ch = 1;
        let l = b.links();
        assert_eq!(l.iter().map(|l| (l.controller.cc().unwrap(), l.target)).collect::<Vec<_>>(), [(20, Target::Param(7, 0)), (21, Target::Param(7, 2)), (22, Target::Param(7, 3)), (23, Target::Param(7, 5))]);
        assert!(l.iter().all(|l| l.ch == 1 && !l.omni));
        b.number = Some(126);
        assert_eq!(b.links().len(), 2, "up to controller 127");
        b.reset();
        assert_eq!((b.number, b.all.len()), (None, 4));
    }

    #[test]
    fn the_box_makes_its_link() {
        let st = &crate::settings_file::SettingsStore::memory();
        let mut b = LinkBox::new(st, Target::Knob(KnobId::ChanPan(0)), (0.0, 0.0));
        assert_eq!(b.link(), None, "no controller yet");
        b.number = Some(10);
        b.omni = true;
        let l = b.link().unwrap();
        assert!(l.omni && l.controller == Controller::Cc7(10) && l.port.is_none());
        b.reset();
        assert_eq!(b.number, None);
    }
}
