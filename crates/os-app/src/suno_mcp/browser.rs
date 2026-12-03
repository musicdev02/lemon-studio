// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Send the OAuth URL to the OS's configured browser, preserving its complete query.

#[cfg(windows)]
pub(super) fn open(url: &str) -> Result<(), String> {
    use std::ptr::null;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb: Vec<_> = "open\0".encode_utf16().collect();
    let target: Vec<_> = url.encode_utf16().chain([0]).collect();
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // The launch thread has no message loop. Let the shell finish handing off to an existing browser before it exits.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: target.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: The structure and both terminated UTF-16 buffers stay live through the call. Balance successful COM
    // initialization on the same thread and read the shell error before another system call can replace it.
    let result = unsafe {
        let initialized = CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        let result = if ShellExecuteExW(&mut launch) != 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) };
        if initialized >= 0 {
            CoUninitialize();
        }
        result
    };
    result.map_err(|error| format!("Windows could not open the default browser. {error}"))
}

#[cfg(not(windows))]
pub(super) fn open(url: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let status = Command::new(program).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    match status {
        Ok(status) if status.success() => Ok(()),
        _ => Err("Could not open the default browser.".into()),
    }
}
