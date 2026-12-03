// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Independent CLAP fixture for the App Container route test. Build this file as an edition 2024 cdylib with
//! `rustc --extern clap_sys=/path/to/libclap_sys.rlib` and set `OS_CLAP_EVENT_PORT_FIXTURE` to the resulting .clap.
//! Also build with `--cfg event_port_reordered` and `--cfg event_port_replaced` and point
//! `OS_CLAP_EVENT_PORT_REORDERED` and `OS_CLAP_EVENT_PORT_REPLACED` at those revisions to test saved bindings.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use clap_sys::{
    audio_buffer::clap_audio_buffer,
    entry::clap_plugin_entry,
    events::{
        CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON, clap_event_header,
        clap_event_midi, clap_event_note,
    },
    ext::{
        audio_ports::{
            CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_STEREO, clap_audio_port_info,
            clap_plugin_audio_ports,
        },
        note_ports::{
            CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, clap_note_port_info,
            clap_plugin_note_ports,
        },
    },
    factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory},
    host::clap_host,
    id::CLAP_INVALID_ID,
    plugin::{clap_plugin, clap_plugin_descriptor},
    process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status},
    version::CLAP_VERSION,
};

struct Shared<T>(T);
// SAFETY: this wraps the fixture's static descriptor and feature string pointers.
unsafe impl<T> Sync for Shared<T> {}

static FEATURES: Shared<[*const c_char; 2]> = Shared([c"instrument".as_ptr(), ptr::null()]);
static DESCRIPTOR: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: c"org.lemonstudio.test.event-outputs".as_ptr(),
    name: c"Event Output Fixture".as_ptr(),
    vendor: c"Lemon Studio".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"1".as_ptr(),
    description: c"Named event outputs".as_ptr(),
    features: FEATURES.0.as_ptr(),
});

fn name(dest: &mut [c_char], value: &CStr) {
    for (d, &c) in dest.iter_mut().zip(value.to_bytes_with_nul()) {
        *d = c as c_char;
    }
}

unsafe extern "C" fn note_count(_: *const clap_plugin, input: bool) -> u32 {
    if input { 1 } else { 2 }
}
const REORDERED: bool = cfg!(event_port_reordered);
const ODD_ID: u32 = if cfg!(event_port_replaced) { 97 } else { 41 };

unsafe extern "C" fn note_get(_: *const clap_plugin, index: u32, input: bool, info: *mut clap_note_port_info) -> bool {
    let (id, label) = match (input, index) {
        (true, 0) => (4, c"Input"),
        (false, 0 | 1) if (index == 0) == REORDERED => (ODD_ID, c"Odd channels"),
        (false, 0 | 1) => (83, c"Even channels"),
        _ => return false,
    };
    unsafe {
        (*info).id = id;
        (*info).supported_dialects = CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI;
        (*info).preferred_dialect = CLAP_NOTE_DIALECT_CLAP;
        name(&mut (*info).name, label);
    }
    true
}
static NOTES: clap_plugin_note_ports = clap_plugin_note_ports { count: Some(note_count), get: Some(note_get) };

unsafe extern "C" fn audio_count(_: *const clap_plugin, input: bool) -> u32 {
    u32::from(!input)
}
unsafe extern "C" fn audio_get(
    _: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if input || index != 0 {
        return false;
    }
    unsafe {
        (*info).id = 0;
        (*info).channel_count = 2;
        (*info).flags = CLAP_AUDIO_PORT_IS_MAIN;
        (*info).port_type = CLAP_PORT_STEREO.as_ptr();
        (*info).in_place_pair = CLAP_INVALID_ID;
        name(&mut (*info).name, c"Stereo output");
    }
    true
}
static AUDIO: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(audio_count), get: Some(audio_get) };

unsafe extern "C" fn extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    match unsafe { CStr::from_ptr(id) } {
        id if id == CLAP_EXT_NOTE_PORTS => (&NOTES as *const clap_plugin_note_ports).cast(),
        id if id == CLAP_EXT_AUDIO_PORTS => (&AUDIO as *const clap_plugin_audio_ports).cast(),
        _ => ptr::null(),
    }
}

