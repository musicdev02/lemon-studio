// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon SoundFont Player in Lemon Studio: compiled in like Lemon Drum Sampler, it plays every SoundFont player
//! channel of a project (started from the state the file holds, its font opened from the stored path) and every one
//! added from the picker; saving writes the state it plays back into the channel byte for byte, so the file keeps its
//! own plugin with its font, preset and controls.
//!
// spec: plugins/lemon-soundfont.md §5 (app integration)

#![allow(deprecated)] // writes the project directly at save, as `drums::store` does
use os_model::{Channel, ChannelKind, Project};

use crate::plugins::{Plugins, FX_KEY};

/// The built-in plugin's name (picker, window title).
pub const LEMON_SOUNDFONT: &str = "Lemon SoundFont Player";
/// The plugin id new channels store for it (event 201): the 32-bit player's, which the 64-bit player opens too.
pub const FILE_NAME: &str = "Fruity soundfont player";
/// The 64-bit player's own id.
pub const FILE_NAME_64: &str = "SoundFont Player";

/// Whether file id `id` names the original's SoundFont player (either spelling, any case).
pub fn is_file_name(id: &str) -> bool {
    id.eq_ignore_ascii_case(FILE_NAME) || id.eq_ignore_ascii_case(FILE_NAME_64)
}

/// Whether a channel holds the file's SoundFont player.
pub fn is_soundfont(ch: &Channel) -> bool {
    ch.kind == ChannelKind::Plugin && ch.plugin.as_deref().is_some_and(is_file_name)
}

impl Plugins {
    /// The state the Lemon SoundFont Player on rack row `row` plays, `None` when the row hosts something else.
    pub fn soundfont_file_state(&self, row: usize) -> Option<Vec<u8>> {
        #[cfg(feature = "stock-soundfont")]
        {
            let h = self.hosted.get(&row)?;
            let p = h.lock_for_state()?;
            if p.desc().name != LEMON_SOUNDFONT || !crate::project_plugins::is_builtin(p.desc()) {
                return None;
            }
            lemon_soundfont::params::fl_from_plugin_state(&p.save_state()?)
        }
        #[cfg(not(feature = "stock-soundfont"))]
        {
            let _ = (self, row);
            None
        }
    }
}

/// Before a save: every hosted Lemon SoundFont Player writes the state it plays into its channel (a channel keeps its
/// own spelling of the id).
pub fn store(proj: &mut Project, plugins: &Plugins) {
    for row in plugins.hosted.range(..FX_KEY).map(|(&k, _)| k).collect::<Vec<_>>() {
        let Some(st) = plugins.soundfont_file_state(row) else { continue };
        if let Some(ch) = proj.channels.get_mut(row).filter(|c| c.kind == ChannelKind::Plugin) {
            if !ch.plugin.as_deref().is_some_and(is_file_name) {
                ch.plugin = Some(FILE_NAME.into());
            }
            ch.plugin_state = Some(st);
        }
    }
}

/// Relocate the known v2/v6 font path, keeping its prefix and opaque tail.
/// The path must fit the original's one-byte length and Latin-1 encoding.
pub(crate) fn map_media(raw: &[u8], map: impl FnOnce(&str) -> Option<String>) -> Result<Option<Vec<u8>>, &'static str> {
    #[cfg(feature = "stock-soundfont")]
    {
        let Some(mut state) = lemon_soundfont::state::State::parse(raw)
            .filter(lemon_soundfont::state::State::has_known_path_layout) else { return Ok(None) };
        let stored = state.path();
        if stored.is_empty() || stored.contains('\0') {
            return Ok(None);
        }
        let resolved = resolve_font_path(&stored);
        if let Some(path) = map(&resolved) {
            if path.is_empty() || path.chars().count() > usize::from(u8::MAX)
                || path.chars().any(|c| c == '\0' || u8::try_from(c).is_err())
            {
                return Err("SoundFont file path must fit in 255 Latin-1 bytes");
            }
            state.set_path(&path);
            return Ok(Some(state.to_bytes()));
        }
    }
    #[cfg(not(feature = "stock-soundfont"))]
    let _ = (raw, map);
    Ok(None)
}

#[cfg(feature = "stock-soundfont")]
fn resolve_font_path(stored: &str) -> String {
    if stored.starts_with("./") || stored.starts_with(".\\") {
        stored.to_owned()
    } else {
        lemon_soundfont::resolve(stored)
    }
}

/// The plugin state for a channel's state: the stored font path resolved for the plugin to open (placeholders made
/// real), the stored path kept in the state.
pub fn plugin_state(st: &crate::settings_file::SettingsStore, fl: &[u8]) -> Vec<u8> {
    plugin_state_with_quality(st, fl, None)
}

