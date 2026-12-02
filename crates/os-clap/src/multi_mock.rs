// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! A test plugin built into the test binary: an instrument with no input, a main stereo output port and a second
//! stereo output port named "Snare", as a drum plugin has one per drum. It writes 0.25 to both sides of the main output
//! and 0.5 / -0.5 to the left / right of the second.

use std::ffi::{c_char, c_void, CStr};
use std::ptr;

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{clap_event_header, clap_event_midi, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI};
use clap_sys::ext::audio_ports::{clap_audio_port_info, clap_plugin_audio_ports, CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_MONO, CLAP_PORT_STEREO};
use clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use clap_sys::host::clap_host;
use clap_sys::id::CLAP_INVALID_ID;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{clap_process, clap_process_status, CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR};
use clap_sys::version::CLAP_VERSION;

pub const ID: &CStr = c"org.lemonstudio.test.multi";
pub const EFFECT_ID: &CStr = c"org.lemonstudio.test.multi-effect";
pub const AUX_ONLY_ID: &CStr = c"org.lemonstudio.test.aux-only";
pub const ERROR_ID: &CStr = c"org.lemonstudio.test.process-error";

struct Shared<T>(T);
// SAFETY: read-only tables of static strings.
unsafe impl<T> Sync for Shared<T> {}

static FEATURES: Shared<[*const c_char; 2]> = Shared([c"instrument".as_ptr(), ptr::null()]);

static DESC: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: ID.as_ptr(),
    name: c"Multi Test".as_ptr(),
    vendor: c"Lemon Studio".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"1.0.0".as_ptr(),
    description: c"".as_ptr(),
    features: FEATURES.0.as_ptr(),
});

static EFFECT_FEATURES: Shared<[*const c_char; 2]> = Shared([c"audio-effect".as_ptr(), ptr::null()]);
static EFFECT_DESC: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    id: EFFECT_ID.as_ptr(),
    name: c"Multi Effect Test".as_ptr(),
    features: EFFECT_FEATURES.0.as_ptr(),
    ..DESC.0
});

static AUX_ONLY_DESC: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    id: AUX_ONLY_ID.as_ptr(),
    name: c"Aux Only Test".as_ptr(),
    ..EFFECT_DESC.0
});

static ERROR_DESC: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    id: ERROR_ID.as_ptr(),
    name: c"Process Error Test".as_ptr(),
    ..EFFECT_DESC.0
});

unsafe extern "C" fn port_count(p: *const clap_plugin, is_input: bool) -> u32 {
    match (is_input, unsafe { (*p).desc }) {
        (false, _) => 2,
        (true, d) if std::ptr::eq(d, &EFFECT_DESC.0) || std::ptr::eq(d, &ERROR_DESC.0) => 4,
        (true, d) if std::ptr::eq(d, &AUX_ONLY_DESC.0) => 2,
        _ => 0,
    }
}

unsafe extern "C" fn port_get(p: *const clap_plugin, index: u32, is_input: bool, info: *mut clap_audio_port_info) -> bool {
    if index >= unsafe { port_count(p, is_input) } {
        return false;
    }
    let i = unsafe { &mut *info };
    i.id = index;
    i.name = [0; 256];
    let aux_only = is_input && std::ptr::eq(unsafe { (*p).desc }, &AUX_ONLY_DESC.0);
    let name: &[u8] = match (is_input, index) {
        (true, 0) if aux_only => b"External",
        (true, 1) if aux_only => b"Ambience",
        (_, 0) => b"Main",
        (true, 1) => b"Key",
        (true, 2) => b"Reserved",
        (true, _) => b"Room",
        _ => b"Snare",
    };
    for (d, &s) in i.name.iter_mut().zip(name) {
        *d = s as c_char;
    }
    i.flags = if index == 0 && !aux_only { CLAP_AUDIO_PORT_IS_MAIN } else { 0 };
    i.channel_count = match (is_input, index) { (true, 2) => 0, (true, 3) => 1, _ => 2 };
    i.port_type = match i.channel_count { 0 => ptr::null(), 1 => CLAP_PORT_MONO.as_ptr(), _ => CLAP_PORT_STEREO.as_ptr() };
    i.in_place_pair = CLAP_INVALID_ID;
    true
}

static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(port_count), get: Some(port_get) };

