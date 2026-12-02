// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The native editor helper, with its own main thread and window loop. It uses a separate plugin instance and has no
//! access to the project's sounding instance. AppKit-owned callbacks stay inside this process.

use std::ffi::{c_void, OsString};
use std::io::{self, BufReader};
use std::path::PathBuf;
use std::sync::mpsc;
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
    let (Some(format), Some(path), Some(id)) = (format, path, id) else {
        return Err(format!("usage: lemonstudio {} <format> <path> <id>", editor_process::ARG));
    };
    let can_mirror = format == Format::Clap || cfg!(feature = "vst3") && format == Format::Vst3;
    let mirrored = match args.next() {
        None => false,
        Some(arg) if arg == editor_process::MIRROR_ARG && args.next().is_none() && can_mirror => true,
        Some(_) => return Err("Editor state mirroring requires CLAP or VST3 hosting".into()),
    };

    let mut builder = EventLoop::<Command>::with_user_event();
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
    let (send, first) = mpsc::sync_channel(1);
    std::thread::Builder::new().name("plugin-editor-parent".into()).spawn(move || {
        let mut input = BufReader::new(io::stdin().lock());
        if mirrored {
            if send.send(editor_process::read_initial(&mut input)).is_err() {
                return;
            }
            while let Some(values) = editor_process::read_values(&mut input) {
                if end.send_event(Command::Values(values)).is_err() { return; }
            }
        } else {
            let _ = io::copy(&mut input, &mut io::sink());
        }
        let _ = end.send_event(Command::Close);
    }).map_err(|e| format!("Could not monitor the editor's parent: {e}"))?;
    let initial = if mirrored {
        let saved = first.recv_timeout(Duration::from_secs(30)).map_err(|e| format!("Editor state was not received: {e}"))?;
        Some(saved.map_err(|e| format!("Could not read the initial editor state: {e}"))?)
    } else {
        None
    };

    os_clap::set_main_thread();
    let library = os_session::plugins::load_file(&path, format)?;
    let plugin = library.create(&id)?;
    let name = plugin.lock().map_err(|e| e.to_string())?.desc().name.clone();
    let mut host = WindowHost { plugin, window: None, name, error: None, initial, mirrored };
    event_loop.run_app(&mut host).map_err(|e| format!("The editor window loop failed: {e}"))?;
    // The editor's native parent is still alive while the plugin releases its own views.
    let mut plugin = host.plugin.lock().map_err(|e| e.to_string())?;
    if mirrored && plugin.editor_open() {
        plugin.idle();
        let _ = send_changes(&mut *plugin);
    }
    plugin.close_editor();
    if let Some(code) = plugin.stopped() {
        return Err(os_host::guard::stopped_text(&host.name, code));
    }
    host.error.map_or(Ok(()), Err)
}

enum Command {
    Close,
    Values(editor_process::Values),
}

struct WindowHost {
    plugin: SharedPlugin,
    window: Option<Window>,
    name: String,
    error: Option<String>,
    initial: Option<editor_process::Initial>,
    mirrored: bool,
}

impl WindowHost {
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let title = if self.mirrored { format!("{} – Isolated parameters", self.name) } else { self.name.clone() };
        let attrs = Window::default_attributes().with_title(title).with_visible(false).with_resizable(false);
        let window = event_loop.create_window(attrs).map_err(|e| format!("Could not create the editor window: {e}"))?;
        let parent = editor_parent(&window)?;
        let scale = window.scale_factor() as f32;
        // Keep the native parent until shutdown even when open_editor fails partway.
        self.window = Some(window);
        let mut plugin = self.plugin.lock().map_err(|e| e.to_string())?;
        if !plugin.has_editor() {
            return Err(format!("{} has no native editor", self.name));
        }
        let rate = if let Some(initial) = self.initial.take() {
            if !plugin.load_state(&initial.state) {
                return Err(format!("{} rejected its saved state", self.name));
            }
            initial.rate
        } else {
            48_000
        };
        if !plugin.activate(rate) {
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

impl ApplicationHandler<Command> for WindowHost {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() && let Err(error) = self.open(event_loop) {
            self.error = Some(error);
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, command: Command) {
        match command {
            Command::Close => event_loop.exit(),
            Command::Values(values) => {
                if let Ok(mut plugin) = self.plugin.lock() {
                    for (id, value) in values {
                        if (0.0..=1.0).contains(&value) {
                            plugin.set_param(id, value);
                        }
                    }
                }
            }
        }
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
            if plugin.stopped().is_some() || !plugin.editor_open() || self.mirrored && send_changes(&mut *plugin).is_err() {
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

fn send_changes(plugin: &mut dyn os_host::Plugin) -> io::Result<()> {
    let edits: Vec<_> = plugin.take_param_events().into_iter().map(editor_process::Edit::from).collect();
    editor_process::send_edits(&edits)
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