pub(crate) fn plugin_state_with_quality(st: &crate::settings_file::SettingsStore, fl: &[u8], quality: Option<u8>) -> Vec<u8> {
    #[cfg(feature = "stock-soundfont")]
    {
        let stored = lemon_soundfont::params::stored_path(fl);
        let path = if stored.is_empty() { String::new() } else { crate::plugins::resolve_sample(st, &resolve_font_path(&stored)) };
        lemon_soundfont::params::plugin_state_with_quality(fl, &path, quality)
    }
    #[cfg(not(feature = "stock-soundfont"))]
    {
        let _ = (st, quality);
        fl.to_vec()
    }
}

/// Hosts Lemon SoundFont Player on every SoundFont player channel without an instance, started from the channel's
/// saved state. A row waiting for the picker's own instance is left to it; a row whose instance failed is not tried
/// again.
pub fn sync_soundfont(s: &mut crate::session::Session) {
    if crate::project_plugins::native_first() {
        return;
    }
    let Some(index) = s.plugins.index_of(LEMON_SOUNDFONT) else { return };
    let pending = s.pending_plugin.map(|(r, _)| r);
    let rows: Vec<usize> = (0..s.project.channels.len())
        .filter(|&r| is_soundfont(&s.project.channels[r]))
        .filter(|&r| !s.hosted_rows.contains(&r) && !s.plugins.wrap_failed.contains(&r) && Some(r) != pending)
        .collect();
    if rows.is_empty() {
        return;
    }
    let mut added = false;
    for row in rows {
        if s.plugins.past_deadline() {
            break;
        }
        let channel = &s.project.channels[row];
        let fl = channel.plugin_state.as_deref().unwrap_or_default();
        let quality = s.soundfont_quality.get(&channel.id.0).copied();
        match s.plugins.create_with(row, index, Some(&plugin_state_with_quality(&s.settings, fl, quality))) {
            Ok(_) => {
                s.hosted_rows.push(row);
                added = true;
            }
            Err(e) => {
                s.plugins.wrap_failed.push(row);
                s.touched.views.push(crate::session::View::Message(format!("{LEMON_SOUNDFONT}: {e}")));
            }
        }
    }
    if added {
        s.transport.set_instruments(s.plugins.instruments());
        s.dirty = true;
    }
    s.touched.repaint = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ids_name_the_player() {
        assert!(is_file_name("Fruity soundfont player"));
        assert!(is_file_name("SoundFont Player"));
        assert!(is_file_name("fruity SoundFont Player"));
        assert!(!is_file_name("Fruity Slicer"));
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn archive_relocation_preserves_both_versions_headers_and_opaque_suffixes() {
        const HEAD: usize = 56;
        let source = b"X:\\Banks\\Acoustic.sf2";
        for (version, suffix_len) in [(2u32, 15), (6, 35)] {
            let mut raw = lemon_soundfont::state::State::default().to_bytes()[..HEAD].to_vec();
            raw[..4].copy_from_slice(&version.to_le_bytes());
            raw[8..12].copy_from_slice(&17u32.to_le_bytes());
            raw.push(source.len() as u8);
            raw.extend(source);
            let suffix: Vec<_> = (1..=suffix_len).collect();
            raw.extend(&suffix);
            assert_eq!(map_media(&raw, |path| {
                assert_eq!(path.as_bytes(), source);
                None
            }).unwrap(), None);
            for illegal in ["./bad♪.sf2".to_owned(), format!("./{}.sf2", "a".repeat(255))] {
                assert!(map_media(&raw, |_| Some(illegal)).is_err());
            }
            let moved = map_media(&raw, |_| Some("./Piano_2.sf2".into())).unwrap().unwrap();
            assert_eq!(&moved[..HEAD], &raw[..HEAD]);
            assert_eq!(&moved[HEAD + 1 + usize::from(moved[HEAD])..], suffix.as_slice());
            assert_eq!(lemon_soundfont::params::stored_path(&moved), "./Piano_2.sf2");

            // Unknown revisions and states truncated before their required footer cannot supply an archive path.
            raw[..4].copy_from_slice(&7u32.to_le_bytes());
            assert_eq!(map_media(&raw, |_| panic!("unknown state layout")).unwrap(), None);
            raw[..4].copy_from_slice(&version.to_le_bytes());
            raw.truncate(HEAD + 1 + source.len());
            assert_eq!(map_media(&raw, |_| panic!("truncated state")).unwrap(), None);
        }
    }

    /// A channel's state reaches the plugin whole, and its font path is resolved for opening.
    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn the_channel_state_reaches_the_plugin() {
        let mut st = lemon_soundfont::state::State::default();
        st.set_path("C:\\fonts\\piano.sf2");
        let fl = st.to_bytes();
        let blob = plugin_state(&crate::settings_file::SettingsStore::memory(), &fl);
        assert_eq!(lemon_soundfont::params::fl_from_plugin_state(&blob), Some(fl));
        assert!(String::from_utf8_lossy(&blob).contains("piano.sf2"));
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn a_reopened_soundfont_program_uses_its_fixed_velocity() {
        use crate::capture_font::{self, Zone};
        use crate::instrument_capture::ZoneTone;
        use crate::{project_io, session::Session};
        use lemon_soundfont::{sf2::{g, Font}, state::State};

        let dir = std::env::temp_dir().join(format!("lemon-fixed-sf2-velocity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Program velocity.sf2");
        let zone = |freq: f32| {
            let signal: Vec<_> = (0..12000).map(|i| (i as f32 * std::f32::consts::TAU * freq / 48000.0).sin() * 0.5).collect();
            Zone { low: 60, high: 60, root: 60, rate: 48000, loop_frames: None, velocity: [0, 127],
                cycle_group: 1, tone: ZoneTone { fine_cents: 86, ..Default::default() }, left: signal.clone(), right: signal }
        };
        let mut bank = capture_font::encode("Fixed velocity", &[zone(300.0), zone(420.0)]).unwrap();
        let table = |tag: &[u8]| bank.windows(4).rposition(|v| v == tag).unwrap() + 8;
        let igen = table(b"igen");
        let phdr = table(b"phdr");
        let size = u32::from_le_bytes(bank[igen - 4..igen].try_into().unwrap()) as usize;
        // Replace the exported tuning generator with the same-width SF2 velocity generator in this fixture.
        for generator in bank[igen..igen + size].chunks_exact_mut(4) {
            if u16::from_le_bytes(generator[..2].try_into().unwrap()) == g::FINE_TUNE as u16 {
                generator[..2].copy_from_slice(&(g::VELOCITY as u16).to_le_bytes());
            }
        }
        bank[phdr + 38 + 22..phdr + 38 + 24].copy_from_slice(&3u16.to_le_bytes());
        std::fs::write(&path, &bank).unwrap();
        let font = Font::parse(&bank).unwrap();
        let program = font.find(3, 1).unwrap();
        let voices = font.voices(program, 60, 40);
        assert_eq!(voices.len(), 2);
        assert!(voices.iter().all(|v| v.gens[g::VELOCITY] == 86));

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_path(path.to_str().unwrap());
        state.set_preset(&font, program);
        let bytes = state.to_bytes();
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Fixed velocity".into(), bytes.clone());
        let native = dir.join("Program velocity.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let mut loaded = session(reopened);
        sync_soundfont(&mut loaded);
        assert_eq!(loaded.plugins.soundfont_file_state(row), Some(bytes));
        let render = |vel: f32, id| {
            let mut p = loaded.plugins.hosted[&row].plugin.lock().unwrap();
            let (mut l, mut r) = (vec![0.0f32; 8192], vec![0.0f32; 8192]);
            p.scheduled_note_start(0, 60, vel / 128.0, 0.0, Default::default(), id);
            p.process(48000, &mut l, &mut r);
            p.reset();
            let steady = &l[1024..];
            let rms = (steady.iter().map(|v| v * v).sum::<f32>() / steady.len() as f32).sqrt();
            let crossings = steady.windows(2).filter(|v| v[0] <= 0.0 && v[1] > 0.0).count();
            (rms, crossings)
        };
        let soft = render(40.0, 1);
        let loud = render(120.0, 2);
        drop(loaded);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("bank 3 program 1 level and crossings, soft {soft:?}, loud {loud:?}");
        assert_eq!(soft.1, 63, "selected program plays the 420 Hz source");
        assert_eq!(soft.1, loud.1);
        assert!(soft.0 > 0.01 && (loud.0 - soft.0).abs() < 1e-6, "fixed velocity should hold the level: {soft:?}, {loud:?}");
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn reopened_soundfont_keeps_a_signal_carried_in_the_low_byte() {
        use crate::capture_font::{self, Zone};
        use crate::{project_io, session::Session};
        use lemon_soundfont::state::State;

        let dir = std::env::temp_dir().join(format!("lemon-sf2-sm24-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Quiet tone.sf2");
        let tone: Vec<_> = (0..8192).map(|i| 0.004 + 0.003 * (i as f32 * std::f32::consts::TAU / 100.0).sin()).collect();
        let zone = Zone { low: 60, high: 60, root: 60, rate: 48000, loop_frames: None, velocity: [0, 127],
            cycle_group: 0, tone: Default::default(), left: tone.clone(), right: tone };
        let mut bank = capture_font::encode("Quiet tone", &[zone]).unwrap();
        let version = bank.windows(4).position(|tag| tag == b"ifil").unwrap() + 8;
        bank[version + 2] = 4;
        let sdta = bank.windows(4).position(|tag| tag == b"sdta").unwrap();
        let size = u32::from_le_bytes(bank[sdta - 4..sdta].try_into().unwrap()) as usize;
        let end = sdta + size;
        assert_eq!(&bank[sdta + 4..sdta + 8], b"smpl");
        let words = bank[sdta + 12..end].chunks_exact_mut(2);
        let mut chunk = b"sm24".to_vec();
        chunk.extend((words.len() as u32).to_le_bytes());
        for word in words {
            assert_eq!(word[1], 0);
            chunk.push(word[0]);
            word[0] = 0;
        }
        bank[sdta - 4..sdta].copy_from_slice(&((size + chunk.len()) as u32).to_le_bytes());
        bank.splice(end..end, chunk);
        let riff_size = (bank.len() - 8) as u32;
        bank[4..8].copy_from_slice(&riff_size.to_le_bytes());
        std::fs::write(&path, bank).unwrap();

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_path(path.to_str().unwrap());
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Quiet tone".into(), state.to_bytes());
        let native = dir.join("Quiet tone.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let mut loaded = session(reopened);
        sync_soundfont(&mut loaded);
        let (mut left, mut right) = (vec![0.0; 4096], vec![0.0; 4096]);
        {
            let mut p = loaded.plugins.hosted[&row].plugin.lock().unwrap();
            p.scheduled_note_start(0, 60, 100.0 / 128.0, 0.0, Default::default(), 1);
            p.process(48000, &mut left, &mut right);
        }
        drop(loaded);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        let measures = [left, right].map(|samples| {
            let steady = &samples[512..3512];
            let peak = steady.iter().copied().fold(0.0f32, f32::max);
            let mean = steady.iter().sum::<f32>() / steady.len() as f32;
            let cycles = steady.windows(2).filter(|pair| pair[0] <= mean && pair[1] > mean).count();
            (peak, cycles)
        });
        eprintln!("Quiet reopened SF2.04 stereo peaks and cycle counts {measures:?}");
        assert!(measures.iter().all(|(peak, cycles)| *peak > 1e-5 && *peak < 1e-4 && *cycles == 30),
            "the hosted instrument renders a quiet 480 Hz waveform in both channels");
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn a_reopened_soundfont_loop_does_not_repeat_the_attack() {
        use crate::capture_font::{self, Zone};
        use crate::{project_io, session::Session};
        use lemon_soundfont::state::State;

        let dir = std::env::temp_dir().join(format!("lemon-sf2-loop-history-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Sustain with guards.sf2");
        let zone = |key, attack: f32| {
            // Give the SF2 loop equivalent four-frame guards. The next 28 taps of an HQ kernel are
            // outside those guards, and should see the previous pass once the voice has looped.
            let signal: Vec<_> = (0..1600).map(|i| match i {
                0..124 => attack,
                124..196 => 0.25 * ((i as f32 - 128.0) * std::f32::consts::TAU / 64.0).sin(),
                _ => -0.3,
            }).collect();
            Zone { low: key, high: key, root: key - 5, rate: 48000, loop_frames: Some([128, 192]), velocity: [0, 127],
                cycle_group: 0, tone: Default::default(), left: signal.clone(), right: signal }
        };
        let bank = capture_font::encode("Sustain with guards", &[zone(65, 0.75), zone(67, -0.75)]).unwrap();
        std::fs::write(&path, bank).unwrap();
        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_path(path.to_str().unwrap());
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Sustain with guards".into(), state.to_bytes());
        let native = dir.join("Sustain with guards.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let mut loaded = session(reopened);
        sync_soundfont(&mut loaded);
        let render = |key| {
            let mut p = loaded.plugins.hosted[&row].plugin.lock().unwrap();
            let (mut held, mut release, mut right) = (vec![0.0f32; 4130], vec![0.0f32; 4096], vec![0.0f32; 4130]);
            // Both zones play five semitones above their root: Classic uses its 32-tap-per-side sinc here.
            p.scheduled_note_start(0, key, 100.0 / 128.0, 0.0, Default::default(), 1);
            p.process(48000, &mut held, &mut right);
            // Release just after a wrap so the interpolation still needs the preceding loop pass.
            p.scheduled_note_off(0, key, None, 1);
            p.process(48000, &mut release, &mut right[..4096]);
            p.reset();
            (held, release)
        };
        let (a, a_released) = render(65);
        let (b, b_released) = render(67);
        let difference = |a: &[f32], b: &[f32]| a.iter().zip(b).fold(0.0f32, |p, (x, y)| p.max((x - y).abs()));
        let attack = difference(&a[..256], &b[..256]);
        let hold = difference(&a[1024..], &b[1024..]);
        let release = difference(&a_released, &b_released);
        drop(loaded);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("Loop waveform difference between two attacks: onset {attack}, sustain {hold}, release {release}");
        assert!(attack > 0.1 && a[1024..].iter().any(|v| v.abs() > 0.03));
        assert!(hold < 1e-7, "sustain should not borrow from either attack: {hold}");
        assert!(release < 1e-7 && a_released[..768].iter().any(|v| *v < -0.03), "the same sample tail should play after release");
        assert!(a_released[2048..].iter().all(|v| v.abs() < 1e-7), "release should end");
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn a_reopened_soundfont_follows_the_mod_wheel_on_a_held_note() {
        use crate::capture_font::{self, Zone};
        use crate::{project_io, session::Session};
        use lemon_soundfont::state::State;

        let dir = std::env::temp_dir().join(format!("lemon-sf2-held-mod-wheel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Modulated sine.sf2");
        let wave = (0..64000).map(|i| {
            (i as f32 * std::f32::consts::TAU * 880.0 / 48000.0).sin() * 0.25
        }).collect::<Vec<_>>();
        let zone = Zone { low: 60, high: 60, root: 60, rate: 48000, loop_frames: None, velocity: [0, 127],
            cycle_group: 0, tone: Default::default(), left: wave.clone(), right: wave };
        std::fs::write(&path, capture_font::encode("Modulated sine", &[zone]).unwrap()).unwrap();
        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_path(path.to_str().unwrap());
        let bytes = state.to_bytes();
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Modulated sine".into(), bytes.clone());
        let native = dir.join("Modulated sine.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let mut played = session(reopened);
        sync_soundfont(&mut played);

        let (flat, vibrato, back) = {
            let note = &played.plugins.hosted[&row].plugin;
            note.lock().unwrap().scheduled_note_start(0, 60, 100.0 / 128.0, 0.0, Default::default(), 1);
            let render = |frames| {
                let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
                note.lock().unwrap().process(48000, &mut l, &mut r);
                let crossings: Vec<_> = l[1024..].windows(2).enumerate().filter_map(|(i, v)| {
                    (v[0] <= 0.0 && v[1] > 0.0).then(|| i as f32 - v[0] / (v[1] - v[0]))
                }).collect();
                assert!(crossings.len() > 100);
                crossings.windows(2).map(|w| 48000.0 / (w[1] - w[0]))
                    .fold((f32::INFINITY, 0.0f32), |(a, b), hz| (a.min(hz), b.max(hz)))
            };
            let flat = render(8192);
            note.lock().unwrap().midi(0, [0xb0, 1, 127]);
            let vibrato = render(24000);
            note.lock().unwrap().midi(0, [0xb0, 1, 0]);
            let back = render(8192);
            (flat, vibrato, back)
        };
        assert_eq!(played.plugins.soundfont_file_state(row), Some(bytes));
        drop(played);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("Held SoundFont note Hz: wheel down {flat:?}, up {vibrato:?}, down again {back:?}");
        for (lo, hi) in [flat, back] {
            assert!((878.0..882.0).contains(&lo) && hi - lo < 1.0);
        }
        assert!(vibrato.0 < 862.0 && vibrato.1 > 898.0, "wheel up should add vibrato to the held note: {vibrato:?}");
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn reopened_soundfont_applies_authored_pitch_modulation_to_a_held_note() {
        use crate::capture_font::{self, Zone};
        use crate::{project_io, session::Session};
        use lemon_soundfont::{sf2::g, state::State};

        let dir = std::env::temp_dir().join(format!("lemon-sf2-held-pitch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Pitch controls.sf2");
        let tone: Vec<_> = (0..48000).map(|i| (i as f32 * std::f32::consts::TAU * 880.0 / 48000.0).sin() * 0.25).collect();
        let zone = Zone { low: 60, high: 60, root: 60, rate: 48000, loop_frames: None, velocity: [1, 127],
            cycle_group: 0, tone: Default::default(), left: tone.clone(), right: tone };
        let mut bank = capture_font::encode("Pitch controls", &[zone]).unwrap();
        let imod = bank.windows(4).rposition(|tag| tag == b"imod").unwrap() + 8;
        assert_eq!(&bank[imod - 4..imod], &30u32.to_le_bytes());
        // Replace the two authored instrument modulators with a disabled default wheel and
        // a separate controller that smoothly raises the pitch by a quarter tone.
        for (i, ports) in [[0x020Eu16, g::FINE_TUNE as u16, 0, 0x0010, 0], [0x80 | 74, g::FINE_TUNE as u16, 50, 0, 0]].into_iter().enumerate() {
            let bytes: Vec<_> = ports.into_iter().flat_map(u16::to_le_bytes).collect();
            bank[imod + i * 10..imod + (i + 1) * 10].copy_from_slice(&bytes);
        }
        std::fs::write(&path, bank).unwrap();

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_path(path.to_str().unwrap());
        let mut saved = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut saved, FILE_NAME, "Pitch controls".into(), state.to_bytes());
        let native = dir.join("Pitch controls.lemon");
        let snapshot = saved.project.clone();
        project_io::write_in(&mut saved, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, project, _) = project_io::read(&native).unwrap();
        let mut loaded = session(project);
        sync_soundfont(&mut loaded);
        let measured = {
            let mut p = loaded.plugins.hosted[&row].plugin.lock().unwrap();
            p.midi(0, [0x90, 60, 100]);
            [(0, 64, 0), (127, 127, 0), (127, 127, 127), (0, 64, 0)].map(|(bend_low, bend_high, cc)| {
                p.midi(0, [0xe0, bend_low, bend_high]);
                p.midi(0, [0xb0, 74, cc]);
                let (mut left, mut right) = (vec![0.0f32; 8192], vec![0.0f32; 8192]);
                p.process(48000, &mut left, &mut right);
                let crossings: Vec<_> = left[512..].windows(2).enumerate().filter_map(|(i, pair)| {
                    (pair[0] <= 0.0 && pair[1] > 0.0).then(|| i as f32 - pair[0] / (pair[1] - pair[0]))
                }).collect();
                assert!(crossings.len() > 100);
                48000.0 * (crossings.len() - 1) as f32 / (crossings.last().unwrap() - crossings[0])
            })
        };
        drop(loaded);
        drop(saved);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("Held SF2 pitch at center, full wheel, wheel + CC74, and reset: {measured:?} Hz");
        let expected = [880.0, 880.0, 880.0 * 2f32.powf(50.0 / 1200.0), 880.0];
        assert!(measured.into_iter().zip(expected).all(|(got, expected)| (got - expected).abs() < 0.1));
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn reopened_soundfont_applies_its_cutoff_controller_to_a_held_note() {
        use crate::capture_font::{self, Zone};
        use crate::{project_io, session::Session};
        use lemon_soundfont::{sf2::g, state::State};

        let dir = std::env::temp_dir().join(format!("lemon-sf2-held-filter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Brightness.sf2");
        let tone = |period: f32| (0..16384).map(|i| (i as f32 * std::f32::consts::TAU / period).sin() * 0.25).collect();
        let zone = Zone { low: 60, high: 60, root: 60, rate: 48000, loop_frames: None, velocity: [1, 127],
            cycle_group: 0, tone: Default::default(), left: tone(96.0), right: tone(8.0) };
        let mut bank = capture_font::encode("Brightness", &[zone]).unwrap();
        let imod = bank.windows(4).rposition(|tag| tag == b"imod").unwrap() + 8;
        assert_eq!(&bank[imod + 10..imod + 14], &[0x02, 0x01, g::FILTER_FC as u8, 0]);
        // This bank closes the filter by five octaves at full CC74.
        bank[imod + 10..imod + 12].copy_from_slice(&(0x80u16 | 74).to_le_bytes());
        bank[imod + 14..imod + 16].copy_from_slice(&(-6000i16).to_le_bytes());
        std::fs::write(&path, bank).unwrap();

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_path(path.to_str().unwrap());
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Brightness".into(), state.to_bytes());
        let native = dir.join("Brightness.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let mut loaded = session(reopened);
        sync_soundfont(&mut loaded);
        let levels = {
            let mut p = loaded.plugins.hosted[&row].plugin.lock().unwrap();
            p.midi(0, [0x90, 60, 100]);
            [0, 127, 0].map(|cc| {
                let (mut left, mut right) = (vec![0.0; 4096], vec![0.0; 4096]);
                p.midi(0, [0xb0, 74, cc]);
                p.process(48000, &mut left, &mut right);
                [left, right].map(|samples| {
                    let steady = &samples[1024..];
                    (steady.iter().map(|sample| sample * sample).sum::<f32>() / steady.len() as f32).sqrt()
                })
            })
        };
        drop(loaded);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("Held SoundFont stereo RMS for CC74 0, 127, 0: {levels:?}");
        let [open, closed, reopened] = levels;
        assert!(open.iter().all(|v| *v > 0.04));
        assert!(closed[0] > open[0] * 0.8 && closed[1] < open[1] * 0.05);
        assert!((reopened[0] - open[0]).abs() < 1e-4 && (reopened[1] - open[1]).abs() < 1e-4);
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn reopened_soundfont_pedals_hold_only_their_notes() {
        use crate::capture_font::{self, Zone};
        use crate::{project_io, session::Session};
        use lemon_soundfont::state::{Control, State};
        use os_engine::NoteLevels;

        let dir = std::env::temp_dir().join(format!("lemon-sf2-pedals-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Pedal stereo.sf2");
        let wave: Vec<_> = (0..4096).map(|i| (i as f32 * std::f32::consts::TAU / 64.0).sin() * 0.25).collect();
        let zone = |key, left| Zone { low: key, high: key, root: key, rate: 48000, loop_frames: Some([512, 1024]),
            velocity: [0, 127], cycle_group: 0, tone: Default::default(),
            left: if left { wave.clone() } else { vec![0.0; wave.len()] },
            right: if left { vec![0.0; wave.len()] } else { wave.clone() } };
        std::fs::write(&path, capture_font::encode("Pedal stereo", &[zone(60, true), zone(62, false)]).unwrap()).unwrap();
        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_control(Control::Release, Some(20));
        state.set_path(path.to_str().unwrap());
        let bytes = state.to_bytes();
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Pedal stereo".into(), bytes.clone());
        let native = dir.join("Pedal stereo.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let mut r = session(reopened);
        sync_soundfont(&mut r);

        let (initial, expression, volume, damper_hold, damper_tail, latched, both, after) = {
            let mut p = r.plugins.hosted[&row].plugin.lock().unwrap();
            let attack = |p: &mut dyn os_host::Plugin, key, channel, id| {
                p.scheduled_note_start(0, key, 100.0 / 128.0, 0.0, NoteLevels { channel, ..Default::default() }, id);
            };
            let render = |p: &mut dyn os_host::Plugin, frames: usize, at: usize| {
                let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
                p.process(48000, &mut l, &mut r);
                [&l[at..], &r[at..]].map(|side| side.iter().map(|v| v.abs()).fold(0.0, f32::max))
            };
            attack(&mut *p, 60, 2, 1);
            attack(&mut *p, 62, 5, 2);
            let initial = render(&mut *p, 4096, 1024);
            let expression = [64, 0, 127].map(|value| {
                p.midi(0, [0xb2, 11, value]);
                render(&mut *p, 4096, 1024)
            });
            let volume = [64, 0, 127].map(|value| {
                p.midi(0, [0xb2, 7, value]);
                render(&mut *p, 4096, 1024)
            });
            p.midi(0, [0xb2, 64, 64]); // Lowest on value, channel 3 in the rack.
            p.scheduled_note_off(0, 60, None, 1);
            p.scheduled_note_off(0, 62, None, 2);
            let damper_hold = render(&mut *p, 8192, 4096);
            p.midi(0, [0xb2, 64, 63]); // Highest off value.
            let damper_tail = [render(&mut *p, 512, 0)[0], render(&mut *p, 8192, 4096)[0]];
            p.reset();

            attack(&mut *p, 60, 2, 3);
            render(&mut *p, 4096, 1024);
            p.midi(0, [0xb2, 66, 127]);
            attack(&mut *p, 62, 2, 4);
            render(&mut *p, 4096, 1024);
            p.scheduled_note_off(0, 60, None, 3);
            p.scheduled_note_off(0, 62, None, 4);
            let latched = render(&mut *p, 8192, 4096);
            p.midi(0, [0xb2, 64, 127]);
            p.midi(0, [0xb2, 66, 0]);
            let both = render(&mut *p, 8192, 4096);
            p.midi(0, [0xb2, 64, 0]);
            let after = render(&mut *p, 8192, 4096);
            (initial, expression, volume, damper_hold, damper_tail, latched, both, after)
        };
        assert_eq!(r.plugins.soundfont_file_state(row), Some(bytes));
        drop(r);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("SoundFont pedal peaks: initial {initial:?}, damper {damper_hold:?}, tail {damper_tail:?}, sostenuto {latched:?}, transfer {both:?}, up {after:?}");
        eprintln!("Held SoundFont CC11 stereo peaks for 64, 0, and 127: {expression:?}");
        eprintln!("Held SoundFont CC7 stereo peaks for 64, 0, and 127: {volume:?}");
        assert!(initial.iter().all(|v| *v > 0.1));
        let [half, low, restored] = expression;
        assert!((0.4..0.8).contains(&(half[0] / initial[0])) && low[0] < initial[0] * 0.03,
            "CC11 should attenuate the already-held left note: {initial:?}, {expression:?}");
        assert!((restored[0] - initial[0]).abs() < 0.001);
        assert!(expression.iter().all(|p| (p[1] - initial[1]).abs() < 0.001), "CC11 must stay on its MIDI channel");
        assert_eq!(volume, expression, "CC7 has the same standard attenuation curve and channel scope as CC11");
        for [left, right] in [damper_hold, latched, both] {
            assert!(left > 0.1 && right < 1e-6, "only the covered note should sound: {left}, {right}");
        }
        assert!(damper_tail[0] > 0.05 && damper_tail[1] < 1e-6 && after == [0.0; 2], "pedal lift should let the release finish");
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn reopened_soundfont_patterns_keep_the_pan_of_each_overlapping_note() {
        use crate::capture_font::{self, Zone};
        use crate::{project_io, session::Session};
        use lemon_soundfont::{sf2::g, state::State};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::Note;

        let dir = std::env::temp_dir().join(format!("lemon-sf2-pattern-pan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Centered sine.sf2");
        let wave: Vec<_> = (0..36000).map(|i| (i as f32 * std::f32::consts::TAU * 440.0 / 48000.0).sin() * 0.15).collect();
        let zone = Zone { low: 60, high: 60, root: 60, rate: 48000, loop_frames: None, velocity: [0, 127],
            cycle_group: 0, tone: Default::default(), left: wave.clone(), right: wave };
        let mut bank = capture_font::encode("Centered sine", &[zone]).unwrap();
        let table = bank.windows(4).rposition(|w| w == b"igen").unwrap() + 8;
        let size = u32::from_le_bytes(bank[table - 4..table].try_into().unwrap()) as usize;
        for generator in bank[table..table + size].chunks_exact_mut(4) {
            if u16::from_le_bytes(generator[..2].try_into().unwrap()) == g::PAN as u16 {
                generator[2..].fill(0);
            }
        }
        std::fs::write(&path, bank).unwrap();
        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut state = State::default();
        state.set_path(path.to_str().unwrap());
        let bytes = state.to_bytes();
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Centered sine".into(), bytes.clone());
        s.project.get_mut().tempo = Some(120.0);
        s.project.get_mut().patterns[0].notes = vec![
            Note { key: 60, length: 96, pan: 0, ..Note::step(row as u16, 0) },
            Note { key: 60, length: 96, pan: 128, ..Note::step(row as u16, 48) },
        ];
        let native = dir.join("Opposite pans.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        let mut r = session(reopened);
        assert_eq!(r.project.patterns[0].notes.iter().map(|n| n.pan).collect::<Vec<_>>(), [0, 128]);
        sync_soundfont(&mut r);
        let got = Engine::with_instruments(&r.project, &mut SampleLibrary::default(), 48000, PlayMode::Pattern(1),
            &r.plugins.instruments()).render_all(512);
        let peaks = |start: usize| got[2 * start..2 * (start + 2048)].chunks_exact(2)
            .fold([0.0f32; 2], |p, s| [p[0].max(s[0].abs()), p[1].max(s[1].abs())]);
        let (first, both, second) = (peaks(4096), peaks(16384), peaks(28672));
        let (pressed, midi_pan) = {
            let mut p = r.plugins.hosted[&row].plugin.lock().unwrap();
            p.reset();
            p.scheduled_note_start(0, 60, 100.0 / 128.0, 0.0, os_engine::NoteLevels { pan: 0.5, channel: 2, ..Default::default() }, 1);
            let render = |p: &mut dyn os_host::Plugin| {
                let mut l = [0.0f32; 4096];
                let mut r = [0.0f32; 4096];
                p.process(48000, &mut l, &mut r);
                [&l[1024..], &r[1024..]].map(|side| side.iter().map(|v| v.abs()).fold(0.0, f32::max))
            };
            let pressed = render(&mut *p);
            let midi_pan = [0, 64, 127].map(|value| {
                p.midi(0, [0xb2, 10, value]);
                render(&mut *p)
            });
            (pressed, midi_pan)
        };
        assert_eq!(r.plugins.soundfont_file_state(row), Some(bytes));
        drop(r);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("SoundFont note pan stereo peaks: first {first:?}, overlap {both:?}, second {second:?}");
        eprintln!("Held SoundFont stereo peaks at assigned pan {pressed:?}, then CC10 0, 64 and 127: {midi_pan:?}");
        assert!(first[0] > 0.1 && first[1] < 1e-6 && second[0] < 1e-6 && second[1] > 0.1);
        assert!((both[0] - first[0]).abs() < 0.01 && (both[1] - second[1]).abs() < 0.01);
        let [left, centre, right] = midi_pan;
        assert!(left[0] > left[1] * 2.0 && right[0] < 1e-7 && right[1] > 0.1);
        assert!(centre.iter().zip(pressed).all(|(a, b)| (a - b).abs() < 0.001), "centred MIDI pan restores the note's own pan offset");
    }
}
