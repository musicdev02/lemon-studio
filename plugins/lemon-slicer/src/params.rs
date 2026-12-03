// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Slicer parameters and saved state.
//!
//! The playback parameters include pitch shift, time stretch, fades and playback switches; they are fields of the original's saved state.
//! A copy of the whole saved state (the loop, its slices, every setting) is persisted next to them (`state`): what
//! the parameters do not change comes back out byte for byte, and a stored value outside a parameter's range is kept
//! while the parameter still shows it. The sample file to open is persisted as `sample-path`, as Lemon Sampler's.
//!
// spec: plugins/lemon-slicer.md §1, plugins/fruity-slicer.md §1

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use nih_plug::prelude::*;
use os_plugkit::live::LiveEdits;

use crate::state::{State, H_ATTACK, H_DECAY, H_PITCH, H_STRETCH, T_AUTO_FIT, T_DECLICK, T_TO_END};

pub const PITCH_ID: &str = "pitch";
pub const STRETCH_ID: &str = "stretch";
pub const AUTO_FIT_ID: &str = "autofit";
pub const ATTACK_ID: &str = "att";
pub const DECAY_ID: &str = "dec";
pub const DECLICK_ID: &str = "declick";
pub const TO_END_ID: &str = "toend";

/// The parameters in the host's order: (id, name).
pub const NAMES: [(&str, &str); 7] = [
    (PITCH_ID, "Pitch shift"), (ATTACK_ID, "Attack"), (DECAY_ID, "Decay"), (DECLICK_ID, "Declick"),
    (TO_END_ID, "Play to end"), (STRETCH_ID, "Time stretch"), (AUTO_FIT_ID, "Fit to tempo"),
];

pub const STRETCH_RANGE: (i32, i32) = (-2400, 2400);

/// Logarithmic length adjustment: neutral, a quarter at the bottom, four times at the top.
pub fn stretch_factor(v: i32) -> f64 {
    (f64::from(v) / 1200.0).exp2()
}

pub fn stretch_text(v: i32) -> String {
    format!("{:.1}%", stretch_factor(v) * 100.0)
}

pub fn parse_stretch(s: &str) -> Option<i32> {
    let percent: f64 = s.trim().trim_end_matches('%').trim().parse().ok()?;
    if !percent.is_finite() || percent <= 0.0 {
        return None;
    }
    Some(((percent / 100.0).log2() * 1200.0).round().clamp(f64::from(STRETCH_RANGE.0), f64::from(STRETCH_RANGE.1)) as i32)
}

pub const PITCH_RANGE: (i32, i32) = (-1200, 1200);
pub const FADE_RANGE: (i32, i32) = (0, 1000);

/// The text of a pitch shift (cents).
pub fn pitch_text(v: i32) -> String {
    if v == 0 { "0 cents".into() } else { format!("{v:+} cents") }
}

/// The text of a fade (ms); 0 = off.
pub fn fade_text(v: i32) -> String {
    if v == 0 { "Off".into() } else { format!("{v}ms") }
}

/// A typed number (its unit, if any, ignored), clamped to the range; "off" is 0.
pub fn parse_number(s: &str, (lo, hi): (i32, i32)) -> Option<i32> {
    let t = s.trim().to_lowercase();
    if t == "off" {
        return Some(0.clamp(lo, hi));
    }
    let num: String = t.chars().take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')).collect();
    let x: f64 = num.parse().ok()?;
    Some((x.round() as i32).clamp(lo, hi))
}

/// The parameters' values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Values {
    pub pitch: i32,
    pub attack: i32,
    pub decay: i32,
    pub declick: bool,
    pub to_end: bool,
    pub stretch: i32,
    pub auto_fit: bool,
}

