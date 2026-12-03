// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::collections::HashSet;

use os_model::TimeMarker;
use serde::{Deserialize, Serialize};

pub(super) const LIMIT: usize = 4096;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub(super) struct Marker {
    #[serde(rename = "_slot")]
    slot: Option<usize>,
    time: f64,
    name: String,
    mode: u8,
    tsnum: u8,
    tsden: u8,
    scale_root: u8,
    scale_helper: String,
    selected: bool,
}

impl Marker {
    pub(super) fn snapshot(markers: &[TimeMarker]) -> Vec<Self> {
        markers.iter().enumerate().map(|(slot, m)| Self {
            slot: Some(slot), time: f64::from(m.position), name: m.name.clone(), mode: m.kind,
            tsnum: m.numerator, tsden: m.denominator, scale_root: m.root,
            scale_helper: if m.kind == TimeMarker::KEY {
                (0..12).rev().map(|bit| ((m.scale >> bit) & 1).to_string()).collect::<Vec<_>>().join(",")
            } else {
                String::new()
            },
            selected: false,
        }).collect()
    }

    pub(super) fn validate(markers: Vec<Self>, original: &[TimeMarker]) -> Result<Vec<TimeMarker>, String> {
        if markers.len() > LIMIT {
            return Err(format!("A script may return at most {LIMIT} markers"));
        }
        let wire = Self::snapshot(original);
        let mut used = HashSet::new();
        let mut result = markers.into_iter().enumerate().map(|(i, marker)| {
            let old = marker.slot.map(|slot| {
                original.get(slot).zip(wire.get(slot)).filter(|_| used.insert(slot))
                    .ok_or("unknown or repeated marker slot")
            }).transpose();
            old.and_then(|old| marker.into_marker(old)).map_err(|error| format!("Marker {}: {error}", i + 1))
        }).collect::<Result<Vec<_>, _>>()?;
        result.sort_by_key(|m| m.position);
        Ok(result)
    }

    fn into_marker(mut self, old: Option<(&TimeMarker, &Self)>) -> Result<TimeMarker, &'static str> {
        self.selected = false;
        if let Some((marker, wire)) = old && &self == wire {
            return Ok(marker.clone());
        }
        if !(0.0..=f64::from(0x00FF_FFFFu32)).contains(&self.time) {
            return Err("time must fit the 24-bit marker tick range");
        }
        if self.name.len() > 1024 || self.name.contains('\0') {
            return Err("name must fit 1024 UTF-8 bytes and contain no NUL");
        }
        let mut result = if let Some((marker, _)) = old.filter(|(m, _)| m.kind == self.mode) {
            marker.clone()
        } else {
            TimeMarker::new(0, "")
        };
        result.position = self.time.round() as u32;
        result.name = self.name;
        match self.mode {
            TimeMarker::PLAIN => {}
            TimeMarker::SIGNATURE if (1..=16).contains(&self.tsnum) && [2, 4, 8, 16].contains(&self.tsden) => {
                result.numerator = self.tsnum;
                result.denominator = self.tsden;
            }
            TimeMarker::SIGNATURE => return Err("unsupported time signature"),
            _ => {
                let Some((_, wire)) = old.filter(|(m, _)| m.kind == self.mode) else {
                    return Err("only plain and time-signature markers can be created");
                };
                if (self.tsnum, self.tsden, self.scale_root, self.scale_helper.as_str())
                    != (wire.tsnum, wire.tsden, wire.scale_root, wire.scale_helper.as_str()) {
                    return Err("this marker kind supports editing its time and name only");
                }
            }
        }
        result.kind = self.mode;
        Ok(result)
    }
}
