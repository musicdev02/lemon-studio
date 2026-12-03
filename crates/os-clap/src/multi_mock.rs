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
use clap_sys::events::{
    clap_event_header, clap_event_midi, clap_event_param_gesture, clap_event_param_value, clap_input_events, clap_output_events,
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END, CLAP_EVENT_PARAM_VALUE,
};
use clap_sys::ext::audio_ports::{clap_audio_port_info, clap_host_audio_ports, clap_plugin_audio_ports, CLAP_AUDIO_PORT_IS_MAIN,
    CLAP_AUDIO_PORTS_RESCAN_LIST, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_MONO, CLAP_PORT_STEREO};
use clap_sys::ext::gui::{clap_plugin_gui, clap_window, CLAP_EXT_GUI};
use clap_sys::ext::params::{clap_host_params, clap_param_info, clap_plugin_params, CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE};
use clap_sys::ext::render::{clap_plugin_render, CLAP_EXT_RENDER, CLAP_RENDER_OFFLINE, CLAP_RENDER_REALTIME};
use clap_sys::ext::state::{clap_plugin_state, CLAP_EXT_STATE};
use clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use clap_sys::host::clap_host;
use clap_sys::id::CLAP_INVALID_ID;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{clap_process, clap_process_status, CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

pub const ID: &CStr = c"org.lemonstudio.test.multi";
pub const EFFECT_ID: &CStr = c"org.lemonstudio.test.multi-effect";
pub const AUX_ONLY_ID: &CStr = c"org.lemonstudio.test.aux-only";
pub const ERROR_ID: &CStr = c"org.lemonstudio.test.process-error";
pub const LAYOUT_ID: &CStr = c"org.lemonstudio.test.dynamic-layout";
pub const AUX_OUTPUT_ONLY_ID: &CStr = c"org.lemonstudio.test.auxiliary-outputs-only";
pub const RENDER_ID: &CStr = c"org.lemonstudio.test.render-transition";
pub const GAIN: u32 = 7;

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

static LAYOUT_DESC: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    id: LAYOUT_ID.as_ptr(),
    name: c"Dynamic Layout Test".as_ptr(),
    ..EFFECT_DESC.0
});

static AUX_OUTPUT_ONLY_DESC: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    id: AUX_OUTPUT_ONLY_ID.as_ptr(),
    name: c"Auxiliary Outputs Test".as_ptr(),
    ..EFFECT_DESC.0
});

static RENDER_DESC: Shared<clap_plugin_descriptor> = Shared(clap_plugin_descriptor {
    id: RENDER_ID.as_ptr(),
    name: c"Render Transition Test".as_ptr(),
    ..EFFECT_DESC.0
});

unsafe extern "C" fn port_count(p: *const clap_plugin, is_input: bool) -> u32 {
    match (is_input, unsafe { (*p).desc }) {
        (false, d) if ptr::eq(d, &LAYOUT_DESC.0) => 1 + u32::from(unsafe { gain_state(p) }.extra_output),
        (false, _) => 2,
        (true, d) if ptr::eq(d, &LAYOUT_DESC.0) || ptr::eq(d, &AUX_OUTPUT_ONLY_DESC.0) || ptr::eq(d, &RENDER_DESC.0) => 1,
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
    let aux_outputs_only = !is_input && ptr::eq(unsafe { (*p).desc }, &AUX_OUTPUT_ONLY_DESC.0);
    let name: &[u8] = match (is_input, index) {
        (true, 0) if aux_only => b"External",
        (true, 1) if aux_only => b"Ambience",
        (false, 0) if aux_outputs_only => b"Send",
        (false, 1) if aux_outputs_only => b"Cue",
        (_, 0) => b"Main",
        (true, 1) => b"Key",
        (true, 2) => b"Reserved",
        (true, _) => b"Room",
        _ => b"Snare",
    };
    for (d, &s) in i.name.iter_mut().zip(name) {
        *d = s as c_char;
    }
    i.flags = if index == 0 && !aux_only && !aux_outputs_only { CLAP_AUDIO_PORT_IS_MAIN } else { 0 };
    i.channel_count = match (is_input, index) {
        (true, 2) => 0,
        (true, 3) => 1,
        (false, 1) if aux_outputs_only => 1,
        _ => 2,
    };
    i.port_type = match i.channel_count { 0 => ptr::null(), 1 => CLAP_PORT_MONO.as_ptr(), _ => CLAP_PORT_STEREO.as_ptr() };
    i.in_place_pair = CLAP_INVALID_ID;
    true
}

static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(port_count), get: Some(port_get) };