pub struct SlicerParams {
    pub pitch: IntParam,
    pub attack: IntParam,
    pub decay: IntParam,
    pub declick: BoolParam,
    pub to_end: BoolParam,
    pub stretch: IntParam,
    pub auto_fit: BoolParam,
    /// The original's saved state (the loop, the slices and the settings the parameters do not hold).
    pub raw: RwLock<Vec<u8>>,
    /// Bumped on every `raw` change.
    pub raw_version: AtomicU64,
    /// Editor edits the host has not confirmed yet (the sound hears them at once).
    pub live: Arc<LiveEdits>,
    /// The sample file to open ("" = the state's own path), persisted as `sample-path`.
    pub sample_path: RwLock<String>,
    second: RwLock<Option<(String, Vec<u8>)>>,
}

impl Default for SlicerParams {
    fn default() -> Self {
        let d = values_of(&default_state());
        let int = |name: &'static str, v: i32, range: (i32, i32), text: fn(i32) -> String| {
            IntParam::new(name, v, IntRange::Linear { min: range.0, max: range.1 })
                .with_value_to_string(Arc::new(move |v| text(v)))
                .with_string_to_value(Arc::new(move |s| parse_number(s, range)))
        };
        SlicerParams {
            pitch: int(NAMES[0].1, d.pitch, PITCH_RANGE, pitch_text),
            attack: int(NAMES[1].1, d.attack, FADE_RANGE, fade_text),
            decay: int(NAMES[2].1, d.decay, FADE_RANGE, fade_text),
            declick: BoolParam::new(NAMES[3].1, d.declick),
            to_end: BoolParam::new(NAMES[4].1, d.to_end),
            stretch: IntParam::new(NAMES[5].1, d.stretch, IntRange::Linear { min: STRETCH_RANGE.0, max: STRETCH_RANGE.1 })
                .with_value_to_string(Arc::new(stretch_text)).with_string_to_value(Arc::new(parse_stretch)),
            auto_fit: BoolParam::new(NAMES[6].1, d.auto_fit),
            raw: RwLock::new(default_state()),
            raw_version: AtomicU64::new(0),
            live: Arc::default(),
            sample_path: RwLock::default(),
            second: RwLock::default(),
        }
    }
}

/// The persisted fields.
pub const STATE_FIELD: &str = "state";
pub const SAMPLE_FIELD: &str = "sample-path";
pub const SECOND_FIELD: &str = "source-b-v1";

unsafe impl Params for SlicerParams {
    fn param_map(&self) -> Vec<(String, ParamPtr, String)> {
        let ptrs = [self.pitch.as_ptr(), self.attack.as_ptr(), self.decay.as_ptr(), self.declick.as_ptr(), self.to_end.as_ptr(), self.stretch.as_ptr(), self.auto_fit.as_ptr()];
        NAMES.iter().zip(ptrs).map(|((id, _), p)| (id.to_string(), p, String::new())).collect()
    }

    fn serialize_fields(&self) -> BTreeMap<String, String> {
        let primary = self.raw.read().map(|b| hex(&b)).unwrap_or_default();
        let path = self.sample_path.read().map(|p| serde_json::to_string(&*p).unwrap_or_default()).unwrap_or_default();
        let mut fields = BTreeMap::from([(STATE_FIELD.to_string(), format!("\"{primary}\"")), (SAMPLE_FIELD.to_string(), path)]);
        if let Ok(second) = self.second.read()
            && let Some((path, raw)) = &*second
        {
            fields.insert(SECOND_FIELD.to_string(), serde_json::json!({"path": path, "state": hex(raw)}).to_string());
        }
        fields
    }

    fn deserialize_fields(&self, serialized: &BTreeMap<String, String>) {
        if let Some(bytes) = serialized.get(STATE_FIELD).and_then(|s| from_hex(s.trim_matches('"'))) {
            self.set_raw(bytes);
        }
        if let Ok(mut sp) = self.sample_path.write() {
            *sp = serialized.get(SAMPLE_FIELD).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        }
        if let Ok(mut second) = self.second.write() {
            *second = serialized.get(SECOND_FIELD).and_then(|field| parse_second(field));
        }
    }
}