#[derive(Default)]
struct State {
    voices: Vec<(i32, i16)>,
}

unsafe fn state<'a>(plugin: *const clap_plugin) -> &'a mut State {
    unsafe { &mut *(*plugin).plugin_data.cast::<State>() }
}

unsafe extern "C" fn process(plugin: *const clap_plugin, process: *const clap_process) -> clap_process_status {
    unsafe {
        let p = &*process;
        let input = &*p.in_events;
        let out = &*p.out_events;
        let state = state(plugin);
        let audio: &clap_audio_buffer = &*p.audio_outputs;
        let mut index = 0;
        for frame in 0..p.frames_count {
            while index < input.size.unwrap()(input) {
                let header = &*input.get.unwrap()(input, index);
                if header.time > frame {
                    break;
                }
                index += 1;
                match header.type_ {
                    CLAP_EVENT_MIDI => {
                        let mut midi = *(header as *const clap_event_header).cast::<clap_event_midi>();
                        let channel = midi.data[0] & 15;
                        midi.port_index = u16::from(channel & 1) ^ u16::from(REORDERED);
                        if midi.data[0] & 0xf0 == 0xb0 && midi.data[1] == 17 {
                            let note = clap_event_note {
                                header: clap_event_header {
                                    size: std::mem::size_of::<clap_event_note>() as u32,
                                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                                    type_: CLAP_EVENT_NOTE_ON,
                                    time: header.time,
                                    flags: 0,
                                },
                                note_id: 69,
                                channel: i16::from(channel),
                                key: i16::from(midi.data[2]),
                                port_index: midi.port_index as i16,
                                velocity: 1.0,
                            };
                            out.try_push.unwrap()(out, &note.header);
                        } else {
                            out.try_push.unwrap()(out, &midi.header);
                        }
                    }
                    CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF => {
                        let note = &*(header as *const clap_event_header).cast::<clap_event_note>();
                        if header.type_ == CLAP_EVENT_NOTE_ON {
                            state.voices.push((note.note_id, note.key));
                        } else {
                            state.voices.retain(|&(id, _)| id != note.note_id);
                        }
                    }
                    _ => {}
                }
            }
            // Easy to distinguish exact note/key/scheduling errors in the audio.
            let value = state.voices.iter().map(|&(_, key)| f32::from(key) / 128.0).sum::<f32>();
            for channel in 0..audio.channel_count as usize {
                *(*audio.data32.add(channel)).add(frame as usize) = value;
            }
        }
    }
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn init(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    true
}
unsafe extern "C" fn noop(_: *const clap_plugin) {}
unsafe extern "C" fn reset(plugin: *const clap_plugin) {
    unsafe { state(plugin).voices.clear() };
}
unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    unsafe {
        drop(Box::from_raw((*plugin).plugin_data.cast::<State>()));
        drop(Box::from_raw(plugin.cast_mut()));
    }
}
unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    _: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    if unsafe { CStr::from_ptr(id) } != c"org.lemonstudio.test.event-outputs" {
        return ptr::null();
    }
    Box::into_raw(Box::new(clap_plugin {
        desc: &DESCRIPTOR.0,
        plugin_data: Box::into_raw(Box::new(State::default())).cast(),
        init: Some(init),
        destroy: Some(destroy),
        activate: Some(activate),
        deactivate: Some(noop),
        start_processing: Some(init),
        stop_processing: Some(noop),
        reset: Some(reset),
        process: Some(process),
        get_extension: Some(extension),
        on_main_thread: None,
    }))
}
unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    1
}
unsafe extern "C" fn descriptor(_: *const clap_plugin_factory, index: u32) -> *const clap_plugin_descriptor {
    if index == 0 { &DESCRIPTOR.0 } else { ptr::null() }
}
static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(count),
    get_plugin_descriptor: Some(descriptor),
    create_plugin: Some(create),
};
unsafe extern "C" fn factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        (&FACTORY as *const clap_plugin_factory).cast()
    } else {
        ptr::null()
    }
}
unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}
unsafe extern "C" fn entry_deinit() {}

#[unsafe(no_mangle)]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(factory),
};
