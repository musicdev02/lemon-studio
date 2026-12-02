// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The host-side COM objects a VST3 plug-in talks to: host application (and the messages / attribute lists it creates
//! for the plug-in), component handler, plug frame, memory stream, event list and parameter changes.
//!
//! Each object implements one interface (its first vtable), so a pointer to the object is that interface's pointer.
//! The context menus the component handler makes are in `context_menu`.
// spec: plugins/vst3-hosting.md (§4 setup, §5 processing, §6 editor, §7 parameters, §8 state, §9 context menus)
// The binding's COM macros end statements with `;` inside expressions.
#![allow(semicolon_in_expressions_from_non_local_macros)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::ffi::CStr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use vst3_sys as vst3_com;
use vst3_sys::base::{kInvalidArgument, kNoInterface, kResultFalse, kResultOk, tresult, FIDString, IBStream, IUnknown};
use vst3_sys::gui::{IPlugFrame, IPlugView, ViewRect};
#[cfg(target_os = "linux")]
use vst3_sys::gui::linux::{FileDescriptor, IEventHandler, IRunLoop, ITimerHandler, TimerInterval};
use vst3_sys::utils::{SharedVstPtr, StaticVstPtr};
use vst3_sys::vst::{
    Event, IAttributeList, IComponentHandler, IEventList, IHostApplication, IMessage, IParamValueQueue, IParameterChanges,
};
use vst3_sys::{c_void, ComInterface, IID, VST3};
#[cfg(target_os = "linux")]
use vst3_sys::VstPtr;

use crate::context_menu::IComponentHandler3;

/// One reference to a host object we created: released when dropped.
pub struct Com<T: IUnknown> {
    ptr: *mut T,
}

impl<T: IUnknown> Com<T> {
    /// Takes the object `allocate` returned (reference count 1).
    pub fn new(b: Box<T>) -> Com<T> {
        Com { ptr: Box::into_raw(b) }
    }

    pub fn get(&self) -> &T {
        // SAFETY: we hold a reference, so the object lives.
        unsafe { &*self.ptr }
    }

    /// The object as a pointer to its (first) interface.
    pub fn raw(&self) -> *mut c_void {
        self.ptr as *mut c_void
    }

    /// The object as interface `I` for a method parameter (shared: the callee adds its own reference).
    pub fn shared<I: ComInterface + ?Sized>(&self) -> SharedVstPtr<I> {
        // SAFETY: `SharedVstPtr` is a transparent wrapper of the interface pointer; our objects implement their one
        // interface first.
        unsafe { std::mem::transmute_copy::<*mut c_void, SharedVstPtr<I>>(&self.raw()) }
    }

    /// The object as interface `I` for a struct field (no reference handed over).
    pub fn static_ptr<I: ComInterface + ?Sized>(&self) -> StaticVstPtr<I> {
        // SAFETY: as `shared`.
        unsafe { std::mem::transmute_copy::<*mut c_void, StaticVstPtr<I>>(&self.raw()) }
    }
}

impl<T: IUnknown> Drop for Com<T> {
    fn drop(&mut self) {
        unsafe { (*self.ptr).release() };
    }
}

/// A null interface parameter.
pub fn null_shared<I: ComInterface + ?Sized>() -> SharedVstPtr<I> {
    // SAFETY: a transparent wrapper of a (here null) pointer.
    unsafe { std::mem::transmute_copy::<*mut c_void, SharedVstPtr<I>>(&std::ptr::null_mut()) }
}

/// A null interface field.
pub fn null_static<I: ComInterface + ?Sized>() -> StaticVstPtr<I> {
    // SAFETY: as `null_shared`.
    unsafe { std::mem::transmute_copy::<*mut c_void, StaticVstPtr<I>>(&std::ptr::null_mut()) }
}

/// Writes `s` into a `String128` (UTF-16, NUL terminated, cut to fit).
pub unsafe fn write_str128(dst: *mut u16, s: &str) {
    let mut n = 0;
    for c in s.encode_utf16().take(127) {
        unsafe { *dst.add(n) = c };
        n += 1;
    }
    unsafe { *dst.add(n) = 0 };
}

/// A UTF-16 string up to its NUL.
pub fn from_utf16(s: &[i16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end].iter().map(|&c| c as u16).collect::<Vec<u16>>())
}