impl SlicerParams {
    /// The values the sound plays (an editor edit the host has not confirmed yet wins).
    pub fn values(&self) -> Values {
        let l = &self.live;
        Values { pitch: l.value(&self.pitch), attack: l.value(&self.attack), decay: l.value(&self.decay), declick: l.value(&self.declick), to_end: l.value(&self.to_end), stretch: l.value(&self.stretch), auto_fit: l.value(&self.auto_fit) }
    }

    pub fn set_raw(&self, b: Vec<u8>) {
        if let Ok(mut r) = self.raw.write() {
            *r = b;
        }
        self.raw_version.fetch_add(1, Ordering::AcqRel);
    }

    pub fn raw_copy(&self) -> Vec<u8> {
        self.raw.read().map(|b| b.clone()).unwrap_or_else(|_| default_state())
    }

    pub fn second_state(&self) -> Option<State> {
        let second = self.second.read().ok()?;
        let (_, raw) = second.as_ref()?;
        State::parse(raw)
    }

    pub fn has_second(&self) -> bool {
        self.second.read().is_ok_and(|source| source.is_some())
    }

    pub fn second_path(&self) -> Option<String> {
        self.second.read().ok()?.as_ref().map(|(path, _)| path.clone())
    }

    pub(crate) fn set_second(&self, path: String, state: &State) {
        if let Ok(mut second) = self.second.write() {
            *second = Some((path, state.to_bytes()));
        }
        self.raw_version.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn clear_second(&self) {
        if let Ok(mut second) = self.second.write() {
            *second = None;
        }
        self.raw_version.fetch_add(1, Ordering::AcqRel);
    }

    /// The saved state parsed (a new instance's when it cannot be read).
    pub fn state(&self) -> State {
        State::parse(&self.raw_copy()).unwrap_or_default()
    }

    /// The original's saved state of the current settings.
    pub fn fl_state(&self) -> Vec<u8> {
        let v = Values {
            pitch: self.pitch.value(),
            attack: self.attack.value(),
            decay: self.decay.value(),
            declick: self.declick.value(),
            to_end: self.to_end.value(),
            stretch: self.stretch.value(),
            auto_fit: self.auto_fit.value(),
        };
        to_fl(&v, &self.raw_copy())
    }
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    (s.len() % 2 == 0).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A new instance's saved state (the original's new channel, 418 bytes).
pub fn default_state() -> Vec<u8> {
    State::default().to_bytes()
}

/// The parameter values of a saved state (stored values clamped to the parameters' ranges).
pub fn values_of(fl: &[u8]) -> Values {
    let st = State::parse(fl).unwrap_or_default();
    Values {
        pitch: st.i32(H_PITCH).clamp(PITCH_RANGE.0, PITCH_RANGE.1),
        attack: st.i32(H_ATTACK).clamp(FADE_RANGE.0, FADE_RANGE.1),
        decay: st.i32(H_DECAY).clamp(FADE_RANGE.0, FADE_RANGE.1),
        declick: st.switch(T_DECLICK),
        to_end: st.switch(T_TO_END),
        stretch: st.i32(H_STRETCH).clamp(STRETCH_RANGE.0, STRETCH_RANGE.1),
        auto_fit: st.switch(T_AUTO_FIT),
    }
}

/// The original's saved state `raw` with the parameter values `v`: fields whose stored value still reads as the
/// parameter's keep their bytes. A state that cannot be read comes back as it is.
pub fn to_fl(v: &Values, raw: &[u8]) -> Vec<u8> {
    let Some(mut st) = State::parse(raw) else { return raw.to_vec() };
    let now = values_of(raw);
    for (at, want, had) in [(H_PITCH, v.pitch, now.pitch), (H_ATTACK, v.attack, now.attack), (H_DECAY, v.decay, now.decay), (H_STRETCH, v.stretch, now.stretch)] {
        if want != had {
            st.set_i32(at, want);
        }
    }
    for (at, want, had) in [(T_DECLICK, v.declick, now.declick), (T_TO_END, v.to_end, now.to_end), (T_AUTO_FIT, v.auto_fit, now.auto_fit)] {
        if want != had {
            st.set_switch(at, want);
        }
    }
    st.to_bytes()
}

// ---------------------------------------------------------------------------------------------------------------
// Plugin state <-> the original's saved state (Lemon Studio keeps a project channel's original state, event 213)

/// The plugin's own saved state (nih-plug JSON with the u64 length prefix of its CLAP state) for a channel's saved
/// state `fl` (a new instance's when `fl` is empty).
pub fn plugin_state_from_fl(fl: &[u8]) -> Vec<u8> {
    let b = if fl.is_empty() { default_state() } else { fl.to_vec() };
    let v = values_of(&b);
    let params = [
        format!("\"{PITCH_ID}\":{{\"i32\":{}}}", v.pitch),
        format!("\"{ATTACK_ID}\":{{\"i32\":{}}}", v.attack),
        format!("\"{DECAY_ID}\":{{\"i32\":{}}}", v.decay),
        format!("\"{DECLICK_ID}\":{{\"bool\":{}}}", v.declick),
        format!("\"{TO_END_ID}\":{{\"bool\":{}}}", v.to_end),
        format!("\"{STRETCH_ID}\":{{\"i32\":{}}}", v.stretch),
        format!("\"{AUTO_FIT_ID}\":{{\"bool\":{}}}", v.auto_fit),
    ];
    let state = format!(
        "{{\"version\":\"{}\",\"params\":{{{}}},\"fields\":{{\"{STATE_FIELD}\":\"\\\"{}\\\"\"}}}}",
        env!("CARGO_PKG_VERSION"),
        params.join(","),
        hex(&b)
    );
    let mut blob = (state.len() as u64).to_le_bytes().to_vec();
    blob.extend_from_slice(state.as_bytes());
    blob
}

/// Adds source B to a native blob. Source A's native parameters and path are kept.
pub fn with_second_source(blob: &[u8], path: &str, raw: &[u8]) -> Option<Vec<u8>> {
    let state = State::parse(raw)?;
    if path.is_empty() || !raw.starts_with(&crate::state::VERSION.to_le_bytes()) || !crate::valid_second(&state) {
        return None;
    }
    let (prefixed, json) = os_hostlink::state::json(blob);
    let mut value: serde_json::Value = serde_json::from_slice(json).ok()?;
    let field = serde_json::json!({"path": path, "state": hex(raw)}).to_string();
    value.get_mut("fields")?.as_object_mut()?.insert(SECOND_FIELD.into(), field.into());
    encode_json(prefixed, &value)
}

fn encode_json(prefixed: bool, value: &serde_json::Value) -> Option<Vec<u8>> {
    let json = serde_json::to_vec(value).ok()?;
    let mut blob = if prefixed { (json.len() as u64).to_le_bytes().to_vec() } else { Vec::new() };
    blob.extend_from_slice(&json);
    Some(blob)
}

/// Visits the two media references in a recognized native Slicer blob. Other fields are left as saved.
pub fn map_native_media(blob: &[u8], mut map: impl FnMut(&str) -> Option<String>) -> Result<Option<Vec<u8>>, &'static str> {
    use serde_json::Value;

