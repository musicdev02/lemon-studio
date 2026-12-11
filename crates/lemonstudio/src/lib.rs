// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Android: the program as the native library an Android activity loads (`liblemonstudio_android.so`); its entry
//! point is `android_main` (`program.rs`). Empty on every other platform, where `main.rs` is the program.

#![cfg(target_os = "android")]

include!("program.rs");
