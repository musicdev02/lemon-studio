// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_flp::{FlpFile, Value, lemon, project};

// A file header with two extra bytes, an unknown chunk before the event stream, and trailing bytes.
fn fixture(events: &[u8]) -> Vec<u8> {
    let mut bytes = b"FLhd\x08\0\0\0\0\0\x01\0\x60\0\xaa\xbbXtra\x03\0\0\0\x11\x00\x22FLdt".to_vec();
    bytes.extend_from_slice(&(events.len() as u32).to_le_bytes());
    bytes.extend_from_slice(events);
    bytes.extend_from_slice(b"\x01\x23\x45");
    bytes
}

#[test]
fn legacy_import_dots_and_names_survive_a_lemon_save() {
    let bytes = fixture(&[
        199, 5, b'1', b'1', b'.', b'0', 0,
        64, 0, 0, 22, 3, 192, 5, b'C', b'a', b'f', 0xe9, 0,
        255, 0x82, 0, 0xaa, 0xbb,
        65, 1, 0, 91, 4, 1, 72, 4, 80,
        233, 0,
    ]);
    let mut file = FlpFile::parse(&bytes).unwrap();
    assert_eq!(file.to_bytes().unwrap(), bytes);
    let original = file.clone();
    assert!(project::upgrade(&mut file).unwrap());
    assert!(!project::upgrade(&mut file).unwrap());
    let mut p = project::load(&file).unwrap();
    assert_eq!(p.channels[0].name.as_deref(), Some("Café"));
    assert_eq!(p.channels[0].mixer_track, 3);
    assert_eq!((p.patterns[0].notes[0].position, p.patterns[0].notes[0].velocity), (96, 80));
    p.channels[0].name = Some("Δ bass".into());
    project::apply(&p, &mut file).unwrap();
    lemon::to_lemon(&mut file, &[lemon::saved_by("Lemon Studio test")]).unwrap();
    let back = FlpFile::parse(&file.to_bytes().unwrap()).unwrap();
    assert_eq!(project::load(&back).unwrap().channels[0].name.as_deref(), Some("Δ bass"));
    assert_eq!(project::load(&back).unwrap().patterns, p.patterns);
    assert_eq!(back.header(), original.header());
    assert_eq!(back.chunks[2], original.chunks[1]);
    assert_eq!(back.trailing, original.trailing);
    assert_eq!(
        back.events().find(|e| e.id == 255).unwrap().value,
        Value::Var { data: vec![0xaa, 0xbb], prefix: Some(vec![0x82, 0]) }
    );
}

#[test]
fn current_project_inserts_missing_layout_and_tempo_without_rebuilding() {
    let bytes = fixture(&[
        199, 5, b'2', b'6', b'.', b'0', 0,
        64, 0, 0, 51, 0,
        255, 0x82, 0, 0xca, 0xfe,
    ]);
    let mut file = FlpFile::parse(&bytes).unwrap();
    let original = file.clone();
    let mut p = project::load(&file).unwrap();
    project::apply(&p, &mut file).unwrap();
    assert_eq!(file.to_bytes().unwrap(), bytes);

    p.tempo = Some(147.75);
    p.arrangements.push(project::default_arrangement());
    p.mixer.push(os_model::MixerTrack::new(0));
    project::complete_layout(&p, &mut file).unwrap();
    project::apply(&p, &mut file).unwrap();
    let back = FlpFile::parse(&file.to_bytes().unwrap()).unwrap();
    let loaded = project::load(&back).unwrap();
    assert_eq!(loaded.tempo, p.tempo);
    assert_eq!(loaded.arrangements[0].tracks.len(), 500);
    assert_eq!(loaded.mixer.len(), 1);
    assert_eq!(back.chunks[..2], original.chunks[..2]);
    assert_eq!(back.trailing, original.trailing);
    assert_eq!(
        back.events().find(|e| e.id == 255),
        original.events().find(|e| e.id == 255),
    );
}

#[test]
fn malformed_legacy_playlist_is_rejected_without_mutating_the_source() {
    for record in [[238, 1, 0], [233, 1, 0]] {
        let mut events = vec![199, 5, b'1', b'2', b'.', b'3', 0, 64, 0, 0, 233, 0];
        events.extend_from_slice(&record);
        let bytes = fixture(&events);
        let mut file = FlpFile::parse(&bytes).unwrap();
        assert!(project::upgrade(&mut file).unwrap_err().to_string().contains("legacy playlist"));
        assert_eq!(file.to_bytes().unwrap(), bytes);
        assert!(project::load(&file).is_err());
    }
}

#[test]
fn legacy_mixer_parameters_before_the_last_track_are_rejected() {
    let bytes = fixture(&[
        199, 5, b'1', b'1', b'.', b'0', 0,
        64, 0, 0, 233, 0, 225, 0, 236, 0,
    ]);
    let mut file = FlpFile::parse(&bytes).unwrap();
    assert!(project::upgrade(&mut file).unwrap_err().to_string().contains("legacy mixer"));
    assert_eq!(file.to_bytes().unwrap(), bytes);
}

#[test]
fn clip_record_ids_reuse_free_space_after_the_largest_id() {
    use os_model::{Clip, ClipSource, Project};
    let mut arrangement = project::default_arrangement();
    let clip = |position| Clip::new(position, 96, 1, ClipSource::Pattern(1));
    arrangement.clips.extend([clip(0), clip(96), clip(192), clip(288)]);
    arrangement.clips[0].set_id(u32::MAX);
    arrangement.clips[2].set_id(1);
    arrangement.clips[3].set_id(u32::MAX);
    let file = project::create(&Project { arrangements: vec![arrangement], ppq: 96, ..Project::default() }).unwrap();
    let loaded = project::load(&file).unwrap();
    assert_eq!(loaded.arrangements[0].clips.iter().map(Clip::id).collect::<Vec<_>>(), [u32::MAX, 2, 1, 3]);
}

#[test]
fn ambiguous_containers_can_be_inspected_but_cannot_be_opened_as_projects() {
    let mut file = FlpFile::parse(b"FLhd\x04\0\0\0\0\0\0\0FLdt\0\0\0\0").unwrap();
    assert!(project::load(&file).unwrap_err().to_string().contains("shorter"));

    file = FlpFile::parse(b"FLhd\x06\0\0\0\0\0\0\0\0\0FLdt\0\0\0\0").unwrap();
    assert!(project::load(&file).unwrap_err().to_string().contains("zero"));

    let bytes = b"FLhd\x06\0\0\0\0\0\0\0\x60\0FLdt\0\0\0\0FLdt\0\0\0\0";
    file = FlpFile::parse(bytes).unwrap();
    assert!(project::load(&file).unwrap_err().to_string().contains("multiple FLdt"));
    assert_eq!(file.to_bytes().unwrap(), bytes);
}
