// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The standalone VST3 and CLAP entry points for the stock Step Gate effect.
#![allow(semicolon_in_expressions_from_non_local_macros)]

#[cfg(not(feature = "linked"))]
use nih_plug::prelude::*;

pub use lemon_small_fx::step_gate::LemonStepGate;

#[cfg(not(feature = "linked"))]
nih_export_clap!(LemonStepGate);
#[cfg(not(feature = "linked"))]
nih_export_vst3!(LemonStepGate);
os_plugkit::linked_clap_entry!(LemonStepGate);