struct GainState {
    value: f64,
    pending_editor: Option<f64>,
    host: *const clap_host,
    can_change_layout: bool,
    extra_output: bool,
    active: bool,
    offline: bool,
}

unsafe fn gain_state<'a>(plugin: *const clap_plugin) -> &'a mut GainState {
    // SAFETY: the caller is handling a gain fixture, whose serialized callbacks own this allocation.
    unsafe { &mut *(*plugin).plugin_data.cast::<GainState>() }
}

unsafe fn gain<'a>(plugin: *const clap_plugin) -> &'a mut f64 {
    &mut unsafe { gain_state(plugin) }.value
}

unsafe fn apply_gain(plugin: *const clap_plugin, input: *const clap_input_events) {
    unsafe {
        for index in 0..(*input).size.unwrap()(input) {
            let header = &*(*input).get.unwrap()(input, index);
            if header.space_id == CLAP_CORE_EVENT_SPACE_ID && header.type_ == CLAP_EVENT_PARAM_VALUE {
                let event = &*std::ptr::from_ref(header).cast::<clap_event_param_value>();
                if event.param_id == GAIN {
                    let state = gain_state(plugin);
                    state.value = event.value;
                    if state.active && state.can_change_layout && (state.value < 1.0) != state.extra_output {
                        ((*state.host).request_restart.unwrap())(state.host);
                    } else if !state.active {
                        update_layout(state);
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn param_count(_: *const clap_plugin) -> u32 { 1 }

unsafe extern "C" fn param_info(_: *const clap_plugin, index: u32, info: *mut clap_param_info) -> bool {
    if index != 0 { return false; }
    let info = unsafe { &mut *info };
    info.id = GAIN;
    info.flags = CLAP_PARAM_IS_AUTOMATABLE;
    info.name[..4].copy_from_slice(&[b'G' as c_char, b'a' as c_char, b'i' as c_char, b'n' as c_char]);
    info.min_value = 0.0;
    info.max_value = 2.0;
    info.default_value = 2.0;
    true
}

unsafe extern "C" fn param_value(plugin: *const clap_plugin, id: u32, value: *mut f64) -> bool {
    if id != GAIN { return false; }
    unsafe { *value = *gain(plugin) };
    true
}

unsafe extern "C" fn param_flush(plugin: *const clap_plugin, input: *const clap_input_events, output: *const clap_output_events) {
    unsafe { apply_gain(plugin, input) };
    let state = unsafe { gain_state(plugin) };
    let Some(value) = state.pending_editor.take() else { return };
    state.value = value;
    let header = |size, type_| clap_event_header { size, time: 0, space_id: CLAP_CORE_EVENT_SPACE_ID, type_, flags: 0 };
    let gesture = |type_| clap_event_param_gesture { header: header(std::mem::size_of::<clap_event_param_gesture>() as u32, type_), param_id: GAIN };
    let value = clap_event_param_value {
        header: header(std::mem::size_of::<clap_event_param_value>() as u32, CLAP_EVENT_PARAM_VALUE),
        param_id: GAIN, cookie: ptr::null_mut(), note_id: -1, port_index: -1, channel: -1, key: -1, value,
    };
    let push = unsafe { (*output).try_push.unwrap() };
    unsafe {
        push(output, &gesture(CLAP_EVENT_PARAM_GESTURE_BEGIN).header);
        push(output, &value.header);
        push(output, &gesture(CLAP_EVENT_PARAM_GESTURE_END).header);
    }
}

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(param_count), get_info: Some(param_info), get_value: Some(param_value),
    value_to_text: None, text_to_value: None, flush: Some(param_flush),
};

unsafe extern "C" fn save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    // The linked host path expects the length-prefixed JSON used by Lemon's linked plugins.
    let value = unsafe { gain(plugin) }.to_string();
    let len = (value.len() as u64).to_le_bytes();
    let write = unsafe { (*stream).write.unwrap() };
    unsafe {
        write(stream, len.as_ptr().cast(), 8) == 8
            && write(stream, value.as_ptr().cast(), value.len() as u64) == value.len() as i64
    }
}

unsafe extern "C" fn load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    let read = unsafe { (*stream).read.unwrap() };
    let mut len = [0; 8];
    if unsafe { read(stream, len.as_mut_ptr().cast(), 8) } != 8 {
        return false;
    }
    let len = u64::from_le_bytes(len);
    let mut text = [0; 32];
    if len > text.len() as u64 || unsafe { read(stream, text.as_mut_ptr().cast(), len) } != len as i64 {
        return false;
    }
    let Some(value) = std::str::from_utf8(&text[..len as usize]).ok().and_then(|s| s.parse().ok()) else { return false; };
    unsafe { *gain(plugin) = value };
    true
}

static STATE: clap_plugin_state = clap_plugin_state { save: Some(save), load: Some(load) };

unsafe extern "C" fn set_render_mode(plugin: *const clap_plugin, mode: i32) -> bool {
    if mode != CLAP_RENDER_REALTIME && mode != CLAP_RENDER_OFFLINE {
        return false;
    }
    unsafe { gain_state(plugin) }.offline = mode == CLAP_RENDER_OFFLINE;
    true
}

static RENDER: clap_plugin_render = clap_plugin_render {
    has_hard_realtime_requirement: None,
    set: Some(set_render_mode),
};

unsafe fn editor_edit(plugin: *const clap_plugin, value: f64) -> bool {
    let state = unsafe { gain_state(plugin) };
    state.pending_editor = Some(value);
    let host = state.host;
    let params = unsafe { (*host).get_extension.unwrap()(host, CLAP_EXT_PARAMS.as_ptr()) }.cast::<clap_host_params>();
    unsafe { (*params).request_flush.unwrap()(host) };
    true
}

unsafe extern "C" fn gui_show(plugin: *const clap_plugin) -> bool {
    unsafe { editor_edit(plugin, 1.5) }
}

unsafe extern "C" fn gui_hide(plugin: *const clap_plugin) -> bool {
    unsafe { editor_edit(plugin, 0.5) }
}

unsafe extern "C" fn gui_supported(_: *const clap_plugin, _: *const c_char, floating: bool) -> bool { !floating }
unsafe extern "C" fn gui_parent(_: *const clap_plugin, _: *const clap_window) -> bool { true }
unsafe extern "C" fn gui_size(_: *const clap_plugin, w: *mut u32, h: *mut u32) -> bool {
    unsafe { *w = 200; *h = 100; }
    true
}

static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(gui_supported), get_preferred_api: None, create: Some(gui_supported), destroy: Some(nothing),
    set_scale: None, get_size: Some(gui_size), can_resize: None, get_resize_hints: None, adjust_size: None, set_size: None,
    set_parent: Some(gui_parent), set_transient: None, suggest_title: None, show: Some(gui_show), hide: Some(gui_hide),
};

unsafe extern "C" fn yes(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn nothing(_: *const clap_plugin) {}

unsafe fn host_ports(host: *const clap_host) -> Option<&'static clap_host_audio_ports> {
    let ext = unsafe { (*host).get_extension.unwrap()(host, CLAP_EXT_AUDIO_PORTS.as_ptr()) };
    unsafe { ext.cast::<clap_host_audio_ports>().as_ref() }
}

unsafe extern "C" fn init_layout(p: *const clap_plugin) -> bool {
    let state = unsafe { gain_state(p) };
    state.can_change_layout = unsafe { host_ports(state.host) }
        .and_then(|ext| ext.is_rescan_flag_supported)
        .is_some_and(|supports| unsafe { supports(state.host, CLAP_AUDIO_PORTS_RESCAN_LIST) });
    true
}

unsafe extern "C" fn deactivate_layout(p: *const clap_plugin) {
    let state = unsafe { gain_state(p) };
    state.active = false;
    update_layout(state);
}

fn update_layout(state: &mut GainState) {
    let extra = state.value < 1.0;
    if state.can_change_layout && state.extra_output != extra {
        state.extra_output = extra;
        let rescan = unsafe { host_ports(state.host) }.and_then(|ext| ext.rescan).unwrap();
        unsafe { rescan(state.host, CLAP_AUDIO_PORTS_RESCAN_LIST) };
    }
}

unsafe extern "C" fn destroy(p: *const clap_plugin) {
    let plugin = unsafe { Box::from_raw(p as *mut clap_plugin) };
    if !plugin.plugin_data.is_null() {
        drop(unsafe { Box::from_raw(plugin.plugin_data.cast::<GainState>()) });
    }
}

unsafe extern "C" fn activate(p: *const clap_plugin, rate: f64, _min: u32, _max: u32) -> bool {
    if ptr::eq(unsafe { (*p).desc }, &LAYOUT_DESC.0) {
        unsafe { gain_state(p) }.active = true;
    }
    if ptr::eq(unsafe { (*p).desc }, &RENDER_DESC.0) {
        let offline = unsafe { gain_state(p) }.offline;
        return !((offline && rate == 48_000.0) || (!offline && rate == 44_100.0));
    }
    true
}

unsafe extern "C" fn process(plugin: *const clap_plugin, p: *const clap_process) -> clap_process_status {
    let p = unsafe { &*p };
    let n = p.frames_count as usize;
    let has_gain = !unsafe { (*plugin).plugin_data }.is_null();
    let rejects = ptr::eq(unsafe { (*plugin).desc }, &ERROR_DESC.0) && n == 17;
    let multiplier = if has_gain {
        if !rejects {
            unsafe { param_flush(plugin, p.in_events, p.out_events) };
        }
        let state = unsafe { gain_state(plugin) };
        state.value as f32 * if state.offline { 0.25 } else { 1.0 }
    } else {
        2.0
    };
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
                output.iter_mut().zip(input).for_each(|(dst, src)| *dst = multiplier * src);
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
    if rejects {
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

unsafe extern "C" fn get_extension(plugin: *const clap_plugin, id: *const c_char) -> *const c_void {
    let has_gain = !unsafe { (*plugin).plugin_data }.is_null();
    match unsafe { CStr::from_ptr(id) } {
        name if name == CLAP_EXT_AUDIO_PORTS => std::ptr::from_ref(&PORTS).cast(),
        name if has_gain && name == CLAP_EXT_PARAMS => std::ptr::from_ref(&PARAMS).cast(),
        name if has_gain && name == CLAP_EXT_STATE => std::ptr::from_ref(&STATE).cast(),
        name if has_gain && name == CLAP_EXT_GUI => std::ptr::from_ref(&GUI).cast(),
        name if name == CLAP_EXT_RENDER && ptr::eq(unsafe { (*plugin).desc }, &RENDER_DESC.0) => std::ptr::from_ref(&RENDER).cast(),
        _ => ptr::null(),
    }
}

unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    7
}

unsafe extern "C" fn descriptor(_: *const clap_plugin_factory, i: u32) -> *const clap_plugin_descriptor {
    match i {
        0 => &DESC.0,
        1 => &EFFECT_DESC.0,
        2 => &AUX_ONLY_DESC.0,
        3 => &ERROR_DESC.0,
        4 => &LAYOUT_DESC.0,
        5 => &AUX_OUTPUT_ONLY_DESC.0,
        6 => &RENDER_DESC.0,
        _ => ptr::null(),
    }
}

unsafe extern "C" fn create(_: *const clap_plugin_factory, host: *const clap_host, id: *const c_char) -> *const clap_plugin {
    let desc = match unsafe { CStr::from_ptr(id) } {
        id if id == ID => &DESC.0,
        id if id == EFFECT_ID => &EFFECT_DESC.0,
        id if id == AUX_ONLY_ID => &AUX_ONLY_DESC.0,
        id if id == ERROR_ID => &ERROR_DESC.0,
        id if id == LAYOUT_ID => &LAYOUT_DESC.0,
        id if id == AUX_OUTPUT_ONLY_ID => &AUX_OUTPUT_ONLY_DESC.0,
        id if id == RENDER_ID => &RENDER_DESC.0,
        _ => return ptr::null(),
    };
    let dynamic_layout = ptr::eq(desc, &LAYOUT_DESC.0);
    Box::into_raw(Box::new(clap_plugin {
        desc,
        plugin_data: if ptr::eq(desc, &ERROR_DESC.0) || dynamic_layout || ptr::eq(desc, &RENDER_DESC.0) {
            Box::into_raw(Box::new(GainState {
                value: 2.0, pending_editor: None, host, can_change_layout: false, extra_output: false, active: false, offline: false,
            })).cast()
        } else {
            ptr::null_mut()
        },
        init: Some(if dynamic_layout { init_layout } else { yes }),
        destroy: Some(destroy),
        activate: Some(activate),
        deactivate: Some(if dynamic_layout { deactivate_layout } else { nothing }),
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