    let (prefixed, json) = os_hostlink::state::json(blob);
    let Ok(mut value) = serde_json::from_slice::<Value>(json) else { return Ok(None) };
    let Some(fields) = value.get_mut("fields").and_then(Value::as_object_mut) else { return Ok(None) };
    let mut changed = false;
    if let Some(mut primary) = fields.get(STATE_FIELD).and_then(Value::as_str)
        .and_then(|raw| from_hex(raw.trim_matches('"')))
        .filter(|raw| raw.starts_with(&crate::state::VERSION.to_le_bytes()))
        .and_then(|raw| State::parse(&raw))
    {
        let path = fields.get(SAMPLE_FIELD).and_then(Value::as_str)
            .and_then(|path| serde_json::from_str::<String>(path).ok())
            .filter(|path| !path.is_empty()).unwrap_or_else(|| primary.path());
        if !path.is_empty() && let Some(replacement) = map(&path).filter(|replacement| *replacement != path) {
            if replacement.len() > usize::from(u8::MAX) {
                return Err("Slicer sample path must fit in 255 UTF-8 bytes");
            }
            primary.set_path(&replacement);
            fields.insert(STATE_FIELD.into(), format!("\"{}\"", hex(&primary.to_bytes())).into());
            fields.insert(SAMPLE_FIELD.into(), serde_json::to_string(&replacement).map_err(|_| "Could not store Slicer source path")?.into());
            changed = true;
        }
    }
    if let Some(field) = fields.get_mut(SECOND_FIELD)
        && let Some(text) = field.as_str()
        && let Some((path, raw)) = parse_second(text)
        && let Some(replacement) = map(&path).filter(|replacement| *replacement != path)
        && let (Ok(mut saved), Some(mut state)) = (serde_json::from_str::<Value>(text), State::parse(&raw))
    {
        state.set_path(if replacement.len() <= usize::from(u8::MAX) { &replacement } else { "" });
        saved["path"] = replacement.into();
        saved["state"] = hex(&state.to_bytes()).into();
        *field = saved.to_string().into();
        changed = true;
    }
    Ok(if changed { encode_json(prefixed, &value) } else { None })
}

