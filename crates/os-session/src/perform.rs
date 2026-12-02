// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Performance mode (spec: ui/performance-mode.md): the arranger's time before the Start marker is a grid of clips
//! launched while the song plays. A launched clip plays as copies of itself placed on its track from the time it
//! starts (`Live::passes`); `rack::play_project` adds them to what the engine plays (`apply`), so playback needs
//! nothing of its own. The zone itself is never played as part of the song.

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use std::collections::BTreeMap;

use os_model::{Clip, ClipSource, Id, Project};

use crate::edit::playlist::{clips, clip_to_src, start_marker, track_info, window, TRACKS};
use crate::session::Session;
use crate::transport::LoopTraversal;

/// How far ahead of its start a launched clip's copies are placed, in bars of 4 beats (Lemon Studio's design: the
/// engine plays what it is given; a trigger, a stop or an edit places them again).
pub const AHEAD_BARS: u32 = 256;

/// What the zone is playing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Perform {
    /// Each playing track's (0-based) clip.
    pub live: BTreeMap<u16, Live>,
    /// Round robin (§2): the next clip of each slot (track, column).
    pub turn: BTreeMap<(u16, usize), usize>,
    /// The track whose slot is held with the mouse (Press Hold & stop, Hold & motion).
    pub held: Option<u16>,
    /// The track launched by each held MIDI or typing key, independent of the grid's scroll.
    pub keys: BTreeMap<u8, u16>,
    /// The MIDI grid's first (track, column) (notes 120–123 scroll it) and whether it scrolls a page at a time (124).
    pub origin: (u16, usize),
    pub paging: bool,
    /// Note 125 (Scene mode) or 126 (+Scene mode, `true`) held on the MIDI channel: notes trigger their column's scene.
    pub scene: Option<bool>,
    /// Note 127 (Global Snap) held on the MIDI channel: triggers and stops sync to the global snap.
    pub snap: bool,
    /// The velocity of the MIDI note triggering, while it does: it picks the slot's sub-clip (§3a).
    pub vel: Option<u8>,
    /// Material heard during this recording, including pads released before transport Stop.
    pub capture: Option<Capture>,
}

impl Perform {
    /// A new launch or explicit stop supersedes the previous press on this track.
    pub fn clear_hold(&mut self, track: u16) {
        if self.held == Some(track) {
            self.held = None;
        }
        self.keys.retain(|_, held| *held != track);
    }
}

/// The MIDI grid (§3): notes 0–119 are this many tracks of this many columns.
pub const GRID: (u16, usize) = (10, 12);

#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    from: u32,
    last: u32,
    looping: Option<LoopTraversal>,
    tracks: BTreeMap<u16, Vec<Heard>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Heard {
    clip: Clip,
    from: u32,
    to: u32,
}

impl Heard {
    fn continues(self, other: Self) -> bool {
        self.clip.position == other.clip.position && self.clip.source == other.clip.source
            && self.clip.raw == other.clip.raw
            && self.clip.window.map_or(0.0, |w| w.0) == other.clip.window.map_or(0.0, |w| w.0)
    }
}

/// A track's launched clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    /// The copies placed, in time order: one per pass, the first starting `Position sync` into its clip.
    pub passes: Vec<Clip>,
    /// The column of the first pass (the slot triggered).
    pub column: usize,
    /// Silent from this tick on (a stop at a sync point); `None` = until the copies end.
    pub end: Option<u32>,
    /// Triggered while stopped: it starts with playback (§3).
    pub armed: bool,
}

impl Live {
    pub fn start(&self) -> u32 {
        self.passes.first().map_or(0, |c| c.position)
    }

    /// Where it falls silent.
    pub fn until(&self) -> u32 {
        let last = self.passes.last().map_or(0, Clip::end);
        self.end.map_or(last, |e| e.min(last))
    }

    /// The pass sounding at `tick`, if any.
    pub fn pass_at(&self, tick: u32) -> Option<&Clip> {
        self.passes.iter().find(|c| c.position <= tick && tick < c.end()).filter(|_| tick < self.until())
    }
}

/// `zone` on the session.
pub fn zone_in(s: &crate::session::Session) -> Option<u32> {
    (s.project.performance == Some(true)).then(|| start_marker(s)).flatten().filter(|&z| z > 0)
}

