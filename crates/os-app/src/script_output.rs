// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::collections::VecDeque;

const MAX_LINES: usize = 2_000;
const MAX_BYTES: usize = 256 * 1024;

/// Output from scripts since the application was opened.
pub(crate) struct Log {
    pub pos: (f32, f32),
    lines: VecDeque<String>,
    bytes: usize,
    /// Lines hidden after the viewport. Zero follows the most recent output.
    offset: usize,
}

impl Default for Log {
    fn default() -> Self {
        Self { pos: (420.0, 180.0), lines: VecDeque::new(), bytes: 0, offset: 0 }
    }
}

impl Log {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn text(&self) -> String {
        let mut text = String::with_capacity(self.bytes + self.lines.len());
        for line in &self.lines {
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    pub fn append(&mut self, title: &str, content: &str) {
        let before = self.lines.len();
        for text in std::iter::once(title).chain(content.lines()) {
            self.bytes += text.len();
            self.lines.push_back(text.to_owned());
        }
        if self.offset != 0 {
            self.offset += self.lines.len() - before;
        }
        while self.lines.len() > MAX_LINES || self.bytes > MAX_BYTES {
            self.bytes -= self.lines.pop_front().expect("the log exceeded its capacity").len();
        }
        self.offset = self.offset.min(self.lines.len().saturating_sub(1));
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.bytes = 0;
        self.offset = 0;
    }

    pub fn latest(&mut self) {
        self.offset = 0;
    }

    pub fn scroll(&mut self, lines: isize, rows: usize) {
        self.offset = self.offset.saturating_add_signed(lines).min(self.lines.len().saturating_sub(rows));
    }

    pub fn top(&self, rows: usize) -> usize {
        self.lines.len().saturating_sub(rows).saturating_sub(self.offset)
    }

    pub fn set_top(&mut self, rows: usize, top: usize) {
        self.offset = self.lines.len().saturating_sub(rows).saturating_sub(top);
    }

    pub fn page(&self, rows: usize) -> impl Iterator<Item = &str> {
        let until = self.lines.len() - self.offset.min(self.lines.len().saturating_sub(rows));
        let start = until.saturating_sub(rows);
        self.lines.iter().skip(start).take(until - start).map(String::as_str)
    }
}

impl crate::app::App {
    pub(crate) fn append_script_output(&mut self, title: &str, text: &str) {
        self.state.script_output.append(title, text);
        if self.state.shown(crate::app::Win::ScriptOutput) {
            self.invalidate();
        }
    }

    pub(crate) fn save_script_output(&mut self) {
        use crate::{dialog::Then, filedlg::{FileDlg, Mode}};
        if self.state.script_output.is_empty() {
            return;
        }
        let dlg = FileDlg::new(Mode::Save, "Save script output", "txt", Then::SaveScriptOutput(self.state.script_output.text()))
            .filter("Text files", &["txt"]).name("Script output.txt");
        self.file_dialog(dlg);
    }
}
