// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! `lemonstudio`: the program. Its windows (winit), the plugin editors' frames of each window system, the detached
//! windows, the startup splash and the macOS menu bar, around the interface (`os_app`) and its session (control-plane
//! step 10). The program itself is `program.rs`, shared with the Android library (`lib.rs`).

#![cfg_attr(windows, windows_subsystem = "windows")]

include!("program.rs");

fn main() {
    run();
}
