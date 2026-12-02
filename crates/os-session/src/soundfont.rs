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

/// Relocate the known v2/v6 font path in an archive's copy of a channel, keeping its prefix and opaque tail.
/// The archive name must fit the original's one-byte length and Latin-1 encoding.
pub(crate) fn map_media(ch: &mut Channel, map: impl FnOnce(&str) -> Option<String>) -> Result<(), &'static str> {
    #[cfg(feature = "stock-soundfont")]
    {
        if !is_soundfont(ch) {
            return Ok(());
        }
        let Some(mut state) = ch.plugin_state.as_deref().and_then(lemon_soundfont::state::State::parse)
            .filter(lemon_soundfont::state::State::has_known_path_layout) else { return Ok(()) };
        let stored = state.path();
        if stored.is_empty() || stored.contains('\0') {
            return Ok(());
        }
        let resolved = resolve_font_path(&stored);
        if let Some(path) = map(&resolved) {
            if path.is_empty() || path.chars().count() > usize::from(u8::MAX)
                || path.chars().any(|c| c == '\0' || u8::try_from(c).is_err())
            {
                return Err("SoundFont archive path must fit in 255 Latin-1 bytes");
            }
            state.set_path(&path);
            ch.plugin_state = Some(state.to_bytes());
        }
    }
    #[cfg(not(feature = "stock-soundfont"))]
    let _ = (ch, map);
    Ok(())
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

fn plugin_state_with_quality(st: &crate::settings_file::SettingsStore, fl: &[u8], quality: Option<u8>) -> Vec<u8> {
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
        for (id, version, suffix_len) in [(FILE_NAME, 2u32, 15), (FILE_NAME_64, 6, 35)] {
            let mut raw = lemon_soundfont::state::State::default().to_bytes()[..HEAD].to_vec();
            raw[..4].copy_from_slice(&version.to_le_bytes());
            raw[8..12].copy_from_slice(&17u32.to_le_bytes());
            raw.push(source.len() as u8);
            raw.extend(source);
            let suffix: Vec<_> = (1..=suffix_len).collect();
            raw.extend(&suffix);
            let mut ch = crate::projects::sampler_channel(0, id, 0);
            ch.kind = ChannelKind::Plugin;
            ch.plugin = Some(id.into());
            ch.plugin_state = Some(raw.clone());
            map_media(&mut ch, |path| {
                assert_eq!(path.as_bytes(), source);
                None
            }).unwrap();
            assert_eq!(ch.plugin_state.as_ref(), Some(&raw));
            for illegal in ["./bad♪.sf2".to_owned(), format!("./{}.sf2", "a".repeat(255))] {
                assert!(map_media(&mut ch, |_| Some(illegal)).is_err());
                assert_eq!(ch.plugin_state.as_ref(), Some(&raw));
            }
            map_media(&mut ch, |_| Some("./Piano_2.sf2".into())).unwrap();
            let moved = ch.plugin_state.as_ref().unwrap();
            assert_eq!(&moved[..HEAD], &raw[..HEAD]);
            assert_eq!(&moved[HEAD + 1 + usize::from(moved[HEAD])..], suffix.as_slice());
            assert_eq!(lemon_soundfont::params::stored_path(moved), "./Piano_2.sf2");
            assert_eq!(ch.plugin.as_deref(), Some(id));

            // Unknown revisions and states truncated before their required footer cannot supply an archive path.
            raw[..4].copy_from_slice(&7u32.to_le_bytes());
            ch.plugin_state = Some(raw.clone());
            map_media(&mut ch, |_| panic!("unknown state layout")).unwrap();
            raw[..4].copy_from_slice(&version.to_le_bytes());
            raw.truncate(HEAD + 1 + source.len());
            ch.plugin_state = Some(raw.clone());
            map_media(&mut ch, |_| panic!("truncated state")).unwrap();
            assert_eq!(ch.plugin_state.as_ref(), Some(&raw));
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
}