unsafe extern "C" fn yes(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn nothing(_: *const clap_plugin) {}

unsafe extern "C" fn destroy(p: *const clap_plugin) {
    drop(unsafe { Box::from_raw(p as *mut clap_plugin) });
}

unsafe extern "C" fn activate(_: *const clap_plugin, _rate: f64, _min: u32, _max: u32) -> bool {
    true
}

unsafe extern "C" fn process(plugin: *const clap_plugin, p: *const clap_process) -> clap_process_status {
    let p = unsafe { &*p };
    let n = p.frames_count as usize;
    let outs = unsafe { std::slice::from_raw_parts(p.audio_outputs, p.audio_outputs_count as usize) };
    for (k, b) in outs.iter().enumerate() {
        let chans = unsafe { std::slice::from_raw_parts(b.data32, b.channel_count as usize) };
        for (c, &ch) in chans.iter().enumerate() {
            let v = match (k, c) {
                (0, _) => 0.25,
                (_, 0) => 0.5,
                _ => -0.5,
            };
            let output = unsafe { std::slice::from_raw_parts_mut(ch, n) };
            if k == 0 && p.audio_inputs_count > 0 {
                let input = unsafe { std::slice::from_raw_parts(*(*p.audio_inputs).data32.add(c), n) };
                output.iter_mut().zip(input).for_each(|(dst, src)| *dst = 2.0 * src);
                if p.audio_inputs_count == 2 {
                    let second = unsafe { std::slice::from_raw_parts(*(*p.audio_inputs.add(1)).data32.add(c), n) };
                    output.iter_mut().zip(second).for_each(|(dst, src)| *dst += src);
                }
                // Each declared input reaches a different part of the output. The reserved bus has no channels.
                if p.audio_inputs_count == 4 {
                    let inputs = unsafe { std::slice::from_raw_parts(p.audio_inputs, 4) };
                    let key = unsafe { std::slice::from_raw_parts(*inputs[1].data32.add(c), n) };
                    let room = unsafe { std::slice::from_raw_parts(*inputs[3].data32, n) };
                    for ((dst, key), room) in output.iter_mut().zip(key).zip(room) {
                        *dst += key + 2.0 * room;
                    }
                }
            } else {
                output.fill(v);
            }
        }
    }
    if n == 17 && std::ptr::eq(unsafe { (*plugin).desc }, &ERROR_DESC.0) {
        let event = clap_event_midi {
            header: clap_event_header {
                size: std::mem::size_of::<clap_event_midi>() as u32,
                time: 0,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                type_: CLAP_EVENT_MIDI,
                flags: 0,
            },
            port_index: 0,
            data: [0xe0, 0, 32],
        };
        unsafe {
            if let Some(push) = (*p.out_events).try_push {
                push(p.out_events, &event.header);
            }
        }
        return CLAP_PROCESS_ERROR;
    }
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn get_extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_AUDIO_PORTS {
        &PORTS as *const clap_plugin_audio_ports as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    4
}

unsafe extern "C" fn descriptor(_: *const clap_plugin_factory, i: u32) -> *const clap_plugin_descriptor {
    match i {
        0 => &DESC.0,
        1 => &EFFECT_DESC.0,
        2 => &AUX_ONLY_DESC.0,
        3 => &ERROR_DESC.0,
        _ => ptr::null(),
    }
}

unsafe extern "C" fn create(_: *const clap_plugin_factory, _host: *const clap_host, id: *const c_char) -> *const clap_plugin {
    let desc = match unsafe { CStr::from_ptr(id) } {
        id if id == ID => &DESC.0,
        id if id == EFFECT_ID => &EFFECT_DESC.0,
        id if id == AUX_ONLY_ID => &AUX_ONLY_DESC.0,
        id if id == ERROR_ID => &ERROR_DESC.0,
        _ => return ptr::null(),
    };
    Box::into_raw(Box::new(clap_plugin {
        desc,
        plugin_data: ptr::null_mut(),
        init: Some(yes),
        destroy: Some(destroy),
        activate: Some(activate),
        deactivate: Some(nothing),
        start_processing: Some(yes),
        stop_processing: Some(nothing),
        reset: Some(nothing),
        process: Some(process),
        get_extension: Some(get_extension),
        on_main_thread: Some(nothing),
    }))
}

static FACTORY: clap_plugin_factory =
    clap_plugin_factory { get_plugin_count: Some(count), get_plugin_descriptor: Some(descriptor), create_plugin: Some(create) };

unsafe extern "C" fn init(_: *const c_char) -> bool {
    true
}

unsafe extern "C" fn deinit() {}

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        &FACTORY as *const clap_plugin_factory as *const c_void
    } else {
        ptr::null()
    }
}

pub static ENTRY: clap_plugin_entry = clap_plugin_entry { clap_version: CLAP_VERSION, init: Some(init), deinit: Some(deinit), get_factory: Some(get_factory) };