pub fn column_of(cols: &[u32], tick: u32) -> usize {
    cols.partition_point(|&c| c <= tick).saturating_sub(1)
}

/// The next point of a grid of `unit` ticks that starts at `z`, at or after `now`. With Tolerant, a point passed by
/// less than a 16th of the unit is taken instead: the clip starts at once with its beginning skipped (§4).
pub fn sync_point(now: u32, z: u32, unit: u32, tolerant: bool) -> u32 {
    let unit = i64::from(unit.max(1));
    let rel = i64::from(now) - i64::from(z);
    let past = rel.rem_euclid(unit);
    let at = if past == 0 || (tolerant && past < unit / 16) { rel - past } else { rel - past + unit };
    (i64::from(z) + at).max(0) as u32
}

/// A small generator for Random and Exclusive random, seeded by the trigger.
pub struct Rng(pub u64);

impl Rng {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// The column played after `col` by `motion` (§4); `None` = stop.
pub fn step(motion: u8, col: usize, used: &[usize], rng: &mut Rng) -> Option<usize> {
    match motion {
        1 => None,
        2 => used.iter().copied().find(|&k| k > col).or(used.first().copied()),
        3 => Some(used.iter().copied().find(|&k| k > col).unwrap_or(col)),
        4 => used.iter().copied().find(|&k| k > col),
        5 if !used.is_empty() => Some(used[rng.below(used.len())]),
        6 if used.len() > 1 => {
            let others: Vec<usize> = used.iter().copied().filter(|&k| k != col).collect();
            Some(others[rng.below(others.len())])
        }
        _ => Some(col),
    }
}

pub fn rng(at: u32, track: u16) -> Rng {
    Rng(u64::from(at) << 16 ^ u64::from(track) ^ 0x9e37_79b9_7f4a_7c15)
}

/// `l`'s passes before `at` (or before it falls silent), the one sounding there cut short.
pub fn cut_at(s: &Session, l: &Live, at: u32) -> Vec<Clip> {
    let at = at.min(l.until());
    l.passes.iter().filter(|c| c.position < at).map(|&c| section(s, c, c.position, c.end().min(at))).collect()
}

fn section(s: &Session, clip: Clip, from: u32, to: u32) -> Clip {
    if from == clip.position && to == clip.end() {
        return clip;
    }
    let (origin, end) = window(s, &clip);
    let offset = |at| origin + clip_to_src(s, &clip, f64::from(at - clip.position));
    let mut part = Clip {
        position: from,
        length: to - from,
        window: Some((offset(from), if to == clip.end() { end } else { offset(to) })),
        timeline_length: (clip.timeline_length == Some(clip.length)).then_some(to - from),
        ..clip
    };
    if matches!(clip.source, ClipSource::Channel(_)) && crate::edit::playlist::source_kind(s, clip.source) == crate::edit::playlist::PickKind::Audio {
        if from != clip.position {
            part.set_fade_in(None);
        }
        if to != clip.end() {
            part.set_fade_out(None);
        }
    }
    part
}

fn incorporate(list: &mut Vec<Heard>, mut heard: Heard) {
    // Most of a performance moves forwards and only appends, except when recording over a loop.
    if list.last().is_none_or(|old| old.to <= heard.from) {
        if let Some(last) = list.last_mut().filter(|old| old.to == heard.from && old.continues(heard)) {
            last.to = heard.to;
            if heard.clip.length > last.clip.length {
                last.clip = heard.clip;
            }
        } else {
            list.push(heard);
        }
        return;
    }
    let mut out = Vec::with_capacity(list.len() + 1);
    for old in list.drain(..) {
        if old.to >= heard.from && heard.to >= old.from && old.continues(heard) {
            heard.from = heard.from.min(old.from);
            heard.to = heard.to.max(old.to);
            if old.clip.length > heard.clip.length {
                heard.clip = old.clip;
            }
        } else if old.to <= heard.from || old.from >= heard.to {
            out.push(old);
        } else {
            if old.from < heard.from {
                out.push(Heard { to: heard.from, ..old });
            }
            if old.to > heard.to {
                out.push(Heard { from: heard.to, ..old });
            }
        }
    }
    out.push(heard);
    out.sort_by_key(|piece| piece.from);
    *list = out;
}

fn hear(s: &Session, tracks: &mut BTreeMap<u16, Vec<Heard>>, from: u32, to: u32) {
    let Some(z) = zone_in(s) else { return };
    if from >= to || to <= z {
        return;
    }
    for (&track, live) in &s.perform.live {
        if live.armed || !crate::edit::playlist::track_on(s, track) {
            continue;
        }
        let to = to.min(live.until());
        let first = live.passes.partition_point(|clip| clip.end() <= from);
        for &clip in live.passes[first..].iter().take_while(|clip| clip.position < to) {
            let (a, b) = (from.max(z).max(clip.position), to.min(clip.end()));
            if a < b {
                incorporate(tracks.entry(track).or_default(), Heard { clip, from: a, to: b });
            }
        }
    }
}

/// Follow the playhead while recording. Just before a launch changes the playback plan, commit the preceding audio.
pub fn observe(s: &mut Session, now: u32, checkpoint: bool) {
    if !s.rec.armed || !s.song_mode() || zone_in(s).is_none() {
        s.perform.capture = None;
        return;
    }
    if s.rec.count.is_some() {
        return;
    }
    let looping = crate::record::Opt::Loop.on(&s.settings).then(|| s.transport.loop_traversal()).flatten();
    let mut take = s.perform.capture.take().unwrap_or(Capture { from: now, last: now, looping, tracks: BTreeMap::new() });
    let wraps = take.looping.zip(looping).and_then(|(prior, current)| {
        let (a, b) = current.range;
        if prior.range != current.range || prior.revision != current.revision || now < a || now >= b {
            return None;
        }
        let crossed = current.wraps.wrapping_sub(prior.wraps);
        (crossed > 0).then_some((a, b, crossed))
    });
    if let Some((a, b, crossed)) = wraps {
        hear(s, &mut take.tracks, take.from, b);
        if crossed > 1 {
            hear(s, &mut take.tracks, a, b);
        }
        take.from = a;
    } else if now < take.last {
        hear(s, &mut take.tracks, take.from, take.last);
        take.from = now;
    }
    if checkpoint {
        hear(s, &mut take.tracks, take.from, now);
        take.from = now;
    }
    take.last = now;
    take.looping = looping;
    s.perform.capture = Some(take);
}

fn ranges(pieces: impl IntoIterator<Item = (u32, u32)>) -> Vec<(u32, u32)> {
    let mut result: Vec<(u32, u32)> = Vec::new();
    for (a, b) in pieces {
        if let Some(last) = result.last_mut().filter(|r| a <= r.1) {
            last.1 = last.1.max(b);
        } else {
            result.push((a, b));
        }
    }
    result
}

fn complement(s: &Session, clip: Clip, ranges: &[(u32, u32)]) -> Vec<Clip> {
    let mut out = Vec::new();
    let mut at = clip.position;
    let end = clip.end();
    for &(a, b) in ranges.iter().filter(|&&(a, b)| a < end && clip.position < b) {
        if at < a {
            out.push(section(s, clip, at, a));
        }
        at = b.min(end);
    }
    if at < end {
        out.push(section(s, clip, at, end));
    }
    for piece in out.iter_mut().skip(1) {
        new_id(piece);
    }
    out
}

fn new_id(clip: &mut Clip) {
    clip.id = Id::NONE;
    clip.set_id(0);
}

fn protected_take(s: &Session, clip: &Clip) -> bool {
    if clip.recording.is_some() {
        return true;
    }
    let ClipSource::Channel(ch) = clip.source else { return false };
    let Some(path) = s.project.channel(ch).and_then(|c| c.sample_path.as_deref()) else { return false };
    crate::history::recorded_file(s, std::path::Path::new(path))
        || path.rsplit(['/', '\\']).nth(1).is_some_and(|name| name.eq_ignore_ascii_case("Recorded"))
}

/// Materialize actual heard spans. A later pass takes precedence only where it overlaps an earlier one.
pub fn record(s: &mut Session, stop: u32) -> usize {
    let Some(z) = zone_in(s) else { return 0 };
    let takes = if let Some(mut take) = s.perform.capture.take() {
        hear(s, &mut take.tracks, take.from, take.last);
        take.tracks
    } else {
        let mut tracks = BTreeMap::new();
        hear(s, &mut tracks, z, stop);
        tracks
    };
    s.perform.live.retain(|_, l| l.armed);
    s.perform.keys.retain(|_, track| s.perform.live.contains_key(track));
    s.perform.held = None;
    if takes.is_empty() {
        return 0;
    }
    let source_tracks: std::collections::BTreeSet<_> = takes.keys().copied().collect();
    let mut all = clips(s).to_vec();
    let mut made = 0;
    for (track, heard) in takes {
        let spans = ranges(heard.iter().map(|h| (h.from, h.to)));
        let overlaps = |c: &Clip| spans.iter().any(|&(a, b)| a < c.end() && b > c.position);
        let protected = all.iter().any(|c| c.track == track && overlaps(c) && protected_take(s, c));
        let dest = if protected {
            let available = |row| !source_tracks.contains(&row)
                && track_info(s, row).is_none_or(|t| t.enabled && !t.locked && !t.grouped && t.clip_lock.is_none() && t.link.is_none())
                && !all.iter().any(|c| c.track == row && overlaps(c));
            let Some(row) = (track + 1..TRACKS).chain(0..track).find(|&r| available(r)) else {
                s.touched.views.push(crate::session::View::Message("Performance recording needs a free Playlist track".into()));
                return 0;
            };
            row
        } else {
            all = all.into_iter().flat_map(|clip| {
                if clip.track == track && clip.position >= z && overlaps(&clip) { complement(s, clip, &spans) } else { vec![clip] }
            }).collect();
            track
        };
        made += heard.len();
        all.extend(heard.into_iter().map(|h| {
            let mut clip = section(s, h.clip, h.from, h.to);
            clip.track = dest;
            clip.recording = None;
            clip.set_group(0);
            new_id(&mut clip);
            clip
        }));
    }
    use crate::control::{By, Command, command::ClipIn};
    let clips = all.iter().map(|clip| {
        let mut record = ClipIn::of(clip, &s.project);
        record.copy_timeline_length(clip);
        record
    }).collect();
    if let Err(error) = crate::control::apply_in(s, &By::User, Some(crate::record::RECORDED), vec![Command::SetClips { clips }]) {
        s.touched.views.push(crate::session::View::Message(error));
        return 0;
    }
    made
}

/// Playback starts (§3): clips triggered while stopped start with it; what played before is over.
pub fn starting(s: &mut crate::session::Session) {
    let p = &mut s.perform;
    p.capture = None;
    p.live.retain(|_, l| l.armed);
    p.keys.retain(|_, track| p.live.contains_key(track));
    for l in p.live.values_mut() {
        l.armed = false;
    }
    p.held = None;
}

/// The Marker settings dialog (§1): how many columns and how many bars apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkerForm {
    pub count: u8,
    pub spacing: u8,
}

