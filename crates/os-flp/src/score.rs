// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Standalone Piano Roll note scores. The container and modern note records use the project codec.

use os_model::Note;

use crate::project::{COMPAT_VERSION, NOTE_LEN, decode_notes, encode_notes};
use crate::{Chunk, ChunkBody, Event, FlpFile, Header, Tag, Value};

// The standalone score format defined in PyFLP's public FileFormat enum.
const SCORE_FORMAT: i16 = 0x10;
const VERSION: u8 = 199;
const PATTERN: u8 = 65;
const NOTES: u8 = 224;
const LEGACY_NOTE_LEN: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct Score {
    pub ppq: u16,
    pub notes: Vec<Note>,
}

impl Score {
    pub fn decode(bytes: &[u8]) -> Result<Score, String> {
        let file = FlpFile::parse(bytes).map_err(|e| e.to_string())?;
        let header = file.header().ok_or("The score header is missing")?;
        let ppq = header.ppq().filter(|&p| p > 0).ok_or("The score has no valid timebase")?;
        let legacy = file.events().filter(|e| e.id == VERSION).filter_map(Event::data)
            .any(|v| v.starts_with(b"3.") || v.starts_with(b"4."));
        let format = header.format();
        if format != Some(SCORE_FORMAT) && !(legacy && format == Some(0)) {
            return Err("Expected a standalone FSC score".into());
        }
        let mut blocks = file.events().filter(|e| e.id == NOTES).filter_map(Event::data);
        let data = blocks.next().filter(|d| !d.is_empty()).ok_or("The score has no notes")?;
        if blocks.next().is_some() {
            return Err("A score must contain one note block".into());
        }
        let size = if legacy { LEGACY_NOTE_LEN } else { NOTE_LEN };
        if data.len() % size != 0 {
            return Err("The score contains an incomplete note record".into());
        }
        let notes = if legacy { data.chunks_exact(size).map(legacy_note).collect() } else { decode_notes(data) };
        Ok(Score { ppq, notes })
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        if self.ppq == 0 || self.notes.is_empty() {
            return Err("A score needs notes and a valid timebase".into());
        }
        let raw = [SCORE_FORMAT as u16, 1, self.ppq].into_iter().flat_map(u16::to_le_bytes).collect();
        let notes: Vec<_> = self.notes.iter().map(|n| Note { channel: 0, ..*n }).collect();
        let events = vec![
            Event::new(VERSION, Value::var(format!("{COMPAT_VERSION}\0").into_bytes())),
            Event::new(PATTERN, Value::U16(0)),
            Event::new(NOTES, Value::var(encode_notes(&notes))),
        ];
        FlpFile { chunks: vec![
            Chunk { tag: Tag::HEADER, body: ChunkBody::Header(Header { raw }) },
            Chunk { tag: Tag::DATA, body: ChunkBody::Events(events) },
        ], trailing: Vec::new() }.to_bytes().map_err(|e| e.to_string())
    }
}

fn legacy_note(row: &[u8]) -> Note {
    let tick = |offset| u32::from_le_bytes(row[offset..offset + 4].try_into().unwrap());
    let mut n = Note {
        length: tick(8), key: u16::from(row[12]), fine_pitch: row[13],
        flags: u16::from_le_bytes([row[4], row[5]]),
        pan: row[16], velocity: row[17], mod_x: row[18], mod_y: row[19],
        ..Note::step(0, tick(0))
    };
    n.set_colour((row[15] & 3) * 4);
    n
}