fn parse_second(field: &str) -> Option<(String, Vec<u8>)> {
    let value: serde_json::Value = serde_json::from_str(field).ok()?;
    let path = value.get("path")?.as_str()?.to_owned();
    let bytes = from_hex(value.get("state")?.as_str()?)?;
    if path.is_empty() || !bytes.starts_with(&crate::state::VERSION.to_le_bytes()) {
        return None;
    }
    let state = State::parse(&bytes)?;
    crate::valid_second(&state).then_some((path, bytes))
}

pub fn second_from_plugin_state(blob: &[u8]) -> Option<(String, Vec<u8>)> {
    let (_, json) = os_hostlink::state::json(blob);
    let value: serde_json::Value = serde_json::from_slice(json).ok()?;
    parse_second(value.get("fields")?.get(SECOND_FIELD)?.as_str()?)
}

/// The original's saved state for a plugin state blob (see [`plugin_state_from_fl`]); `None` when it is not one.
pub fn fl_from_plugin_state(blob: &[u8]) -> Option<Vec<u8>> {
    let (_, json) = os_hostlink::state::json(blob);
    let v: serde_json::Value = serde_json::from_str(std::str::from_utf8(json).ok()?).ok()?;
    let raw = from_hex(v.get("fields")?.get(STATE_FIELD)?.as_str()?.trim_matches('"'))?;
    let params = v.get("params")?;
    let mut vals = values_of(&raw);
    let int = |id: &str| params.get(id).and_then(|p| p.get("i32")).and_then(|x| x.as_i64()).map(|x| x as i32);
    let flag = |id: &str| params.get(id).and_then(|p| p.get("bool")).and_then(|x| x.as_bool());
    vals.pitch = int(PITCH_ID).unwrap_or(vals.pitch);
    vals.attack = int(ATTACK_ID).unwrap_or(vals.attack);
    vals.decay = int(DECAY_ID).unwrap_or(vals.decay);
    vals.declick = flag(DECLICK_ID).unwrap_or(vals.declick);
    vals.to_end = flag(TO_END_ID).unwrap_or(vals.to_end);
    vals.stretch = int(STRETCH_ID).unwrap_or(vals.stretch);
    vals.auto_fit = flag(AUTO_FIT_ID).unwrap_or(vals.auto_fit);
    Some(to_fl(&vals, &raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Slice, H_BEATS, H_BPM};

    fn loop_state() -> Vec<u8> {
        let mut s = State::default();
        s.set_f32(H_BEATS, 8.0);
        s.set_f32(H_BPM, 60.0);
        s.set_i32(H_PITCH, 5000);
        s.set_path("%FLStudioFactoryData%\\Data\\Patches\\Packs\\Loops\\DL Breaker.wav");
        s.slices = vec![Slice { name: b"Kick".to_vec(), ..Slice::at(0) }, Slice::at(22050)];
        s.to_bytes()
    }

    #[test]
    fn texts_and_typed_values() {
        assert_eq!((pitch_text(0), pitch_text(100), pitch_text(-250)), ("0 cents".into(), "+100 cents".into(), "-250 cents".into()));
        assert_eq!((fade_text(0), fade_text(15)), ("Off".into(), "15ms".into()));
        assert_eq!(parse_number("15ms", FADE_RANGE), Some(15));
        assert_eq!(parse_number("-3000", PITCH_RANGE), Some(-1200));
        assert_eq!(parse_number("off", FADE_RANGE), Some(0));
        assert_eq!(parse_number("x", FADE_RANGE), None);
        assert_eq!(parse_stretch("400%"), Some(2400));
        assert_eq!(stretch_text(-1200), "50.0%");
        assert_eq!(parse_stretch("inf"), None);
    }

    #[test]
    fn a_new_instance_holds_the_originals_defaults() {
        let v = values_of(&default_state());
        assert_eq!(v, Values { pitch: 0, attack: 0, decay: 4, declick: true, to_end: false, stretch: 0, auto_fit: true });
        let p = SlicerParams::default();
        assert_eq!(p.fl_state(), default_state());
        assert_eq!(p.param_map().len(), 7);
    }

    /// The state comes back byte for byte through the plugin state, a stored value out of range included; an edited
    /// parameter changes only its field.
    #[test]
    fn state_round_trips_through_the_plugin_state() {
        let fl = loop_state();
        let blob = plugin_state_from_fl(&fl);
        assert_eq!(fl_from_plugin_state(&blob), Some(fl.clone()));
        assert_eq!(values_of(&fl).pitch, 1200);
        let mut v = values_of(&fl);
        v.decay = 30;
        v.to_end = true;
        v.stretch = 1200;
        v.auto_fit = false;
        let out = to_fl(&v, &fl);
        let st = State::parse(&out).unwrap();
        assert_eq!((st.i32(H_DECAY), st.i32(H_PITCH), st.switch(T_TO_END)), (30, 5000, true));
        assert_eq!(out.len(), fl.len());
        assert_eq!(st.i32(H_STRETCH), 1200);
        assert!(!st.switch(T_AUTO_FIT));
        // An empty channel state is a new instance.
        assert_eq!(fl_from_plugin_state(&plugin_state_from_fl(&[])), Some(default_state()));
        // Bytes that are not a state are kept as they are.
        assert_eq!(fl_from_plugin_state(&plugin_state_from_fl(&[1, 2, 3])), Some(vec![1, 2, 3]));
    }

    #[test]
    fn fields_persist_the_state_and_the_sample() {
        let p = SlicerParams::default();
        p.set_raw(loop_state());
        *p.sample_path.write().unwrap() = "C:\\Loops\\DL Breaker.wav".into();
        let f = p.serialize_fields();
        let q = SlicerParams::default();
        q.deserialize_fields(&f);
        assert_eq!(q.raw_copy(), loop_state());
        assert_eq!(*q.sample_path.read().unwrap(), "C:\\Loops\\DL Breaker.wav");
        assert_eq!(q.state().slices.len(), 2);
    }
}
