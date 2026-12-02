// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::misc` (step 9: the session's side stays there).

#![allow(unused_imports)]
use crate::misc_page::{self as mp};
use os_model::{Channel, ChannelMisc};
#[allow(unused_imports)]
use crate::misc::*;

/// A Misc tab edit of rack row `row`: the channel model, its hosted Lemon Sampler (root / fine), then playback.
/// The arpeggio source is one undo step. Other Misc tweaks follow the existing no-step behavior.
pub fn set(app: &mut crate::app::App, row: usize, m: M, v: f32) {
    let s = &mut app.state;
    crate::mixer::track_ids(s);
    let Some(channel) = s.session.project.channels.get(row).map(|c| c.id.0) else { return };
    let c = crate::control::command::Command::SetMisc { channel, values: [(m.key(), v)].into() };
    let result = if m == M::ArpChord {
        crate::control_ui::command(s, "Arpeggiator template", None, vec![c]).map(drop)
    } else {
        crate::control_ui::run(s, vec![c]).map(drop)
    };
    if let Err(e) = result {
        s.message = Some(e);
    }
    s.session.dirty = true;
    app.invalidate();
}

/// Rack row `row`'s Lemon Sampler takes the Misc values it plays again (after an undo put them back).
pub fn follow(app: &mut crate::app::App, row: usize) {
    app.host(|s| follow_in(s, row));
}

/// The list menu of a Misc value (chord list, number boxes) at canvas point (x, y); the current value is ticked. A knob or
/// slider's menu is "Reset" (spec: ui/knobs.md "Owner decisions").
#[cfg(plugin_windows)]
pub fn menu(app: &crate::app::App, row: usize, m: M, x: f32, y: f32) -> crate::playlist::Popup {
    use crate::playlist::{Cmd, Mark, PItem, Popup};
    if mp::draggable(m) && !mp::list_on_right(m) {
        return Popup { x, y, items: vec![PItem::new("Reset", Cmd::Misc(row, m, mp::default_of(m)))], sub: None, scroll: [0; 2] };
    }
    let cur = app.state.session.project.channels.get(row).map_or(mp::default_of(m), |ch| get(&ch.misc, m));
    let entries = mp::list_entries(m);
    let item = |label, v: f32| PItem::new(label, Cmd::Misc(row, m, v)).mark(Mark::Radio((v - cur).abs() < 0.5));
    let items = if m == M::ArpChord {
        use os_model::{arp_templates::Template, chords::FIRST_SCALE};
        let retrigger = Template::RetriggerHeld.choice();
        let mut base = Vec::new();
        let mut chords = Vec::new();
        let mut scales = Vec::new();
        let mut sequences = Vec::new();
        for (label, value) in entries {
            let choice = value as i32;
            let group = if choice <= 0 || choice == retrigger { &mut base }
                else if choice < FIRST_SCALE as i32 { &mut chords }
                else if choice <= CHORD_ENTRIES { &mut scales }
                else { &mut sequences };
            group.push(item(label, value));
        }
        base.extend([PItem::sub("Chords", chords), PItem::sub("Scales", scales), PItem::sub("Sequences", sequences)]);
        base
    } else {
        entries.into_iter().map(|(label, value)| item(label, value)).collect()
    };
    Popup { x, y, items, sub: None, scroll: [0; 2] }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Misc knob's or slider's right-click menu is Reset, to the page's default; a list keeps its values.
    #[cfg(plugin_windows)]
    #[test]
    fn knob_and_slider_menus_reset() {
        use crate::playlist::Cmd;
        let mut app = crate::app::App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        for m in [M::LevelPan, M::TimeGate, M::VolMid, M::Fine] {
            let menu = menu(&app, 0, m, 0.0, 0.0);
            assert_eq!(menu.items.len(), 1, "{m:?}");
            assert_eq!((menu.items[0].label.as_ref(), &menu.items[0].cmd), ("Reset", &Cmd::Misc(0, m, mp::default_of(m))), "{m:?}");
        }
        assert!(menu(&app, 0, M::PolyMax, 0.0, 0.0).items.len() > 1, "a number box's list");
        assert!(menu(&app, 0, M::ArpChord, 0.0, 0.0).items.len() > 1, "the chord list");
    }

    #[cfg(plugin_windows)]
    #[test]
    fn template_picker_groups_named_entries_and_checks_its_choice() {
        use crate::playlist::{Cmd, Mark};
        let mut app = crate::app::App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        let picker = |app: &crate::app::App| menu(app, 0, M::ArpChord, 0.0, 0.0);
        let groups = picker(&app);
        let labels: Vec<_> = groups.items.iter().map(|item| item.label.as_ref()).collect();
        assert_eq!(labels, ["Held notes (sustain)", "Note alone", "Held notes (retrigger)", "Chords", "Scales", "Sequences"]);
        assert_eq!(groups.items[3].children[0].label, "Major");
        assert_eq!(groups.items[4].children[0].label, "Major scale");
        let item = &groups.items[5].children[0];
        assert_eq!(item.label, "Root Pulse");
        let &Cmd::Misc(row, target, value) = &item.cmd else { panic!("sequence choice is not actionable") };
        set(&mut app, row, target, value);
        assert_eq!(picker(&app).items[5].children[0].mark, Mark::Radio(true));
        crate::history_ui::undo(&mut app.state);
        assert_eq!(picker(&app).items[0].mark, Mark::Radio(true));
    }
}