impl Default for MarkerForm {
    fn default() -> Self {
        MarkerForm { count: 16, spacing: 4 }
    }
}

impl MarkerForm {
    /// The values the boxes' lists offer (Lemon Studio's ranges; the original's were not measured).
    pub const COUNTS: std::ops::RangeInclusive<u8> = 1..=64;
    pub const SPACINGS: std::ops::RangeInclusive<u8> = 1..=16;
}

/// The text of the question Prepare for performance mode asks first (§1).
pub const CONFIRM: &str = "The project will be tweaked for best results in a live performance situation (no undo).";

/// The project as played (§3): the zone silent, each launched clip's passes on its track, and that track's own clips
/// silent while they play (Lemon Studio's design).
pub fn apply(s: &crate::session::Session, p: &mut Project) {
    let Some(z) = zone_in(s) else { return };
    let Some(a) = p.arrangement_mut() else { return };
    let mut played = BTreeMap::new();
    let mut add = Vec::new();
    for (&t, l) in &s.perform.live {
        let passes = cut_at(s, l, l.until());
        played.insert(t, ranges(passes.iter().map(|clip| (clip.position, clip.end()))));
        add.extend(passes);
    }
    a.clips = std::mem::take(&mut a.clips).into_iter().flat_map(|mut c| {
        if c.position < z {
            c.muted = true;
        } else if let Some(spans) = played.get(&c.track) {
            let pieces = complement(s, c, spans);
            if !pieces.is_empty() {
                return pieces;
            }
            c.muted = true;
        }
        vec![c]
    }).chain(add).collect();
    a.clips.sort_by_key(|c| c.position);
}
