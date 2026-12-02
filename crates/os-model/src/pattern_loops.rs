// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Pattern loop boundaries described by the public Channel Rack manual and the project's stored loop metadata.

use crate::{Note, Pattern, Project};

/// Whether a channel's pattern data is made of steps. Changing a step's pitch or offset does not turn it into a
/// piano-roll note.
pub fn step_channel(notes: &[Note], channel: u16) -> bool {
    notes.iter().filter(|n| n.channel == channel).all(|n| n.length == 0)
}

/// A row's loop duration in ticks. Step mode loops step rows at the next step. All mode loops any note row at
/// the next beat. Advanced mode follows the individually chosen unit. A stored step count or explicit off wins
/// over automatic boundaries for the affected row.
pub fn span(project: &Project, pattern: &Pattern, channel: u16) -> Option<u32> {
    let custom = pattern.loops.iter().find(|l| l.0 == channel).map(|l| l.1);
    let unit = match pattern.loop_mode? {
        3 => custom?,
        2 => Pattern::LOOP_BEAT,
        _ if step_channel(&pattern.notes, channel) => Pattern::LOOP_STEP,
        _ => return None,
    };
    let step = u32::from(project.ppq / 4).max(1);
    match custom {
        Some(0) => return None,
        Some(ticks) if ticks < Pattern::LOOP_BAR => return Some(ticks.saturating_mul(step)),
        _ => {}
    }
    let end = pattern.notes.iter().filter(|n| n.channel == channel && !n.muted())
        .map(|n| n.position.saturating_add(n.length.max(1))).max()?;
    match unit {
        Pattern::LOOP_STEP => Some(end.div_ceil(step).saturating_mul(step)),
        Pattern::LOOP_BAR => Some(project.pattern_bar_end(pattern.number, end)),
        Pattern::LOOP_BEAT => Some(beat_end(project, pattern.number, end)),
        _ => None,
    }
}

fn beat_end(project: &Project, pattern: u16, tick: u32) -> u32 {
    let grid = project.pattern_bars(pattern);
    let region = grid.partition_point(|r| r.0 < tick).saturating_sub(1);
    let (start, bar, (numerator, _)) = grid[region];
    let beat = (bar / u32::from(numerator.max(1))).max(1);
    let rounded = start.saturating_add((tick - start).div_ceil(beat).saturating_mul(beat));
    grid.get(region + 1).map_or(rounded, |next| rounded.min(next.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TimeMarker;

    #[test]
    fn default_step_and_all_loop_boundaries() {
        let mut p = Project { ppq: 96, ..Default::default() };
        let mut muted = Note::step(0, 240);
        muted.set_muted(true);
        let mut pat = Pattern {
            number: 1,
            notes: vec![Note { key: 64, ..Note::step(0, 48) }, muted, Note { length: 60, ..Note::step(1, 96) }],
            loop_mode: Some(1),
            ..Default::default()
        };
        assert_eq!([span(&p, &pat, 0), span(&p, &pat, 1)], [Some(72), None]);
        pat.loop_mode = Some(2);
        pat.loops.push((0, Pattern::LOOP_FOLLOW));
        assert_eq!([span(&p, &pat, 0), span(&p, &pat, 1)], [Some(96), Some(192)]);
        let sig = TimeMarker { kind: TimeMarker::SIGNATURE, numerator: 7, denominator: 8, ..TimeMarker::new(0, "7/8") };
        pat.markers.push(sig);
        p.patterns.push(pat);
        let pat = &p.patterns[0];
        assert_eq!([span(&p, pat, 0), span(&p, pat, 1)], [Some(96), Some(192)]);
        p.patterns[0].notes[2].position = 48;
        assert_eq!(span(&p, &p.patterns[0], 1), Some(144));
        p.patterns[0].loops = vec![(0, 0), (1, 7)];
        assert_eq!([span(&p, &p.patterns[0], 0), span(&p, &p.patterns[0], 1)], [None, Some(168)]);
    }
}
