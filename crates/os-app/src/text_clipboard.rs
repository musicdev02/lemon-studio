// Copyright (C) 2026 ItsAlphaNeon
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Android: arboard's clipboard has no Android backend, so text copy and paste report that the clipboard is unavailable
//! (the Suno sign-in link and paste; `suno_mcp`, `playlist`).

#[derive(Debug)]
pub struct Error;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("The clipboard is unavailable on Android")
    }
}

pub struct Clipboard;

impl Clipboard {
    pub fn new() -> Result<Clipboard, Error> {
        Err(Error)
    }

    pub fn set_text<'a>(&mut self, _text: impl Into<std::borrow::Cow<'a, str>>) -> Result<(), Error> {
        Err(Error)
    }

    pub fn get_text(&mut self) -> Result<String, Error> {
        Err(Error)
    }
}