/// What the plug-in told the host through the component handler and the plug frame (shared with the instance).
#[derive(Default)]
pub struct Shared {
    /// Edits of the plug-in's editor, for the app (`os_host::Plugin::take_param_events`).
    edits: Mutex<EditorEdits>,
    /// Values for the processor's next block (the plug-in's own edits and the host's).
    pub to_processor: Mutex<Vec<(u32, f64)>>,
    /// `restartComponent` flags not handled yet.
    pub restart: AtomicI32,
    /// Size the editor asked for (`resizeView`).
    pub size: Mutex<Option<(i32, i32)>>,
    /// Ids of the parameters that can be automated (`kCanAutomate`): their context menus get the host's entries.
    pub automatable: Mutex<Vec<u32>>,
    /// Parameters the host's "Create automation clip" entry was picked for, for the app.
    pub automate: Mutex<Vec<u32>>,
    /// The menu the plug-in asked the host to pop up (spec §9), with the host's references to its targets. Plug-in
    /// objects: used on the UI thread only.
    pub menu: Mutex<Option<crate::context_menu::Popup>>,
    /// Raised with everything above and when the audio thread leaves work for the UI thread.
    pub attention: Arc<os_host::Attention>,
    /// The crash guard the instance is called under, for its editor's run loop callbacks (Linux): a crash in one stops
    /// the instance like a crash in any other call.
    #[cfg(target_os = "linux")]
    pub guard: Arc<os_host::guard::Module>,
}

/// Most plug-in edits kept until the app takes them.
const MAX_EVENTS: usize = 4096;

#[derive(Default)]
struct EditorEdits {
    pending: Vec<os_host::ParamEvent>,
    open: BTreeSet<u32>,
}

impl Shared {
    pub fn push_value(&self, id: u32, v: f64) {
        if let Ok(mut q) = self.to_processor.lock() {
            match q.iter_mut().find(|e| e.0 == id) {
                Some(e) => e.1 = v,
                None => q.push((id, v)),
            }
        }
        self.attention.raise();
    }

    fn event(&self, e: os_host::ParamEvent) {
        use os_host::ParamEvent;
        if let Ok(mut edits) = self.edits.lock() {
            if edits.pending.len() < MAX_EVENTS {
                match e {
                    ParamEvent::Begin(id) => {
                        if edits.open.len() >= MAX_EVENTS && !edits.open.contains(&id) {
                            return;
                        }
                        edits.open.insert(id);
                    }
                    ParamEvent::End(id) => {
                        edits.open.remove(&id);
                    }
                    ParamEvent::Value(..) => {}
                }
                edits.pending.push(e);
            }
        }
        self.attention.raise();
    }

    pub fn take_param_events(&self) -> Vec<os_host::ParamEvent> {
        self.edits.lock().map(|mut edits| std::mem::take(&mut edits.pending)).unwrap_or_default()
    }

    /// The view is gone. Close gestures whose begin may have reached the app in a previous tick.
    pub fn finish_editor_edits(&self) {
        let finished = self.edits.lock().is_ok_and(|mut edits| {
            let open = std::mem::take(&mut edits.open);
            let finished = !open.is_empty();
            edits.pending.extend(open.into_iter().map(os_host::ParamEvent::End));
            finished
        });
        if finished {
            self.attention.raise();
            os_host::wake();
        }
    }
}

// ---- host application ----

#[VST3(implements(IHostApplication))]
pub struct HostApp {}

impl HostApp {
    pub fn create() -> Com<HostApp> {
        Com::new(HostApp::allocate())
    }
}

/// Hands `obj` (just created, one reference) out as interface `iid`, dropping our reference.
unsafe fn hand_out<T: IUnknown>(obj: Box<T>, iid: *const IID, out: *mut *mut c_void) -> tresult {
    let c = Com::new(obj);
    unsafe { c.get().query_interface(iid, out) }
}

impl IHostApplication for HostApp {
    unsafe fn get_name(&self, name: *mut u16) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        unsafe { write_str128(name, "Lemon Studio") };
        kResultOk
    }

    unsafe fn create_instance(&self, cid: *const IID, iid: *const IID, obj: *mut *mut c_void) -> tresult {
        if cid.is_null() || iid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        unsafe {
            *obj = std::ptr::null_mut();
            if *cid == <dyn IMessage as ComInterface>::IID {
                return hand_out(Message::allocate(RefCell::new(c"".to_owned()), AttributeList::create()), iid, obj);
            }
            if *cid == <dyn IAttributeList as ComInterface>::IID {
                return hand_out(AttributeList::allocate(RefCell::new(HashMap::new())), iid, obj);
            }
        }
        kNoInterface
    }
}

