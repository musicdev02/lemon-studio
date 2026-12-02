// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The native editor helper, with its own main thread and window loop. It uses a separate plugin instance and has no
//! access to the project's sounding instance. AppKit-owned callbacks stay inside this process.

use std::ffi::{c_void, OsString};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use os_host::{Format, SharedPlugin};
use os_session::editor_process;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

pub fn run(mut args: impl Iterator<Item = OsString>) -> i32 {
    match editor(&mut args) {
        Ok(()) => 0,
        Err(error) => {
            let _ = editor_process::reply(Err(error));
            1
        }
    }
}

fn editor(args: &mut impl Iterator<Item = OsString>) -> Result<(), String> {
    let format = args.next().and_then(|arg| Format::parse(arg.to_str()?));
    let path = args.next().map(PathBuf::from);
    let id = args.next().and_then(|arg| arg.into_string().ok());
    let (Some(format), Some(path), Some(id), None) = (format, path, id, args.next()) else {
        return Err(format!("usage: lemonstudio {} <format> <path> <id>", editor_process::ARG));
    };

    let mut builder = EventLoop::<()>::with_user_event();
    #[cfg(target_os = "linux")]
    {
        use winit::platform::x11::EventLoopBuilderExtX11;
        builder.with_x11();
    }
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory).with_default_menu(false);
    }
    let event_loop = builder.build().map_err(|e| format!("Could not start the editor window loop: {e}"))?;
    let end = event_loop.create_proxy();
    std::thread::Builder::new().name("plugin-editor-parent".into()).spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = end.send_event(());
    }).map_err(|e| format!("Could not monitor the editor's parent: {e}"))?;

    let library = os_session::plugins::load_file(&path, format)?;
    let plugin = library.create(&id)?;
    let name = plugin.lock().map_err(|e| e.to_string())?.desc().name.clone();
    let mut host = WindowHost { plugin, window: None, name, error: None };
    event_loop.run_app(&mut host).map_err(|e| format!("The editor window loop failed: {e}"))?;
    // The editor's native parent is still alive while the plugin releases its own views.
    let mut plugin = host.plugin.lock().map_err(|e| e.to_string())?;
    plugin.close_editor();
    if let Some(code) = plugin.stopped() {
        return Err(os_host::guard::stopped_text(&host.name, code));
    }
    host.error.map_or(Ok(()), Err)
}

struct WindowHost {
    plugin: SharedPlugin,
    window: Option<Window>,
    name: String,
    error: Option<String>,
}

impl WindowHost {
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let attrs = Window::default_attributes().with_title(&self.name).with_visible(false).with_resizable(false);
        let window = event_loop.create_window(attrs).map_err(|e| format!("Could not create the editor window: {e}"))?;
        let parent = editor_parent(&window)?;
        let scale = window.scale_factor() as f32;
        // Keep the native parent until shutdown even when open_editor fails partway.
        self.window = Some(window);
        let mut plugin = self.plugin.lock().map_err(|e| e.to_string())?;
        if !plugin.has_editor() {
            return Err(format!("{} has no native editor", self.name));
        }
        if !plugin.activate(48_000) {
            return Err(format!("{} could not start", self.name));
        }
        let (w, h) = plugin.open_editor(parent, scale)?;
        drop(plugin);
        let window = self.window.as_ref().expect("the editor's parent window");
        let _ = window.request_inner_size(PhysicalSize::new(w, h));
        window.set_visible(true);
        editor_process::reply(Ok(())).map_err(|e| format!("Could not report the open editor: {e}"))
    }
}

impl ApplicationHandler for WindowHost {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() && let Err(error) = self.open(event_loop) {
            self.error = Some(error);
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, (): ()) {
        event_loop.exit();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested | WindowEvent::Destroyed) {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        os_host::runloop::dispatch();
        if let (Some(window), Ok(mut plugin)) = (&self.window, self.plugin.lock()) {
            plugin.idle();
            if plugin.stopped().is_some() || !plugin.editor_open() {
                event_loop.exit();
            } else if let Some((w, h)) = plugin.editor_size() {
                let size = PhysicalSize::new(w, h);
                if size != window.inner_size() {
                    let _ = window.request_inner_size(size);
                }
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16)));
    }
}

fn editor_parent(window: &Window) -> Result<*mut c_void, String> {
    let handle = window.window_handle().map_err(|e| e.to_string())?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(h) => Ok(h.ns_view.as_ptr()),
        RawWindowHandle::Win32(h) => Ok(h.hwnd.get() as *mut c_void),
        RawWindowHandle::Xlib(h) => Ok(h.window as *mut c_void),
        RawWindowHandle::Xcb(h) => Ok(h.window.get() as usize as *mut c_void),
        _ => Err("No native editor parent is available for this window system".into()),
    }
}