// ---- messages between a component and its separate controller ----

#[VST3(implements(IMessage))]
pub struct Message {
    id: RefCell<std::ffi::CString>,
    attrs: Com<AttributeList>,
}

impl IMessage for Message {
    unsafe fn get_message_id(&self) -> FIDString {
        self.id.borrow().as_ptr()
    }

    unsafe fn set_message_id(&self, id: FIDString) {
        if !id.is_null() {
            *self.id.borrow_mut() = unsafe { CStr::from_ptr(id) }.to_owned();
        }
    }

    unsafe fn get_attributes(&self) -> StaticVstPtr<dyn IAttributeList> {
        self.attrs.static_ptr()
    }
}

enum Attr {
    Int(i64),
    Float(f64),
    Str(Vec<u16>),
    Bin(Vec<u8>),
}

#[VST3(implements(IAttributeList))]
pub struct AttributeList {
    map: RefCell<HashMap<Vec<u8>, Attr>>,
}

impl AttributeList {
    fn create() -> Com<AttributeList> {
        Com::new(AttributeList::allocate(RefCell::new(HashMap::new())))
    }
}

unsafe fn key(id: *const std::ffi::c_char) -> Option<Vec<u8>> {
    (!id.is_null()).then(|| unsafe { CStr::from_ptr(id) }.to_bytes().to_vec())
}

impl IAttributeList for AttributeList {
    unsafe fn set_int(&self, id: *const std::ffi::c_char, value: i64) -> tresult {
        let Some(k) = (unsafe { key(id) }) else { return kInvalidArgument };
        self.map.borrow_mut().insert(k, Attr::Int(value));
        kResultOk
    }

    unsafe fn get_int(&self, id: *const std::ffi::c_char, value: *mut i64) -> tresult {
        match (unsafe { key(id) }).and_then(|k| match self.map.borrow().get(&k) {
            Some(Attr::Int(v)) => Some(*v),
            _ => None,
        }) {
            Some(v) if !value.is_null() => {
                unsafe { *value = v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn set_float(&self, id: *const std::ffi::c_char, value: f64) -> tresult {
        let Some(k) = (unsafe { key(id) }) else { return kInvalidArgument };
        self.map.borrow_mut().insert(k, Attr::Float(value));
        kResultOk
    }

    unsafe fn get_float(&self, id: *const std::ffi::c_char, value: *mut f64) -> tresult {
        match (unsafe { key(id) }).and_then(|k| match self.map.borrow().get(&k) {
            Some(Attr::Float(v)) => Some(*v),
            _ => None,
        }) {
            Some(v) if !value.is_null() => {
                unsafe { *value = v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    /// The documented signature has no size (the string is NUL terminated); the binding's extra argument is ignored.
    unsafe fn set_string(&self, id: *const std::ffi::c_char, value: *const i16, _size: u32) -> tresult {
        let Some(k) = (unsafe { key(id) }) else { return kInvalidArgument };
        if value.is_null() {
            return kInvalidArgument;
        }
        let mut s = Vec::new();
        let mut i = 0;
        loop {
            let c = unsafe { *value.add(i) } as u16;
            if c == 0 || i > 1 << 20 {
                break;
            }
            s.push(c);
            i += 1;
        }
        self.map.borrow_mut().insert(k, Attr::Str(s));
        kResultOk
    }

    /// `size` is the buffer size in bytes.
    unsafe fn get_string(&self, id: *const std::ffi::c_char, value: *mut i16, size: u32) -> tresult {
        let map = self.map.borrow();
        let Some(Attr::Str(s)) = (unsafe { key(id) }).and_then(|k| map.get(&k)) else { return kResultFalse };
        let cap = (size as usize / 2).saturating_sub(1);
        if value.is_null() || size < 2 {
            return kInvalidArgument;
        }
        let n = s.len().min(cap);
        for (i, &c) in s[..n].iter().enumerate() {
            unsafe { *value.add(i) = c as i16 };
        }
        unsafe { *value.add(n) = 0 };
        kResultOk
    }

    unsafe fn set_binary(&self, id: *const std::ffi::c_char, ptr: *const c_void, size: u32) -> tresult {
        let Some(k) = (unsafe { key(id) }) else { return kInvalidArgument };
        let data = if ptr.is_null() || size == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(ptr as *const u8, size as usize) }.to_vec() };
        self.map.borrow_mut().insert(k, Attr::Bin(data));
        kResultOk
    }

    /// The data stays owned by the list (valid while the attribute is unchanged).
    unsafe fn get_binary(&self, id: *const std::ffi::c_char, ptr: *const *mut c_void, size: *mut u32) -> tresult {
        let map = self.map.borrow();
        let Some(Attr::Bin(b)) = (unsafe { key(id) }).and_then(|k| map.get(&k)) else { return kResultFalse };
        if ptr.is_null() || size.is_null() {
            return kInvalidArgument;
        }
        unsafe {
            *(ptr as *mut *const u8) = b.as_ptr();
            *size = b.len() as u32;
        }
        kResultOk
    }
}

// ---- component handler ----

/// Also `IComponentHandler3`: context menus (`context_menu`).
#[VST3(implements(IComponentHandler, IComponentHandler3))]
pub struct Handler {
    pub(crate) shared: Arc<Shared>,
}

impl Handler {
    pub fn create(shared: Arc<Shared>) -> Com<Handler> {
        Com::new(Handler::allocate(shared))
    }
}

impl IComponentHandler for Handler {
    unsafe fn begin_edit(&self, id: u32) -> tresult {
        self.shared.event(os_host::ParamEvent::Begin(id));
        kResultOk
    }

    unsafe fn perform_edit(&self, id: u32, value: f64) -> tresult {
        self.shared.event(os_host::ParamEvent::Value(id, value));
        // The processor learns every edit of the controller from the host.
        self.shared.push_value(id, value);
        os_host::wake();
        kResultOk
    }

    unsafe fn end_edit(&self, id: u32) -> tresult {
        self.shared.event(os_host::ParamEvent::End(id));
        kResultOk
    }

    unsafe fn restart_component(&self, flags: i32) -> tresult {
        self.shared.restart.fetch_or(flags, Ordering::AcqRel);
        self.shared.attention.raise();
        os_host::wake();
        kResultOk
    }
}

// ---- plug frame (editor resizes; on Linux the editor's run loop) ----

#[cfg_attr(target_os = "linux", VST3(implements(IPlugFrame, IRunLoop)))]
#[cfg_attr(not(target_os = "linux"), VST3(implements(IPlugFrame)))]
pub struct Frame {
    shared: Arc<Shared>,
    /// What the editor registered with the run loop (Linux): its handler or timer object and the run loop's token.
    /// Shared with the callbacks, which remove all of it after a crash.
    run: Arc<Mutex<Vec<(usize, u64)>>>,
}

impl Frame {
    pub fn create(shared: Arc<Shared>) -> Com<Frame> {
        Com::new(Frame::allocate(shared, Arc::default()))
    }

    /// Drops what a closed editor left registered with the run loop (it should have unregistered in `removed`).
    pub fn clear_run_loop(&self) {
        let gone = self.run.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        #[cfg(target_os = "linux")]
        os_host::runloop::remove_all(gone.into_iter().map(|(_, token)| token));
        #[cfg(not(target_os = "linux"))]
        let _ = gone;
    }

    /// Removes the run loop entries of the handler or timer object at `key`.
    #[cfg(target_os = "linux")]
    fn unregister(&self, key: usize) {
        let gone: Vec<_> = self.run.lock().map(|mut r| r.extract_if(.., |(k, _)| *k == key).collect()).unwrap_or_default();
        os_host::runloop::remove_all(gone.into_iter().map(|(_, token)| token));
    }

    /// Keeps a run loop registration of the handler or timer object at `key`.
    #[cfg(target_os = "linux")]
    fn keep(&self, key: usize, token: u64) {
        if let Ok(mut run) = self.run.lock() {
            run.push((key, token));
        }
    }
}

/// A run-loop registration owns a foreign reference. Releasing it is another plugin call.
#[cfg(target_os = "linux")]
struct RunLoopTarget<I: ComInterface + ?Sized> {
    ptr: std::mem::ManuallyDrop<VstPtr<I>>,
    shared: Arc<Shared>,
}

#[cfg(target_os = "linux")]
impl<I: ComInterface + ?Sized> RunLoopTarget<I> {
    fn retain(ptr: VstPtr<I>, shared: Arc<Shared>) -> Self {
        Self { ptr: std::mem::ManuallyDrop::new(ptr), shared }
    }

    fn get(&self) -> &VstPtr<I> {
        &self.ptr
    }
}

#[cfg(target_os = "linux")]
impl<I: ComInterface + ?Sized> Drop for RunLoopTarget<I> {
    fn drop(&mut self) {
        // A stopped module never runs Release. If Release itself faults, the same guard stops the module.
        if os_host::guard::call_during_teardown(&self.shared.guard, || {
            // SAFETY: this is the sole owner of the retained interface reference.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.ptr) };
        }).is_err() {
            self.shared.attention.raise();
        }
    }
}

/// Runs `f`, a run loop callback into the editor, under the instance's guard (spec: plugins/plugin-formats.md, "Crash
/// containment"). Once the instance crashed (in `f` or anywhere else) the editor's run loop registrations `run` are
/// removed and the UI is told, which reports the stop and closes the editor.
#[cfg(target_os = "linux")]
fn guarded(shared: &Shared, run: &Mutex<Vec<(usize, u64)>>, f: impl FnOnce()) {
    if os_host::guard::call(&shared.guard, f).is_err() {
        let gone = run.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        os_host::runloop::remove_all(gone.into_iter().map(|(_, token)| token));
        shared.attention.raise();
    }
}

/// Linux: plug-in editors have no message loop of their own; they hand the host their X11 connection's descriptor and
/// their timers (spec §6), and get the callbacks on the UI thread (`os_host::runloop`), under the instance's guard.
#[cfg(target_os = "linux")]
impl IRunLoop for Frame {
    unsafe fn register_event_handler(&self, h: SharedVstPtr<dyn IEventHandler>, fd: FileDescriptor) -> tresult {
        let Some(handler) = h.upgrade() else { return kInvalidArgument };
        let key = { h }.as_ptr() as usize;
        let handler = RunLoopTarget::retain(handler, self.shared.clone());
        let (shared, run) = (self.shared.clone(), self.run.clone());
        let token = os_host::runloop::add_fd(fd, os_host::runloop::READ, move |fd, _| guarded(&shared, &run, || unsafe { handler.get().on_fd_is_set(fd) }));
        self.keep(key, token);
        kResultOk
    }

    unsafe fn unregister_event_handler(&self, h: SharedVstPtr<dyn IEventHandler>) -> tresult {
        self.unregister({ h }.as_ptr() as usize);
        kResultOk
    }

    unsafe fn register_timer(&self, t: SharedVstPtr<dyn ITimerHandler>, ms: TimerInterval) -> tresult {
        let Some(timer) = t.upgrade() else { return kInvalidArgument };
        let key = { t }.as_ptr() as usize;
        let timer = RunLoopTarget::retain(timer, self.shared.clone());
        let (shared, run) = (self.shared.clone(), self.run.clone());
        let token = os_host::runloop::add_timer(std::time::Duration::from_millis(ms), move || guarded(&shared, &run, || unsafe { timer.get().on_timer() }));
        self.keep(key, token);
        kResultOk
    }

    unsafe fn unregister_timer(&self, t: SharedVstPtr<dyn ITimerHandler>) -> tresult {
        self.unregister({ t }.as_ptr() as usize);
        kResultOk
    }
}

impl IPlugFrame for Frame {
    unsafe fn resize_view(&self, view: SharedVstPtr<dyn IPlugView>, new_size: *mut ViewRect) -> tresult {
        if new_size.is_null() {
            return kInvalidArgument;
        }
        let r = unsafe { *new_size };
        if let Ok(mut s) = self.shared.size.lock() {
            *s = Some((r.right - r.left, r.bottom - r.top));
        }
        self.shared.attention.raise();
        // The host frame follows on its next tick; the view hears its new size now.
        if let Some(v) = view.upgrade() {
            unsafe { v.on_size(new_size) };
        }
        os_host::wake();
        kResultOk
    }
}

// ---- memory stream (state) ----

/// Upper bound on an in-memory plugin state stream (256 MiB).
const MAX_STREAM_BYTES: usize = 256 * 1024 * 1024;

#[VST3(implements(IBStream))]
pub struct Stream {
    data: RefCell<Vec<u8>>,
    pos: Cell<usize>,
}

impl Stream {
    pub fn create(data: Vec<u8>) -> Com<Stream> {
        Com::new(Stream::allocate(RefCell::new(data), Cell::new(0)))
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.data.borrow().clone()
    }

    pub fn rewind(&self) {
        self.pos.set(0);
    }
}

impl IBStream for Stream {
    unsafe fn read(&self, buffer: *mut c_void, num_bytes: i32, num_bytes_read: *mut i32) -> tresult {
        if num_bytes < 0 || (num_bytes > 0 && buffer.is_null()) {
            return kInvalidArgument;
        }
        let data = self.data.borrow();
        let pos = self.pos.get().min(data.len());
        let n = (num_bytes as usize).min(data.len() - pos);
        if n > 0 {
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(pos), buffer as *mut u8, n) };
        }
        self.pos.set(pos + n);
        if !num_bytes_read.is_null() {
            unsafe { *num_bytes_read = n as i32 };
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *const c_void, num_bytes: i32, num_bytes_written: *mut i32) -> tresult {
        if num_bytes < 0 || (num_bytes > 0 && buffer.is_null()) {
            return kInvalidArgument;
        }
        let mut data = self.data.borrow_mut();
        let (pos, n) = (self.pos.get(), num_bytes as usize);
        let Some(end) = pos.checked_add(n).filter(|&end| end <= MAX_STREAM_BYTES) else {
            return kInvalidArgument;
        };
        if data.len() < end {
            data.resize(end, 0);
        }
        if n > 0 {
            unsafe { std::ptr::copy_nonoverlapping(buffer as *const u8, data.as_mut_ptr().add(pos), n) };
        }
        self.pos.set(end);
        if !num_bytes_written.is_null() {
            unsafe { *num_bytes_written = n as i32 };
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: i64, mode: i32, result: *mut i64) -> tresult {
        let base = match mode {
            0 => Ok(0i64),
            1 => i64::try_from(self.pos.get()),
            2 => i64::try_from(self.data.borrow().len()),
            _ => return kInvalidArgument,
        };
        let Ok(base) = base else { return kInvalidArgument };
        let Some(to) = base.checked_add(pos) else { return kInvalidArgument };
        let to = to.max(0);
        let Ok(next) = usize::try_from(to) else { return kInvalidArgument };
        self.pos.set(next);
        if !result.is_null() {
            unsafe { *result = to };
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut i64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        let Ok(cur) = i64::try_from(self.pos.get()) else { return kInvalidArgument };
        unsafe { *pos = cur };
        kResultOk
    }
}

// ---- event list (notes into the processor) ----

#[VST3(implements(IEventList))]
pub struct EventList {
    events: RefCell<Vec<Event>>,
    discard: Cell<bool>,
}

impl EventList {
    pub fn create() -> Com<EventList> {
        Com::new(EventList::allocate(RefCell::new(Vec::with_capacity(256)), Cell::new(false)))
    }

    pub fn clear(&self) {
        self.events.borrow_mut().clear();
    }

    pub fn push(&self, e: Event) {
        self.events.borrow_mut().push(e);
    }

    /// Accept the processor's output without retaining any events.
    pub fn set_discard(&self, discard: bool) {
        self.discard.set(discard);
    }

    pub fn reserve(&self, capacity: usize) {
        let mut events = self.events.borrow_mut();
        let additional = capacity.saturating_sub(events.len());
        events.reserve(additional);
    }

    /// Reuse the event queue storage across audio blocks.
    pub fn drain(&self, use_events: impl FnOnce(&[Event])) {
        let mut events = self.events.borrow_mut();
        use_events(&events);
        events.clear();
    }

    /// The events added since the last call (a processor's output events), oldest first.
    #[cfg(test)]
    pub fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
}

impl IEventList for EventList {
    unsafe fn get_event_count(&self) -> i32 {
        self.events.borrow().len() as i32
    }

    unsafe fn get_event(&self, index: i32, e: *mut Event) -> tresult {
        match self.events.borrow().get(index as usize) {
            Some(ev) if !e.is_null() => {
                unsafe { *e = *ev };
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn add_event(&self, e: *mut Event) -> tresult {
        if e.is_null() {
            return kInvalidArgument;
        }
        if !self.discard.get() {
            let mut events = self.events.borrow_mut();
            if events.len() >= crate::MAX_NOTES_OUT {
                return kResultFalse;
            }
            events.push(unsafe { *e });
        }
        kResultOk
    }
}

// ---- parameter changes (host -> processor, processor -> host) ----

#[VST3(implements(IParamValueQueue))]
pub struct ParamQueue {
    id: Cell<u32>,
    points: RefCell<Vec<(i32, f64)>>,
}

impl IParamValueQueue for ParamQueue {
    unsafe fn get_parameter_id(&self) -> u32 {
        self.id.get()
    }

    unsafe fn get_point_count(&self) -> i32 {
        self.points.borrow().len() as i32
    }

    unsafe fn get_point(&self, index: i32, sample_offset: *mut i32, value: *mut f64) -> tresult {
        match self.points.borrow().get(index as usize) {
            Some(&(o, v)) if !sample_offset.is_null() && !value.is_null() => {
                unsafe {
                    *sample_offset = o;
                    *value = v;
                }
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn add_point(&self, sample_offset: i32, value: f64, index: *mut i32) -> tresult {
        let mut p = self.points.borrow_mut();
        // Points are kept in time order; a second point at the same offset replaces the first.
        let i = match p.iter().position(|q| q.0 >= sample_offset) {
            Some(i) if p[i].0 == sample_offset => {
                p[i].1 = value;
                i
            }
            Some(i) => {
                p.insert(i, (sample_offset, value));
                i
            }
            None => {
                p.push((sample_offset, value));
                p.len() - 1
            }
        };
        if !index.is_null() {
            unsafe { *index = i as i32 };
        }
        kResultOk
    }
}

#[VST3(implements(IParameterChanges))]
pub struct ParamChanges {
    /// Queue objects, reused block after block; the first `used` are this block's.
    queues: RefCell<Vec<Com<ParamQueue>>>,
    used: Cell<usize>,
}

impl ParamChanges {
    pub fn create() -> Com<ParamChanges> {
        Com::new(ParamChanges::allocate(RefCell::new(Vec::new()), Cell::new(0)))
    }

    pub fn clear(&self) {
        for q in self.queues.borrow().iter().take(self.used.get()) {
            q.get().points.borrow_mut().clear();
        }
        self.used.set(0);
    }

    /// Adds a point (host side).
    pub fn add(&self, id: u32, offset: i32, value: f64) {
        let mut index = 0;
        let q = unsafe { self.add_parameter_data(&id, &mut index) };
        if let Some(q) = q.upgrade() {
            let mut i = 0;
            unsafe { q.add_point(offset, value, &mut i) };
        }
    }

    /// Each changed parameter's last value (what the processor reported), without allocating.
    pub fn for_each_last(&self, mut f: impl FnMut(u32, f64)) {
        let qs = self.queues.borrow();
        for q in qs.iter().take(self.used.get()) {
            if let Some(&(_, v)) = q.get().points.borrow().last() {
                f(q.get().id.get(), v);
            }
        }
    }
}

impl IParameterChanges for ParamChanges {
    unsafe fn get_parameter_count(&self) -> i32 {
        self.used.get() as i32
    }

    unsafe fn get_parameter_data(&self, index: i32) -> StaticVstPtr<dyn IParamValueQueue> {
        let qs = self.queues.borrow();
        match qs.get(index as usize).filter(|_| (index as usize) < self.used.get()) {
            Some(q) => q.static_ptr(),
            None => null_static(),
        }
    }

    unsafe fn add_parameter_data(&self, id: *const u32, index: *mut i32) -> StaticVstPtr<dyn IParamValueQueue> {
        if id.is_null() {
            return null_static();
        }
        let id = unsafe { *id };
        let used = self.used.get();
        let mut qs = self.queues.borrow_mut();
        let i = match qs.iter().take(used).position(|q| q.get().id.get() == id) {
            Some(i) => i,
            None => {
                if qs.len() == used {
                    // Room for an automation point every 64 frames of a full block.
                    qs.push(Com::new(ParamQueue::allocate(Cell::new(0), RefCell::new(Vec::with_capacity(72)))));
                }
                qs[used].get().id.set(id);
                qs[used].get().points.borrow_mut().clear();
                self.used.set(used + 1);
                used
            }
        };
        if !index.is_null() {
            unsafe { *index = i as i32 };
        }
        qs[i].static_ptr()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::atomic::{AtomicBool, AtomicU32};

    /// An editor's timer object that reads a bad address while `fault` is set, as a crashing editor does.
    #[VST3(implements(ITimerHandler))]
    struct FaultyTimer {
        fault: Arc<AtomicBool>,
        ticks: Arc<AtomicU32>,
        releases: Arc<AtomicU32>,
    }

    impl FaultyTimer {
        fn maybe_fault(&self) {
            if self.fault.load(Relaxed) {
                // SAFETY: deliberately not: this synthetic read faults inside the guard.
                unsafe { std::ptr::read_volatile(8 as *const usize) };
            }
        }
    }

    impl Drop for FaultyTimer {
        fn drop(&mut self) {
            // A Release callback may examine the run loop or register another callback.
            let _ = os_host::runloop::active();
            self.releases.fetch_add(1, Relaxed);
            self.maybe_fault();
        }
    }

    impl ITimerHandler for FaultyTimer {
        unsafe fn on_timer(&self) {
            self.maybe_fault();
            self.ticks.fetch_add(1, Relaxed);
        }
    }

    #[test]
    fn clearing_a_healthy_editor_releases_its_timer() {
        let shared = Arc::new(Shared::default());
        let frame = Frame::create(shared.clone());
        let releases = Arc::new(AtomicU32::new(0));
        let timer = Com::new(FaultyTimer::allocate(Arc::default(), Arc::default(), releases.clone()));
        assert_eq!(unsafe { frame.get().register_timer(timer.shared(), 1) }, kResultOk);
        drop(timer);
        frame.get().clear_run_loop();
        assert_eq!(releases.load(Relaxed), 1);
        assert_eq!(shared.guard.crashed(), None);
        assert!(!os_host::runloop::active());
    }

    #[test]
    fn a_crash_in_a_timers_final_release_stops_the_module() {
        if !os_host::guard::contained() {
            return;
        }
        let shared = Arc::new(Shared::default());
        let frame = Frame::create(shared.clone());
        let releases = Arc::new(AtomicU32::new(0));
        let timer = Com::new(FaultyTimer::allocate(Arc::new(AtomicBool::new(true)), Arc::default(), releases.clone()));
        assert_eq!(unsafe { frame.get().register_timer(timer.shared(), 1) }, kResultOk);
        drop(timer);
        let before = shared.attention.count();
        frame.get().clear_run_loop();
        assert_eq!(releases.load(Relaxed), 1);
        assert_eq!(shared.guard.crashed(), Some(0xC000_0005));
        assert!(shared.attention.count() > before, "the host can report the stopped module");
        assert!(!os_host::runloop::active());
    }

    #[test]
    fn a_timer_release_fault_aborts_the_surrounding_plugin_teardown() {
        if !os_host::guard::contained() {
            return;
        }
        let shared = Arc::new(Shared::default());
        let frame = Frame::create(shared.clone());
        let timer = Com::new(FaultyTimer::allocate(Arc::new(AtomicBool::new(true)), Arc::default(), Arc::default()));
        assert_eq!(unsafe { frame.get().register_timer(timer.shared(), 1) }, kResultOk);
        let other = Com::new(FaultyTimer::allocate(Arc::default(), Arc::default(), Arc::default()));
        assert_eq!(unsafe { frame.get().register_timer(other.shared(), 1) }, kResultOk);
        drop(timer);
        let continued = Cell::new(false);
        let teardown = os_host::guard::call(&shared.guard, || {
            frame.get().clear_run_loop();
            continued.set(true);
        });
        assert_eq!(teardown, Err(0xC000_0005));
        assert!(!continued.get(), "teardown stopped at the first fault");
        assert!(!os_host::runloop::active(), "all registrations were detached before release");
    }

    /// A crash in an editor's run loop callback stops the instance like a crash in any other call: the editor's
    /// registrations are removed and it is never called again (spec: plugins/plugin-formats.md, "Crash containment").
    #[test]
    fn a_crash_in_an_editor_timer_stops_the_instance() {
        if !os_host::guard::contained() {
            return;
        }
        let shared = Arc::new(Shared::default());
        let frame = Frame::create(shared.clone());
        let (fault, ticks) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
        let releases = Arc::new(AtomicU32::new(0));
        let timer = Com::new(FaultyTimer::allocate(fault.clone(), ticks.clone(), releases.clone()));
        let tick = || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            os_host::runloop::dispatch();
        };
        assert_eq!(unsafe { frame.get().register_timer(timer.shared(), 1) }, kResultOk);
        drop(timer); // The registration now holds the last interface reference.
        tick();
        assert!(ticks.load(Relaxed) >= 1, "the timer runs");
        fault.store(true, Relaxed);
        tick();
        fault.store(false, Relaxed);
        assert_eq!(shared.guard.crashed(), Some(0xC000_0005));
        assert!(!os_host::runloop::active(), "its timer is removed");
        assert_eq!(releases.load(Relaxed), 0, "a stopped module must not release the timer");
        let before = ticks.load(Relaxed);
        tick();
        assert_eq!(ticks.load(Relaxed), before, "never called again");
    }
}
