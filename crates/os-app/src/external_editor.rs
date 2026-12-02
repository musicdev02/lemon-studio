// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! File ▸ External tools configures a local editor for a sample's source file.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::app::App;
use crate::settings_file::SettingsStore;

pub(crate) const CHOOSE: &str = "Choose audio editor...";
pub(crate) const CLEAR: &str = "Clear audio editor";
pub(crate) const OPEN: &str = "Open in external audio editor";
const KEY: &str = "external_audio_editor";

pub(crate) fn configured(st: &SettingsStore) -> Option<PathBuf> {
    st.get(KEY).map(PathBuf::from)
}

fn executable(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Choose the audio editor's full executable path.".into());
    }
    let Ok(meta) = path.metadata() else {
        return Err(format!("Audio editor unavailable at {}", path.display()));
    };
    if !meta.is_file() {
        return Err("Choose the audio editor executable file.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err("The selected audio editor file is not executable.".into());
        }
    }
    // Windows can route batch files through cmd.exe itself. Only select native executable formats.
    #[cfg(windows)]
    if !path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com")) {
        return Err("Choose the audio editor's .exe or .com file.".into());
    }
    Ok(())
}

fn store(st: &SettingsStore, path: Option<&Path>) -> Result<(), String> {
    let text = if let Some(path) = path {
        executable(path)?;
        path.to_str()
            .filter(|t| !t.contains(['\r', '\n']) && t.trim() == *t)
            .ok_or_else(|| "The audio editor path cannot be saved in settings.".to_owned())?
    } else {
        ""
    };
    st.write_checked(KEY, text).map_err(|e| format!("Could not save the external audio editor setting: {e}"))
}

fn command(st: &SettingsStore, file: &Path) -> Result<Command, String> {
    let editor = configured(st).ok_or_else(|| "Choose an audio editor in File settings under External tools.".to_owned())?;
    executable(&editor)?;
    let file = std::path::absolute(file).map_err(|e| format!("Could not resolve the sample path: {e}"))?;
    if !file.is_file() {
        return Err(format!("Sample unavailable at {}", file.display()));
    }
    let mut cmd = Command::new(editor);
    cmd.arg(file);
    Ok(cmd)
}

/// Open the original sample file. The editor decides where to save any changes.
pub(crate) fn open(st: &SettingsStore, file: &Path) -> String {
    let mut cmd = match command(st, file) {
        Ok(cmd) => cmd,
        Err(e) => return e,
    };
    let mut child = match cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(child) => child,
        Err(e) => return format!("Could not launch the external audio editor: {e}"),
    };
    // Reap the child when it exits without blocking the application's UI thread.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    format!("Opened {} in the external audio editor", file.file_name().unwrap_or(file.as_os_str()).to_string_lossy())
}

impl App {
    pub(crate) fn external_editor_pick(&mut self) {
        use crate::filedlg::{FileDlg, Mode};
        let start = configured(&self.state.session.settings);
        let dlg = FileDlg::new(Mode::Open, "Choose an audio editor executable", "external audio editor", crate::dialog::Then::ExternalAudioEditor)
            .start(start.as_deref().and_then(Path::parent));
        #[cfg(windows)]
        let dlg = dlg.filter("Executables", &["exe", "com"]);
        self.file_dialog(dlg);
    }

    pub(crate) fn set_external_editor(&mut self, path: Option<&Path>) {
        self.state.message = Some(match store(&self.state.session.settings, path) {
            Ok(()) if path.is_some() => "External audio editor saved".into(),
            Ok(()) => "External audio editor cleared".into(),
            Err(e) => e,
        });
        self.invalidate();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn configured_editor_receives_one_literal_sample_path() {
        let folder = std::env::temp_dir().join(format!("lemon-external-editor-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let editor = folder.join("Simulated Audio Editor");
        let sample = folder.join("clip ; & $name.wav");
        std::fs::write(&editor, "#!/bin/sh\nprintf '%s\\n%s' \"$#\" \"$1\"\n").unwrap();
        std::fs::write(&sample, []).unwrap();
        let st = SettingsStore::at(&folder);
        assert!(store(&st, Some(&editor)).is_err(), "an ordinary text file cannot be selected");
        std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut app = App::new(None);
        app.state.session.settings = st;
        crate::dialog::fake::answer(Some(editor.clone()));
        app.settings_act(crate::views::settings::SAct::Button(CHOOSE));
        assert_eq!(app.state.message.as_deref(), Some("External audio editor saved"));
        let saved = SettingsStore::at(&folder);
        assert_eq!(configured(&saved).as_deref(), Some(editor.as_path()));
        assert!(command(&saved, &folder.join("missing.wav")).is_err());
        let result = command(&saved, &sample).unwrap().output().unwrap();
        assert!(result.status.success());
        assert_eq!(String::from_utf8(result.stdout).unwrap(), format!("1\n{}", sample.display()));
        assert!(store(&saved, Some(Path::new("editor"))).is_err());
        assert_eq!(configured(&saved).as_deref(), Some(editor.as_path()));
        crate::dialog::fake::answer(None);
        app.settings_act(crate::views::settings::SAct::Button(CHOOSE));
        assert_eq!(configured(&app.state.session.settings).as_deref(), Some(editor.as_path()));

        let file = folder.join("settings.txt");
        let prior = folder.join("settings.previous");
        std::fs::rename(&file, &prior).unwrap();
        std::fs::create_dir(&file).unwrap();
        app.settings_act(crate::views::settings::SAct::Button(CLEAR));
        assert!(app.state.message.as_deref().unwrap().starts_with("Could not save the external audio editor setting"));
        let still_configured = &app.state.session.settings;
        assert_eq!(configured(still_configured).as_deref(), Some(editor.as_path()));
        let result = command(still_configured, &sample).unwrap().output().unwrap();
        assert!(result.status.success());
        assert_eq!(String::from_utf8(result.stdout).unwrap(), format!("1\n{}", sample.display()));

        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(prior, file).unwrap();
        app.settings_act(crate::views::settings::SAct::Button(CLEAR));
        assert_eq!(app.state.message.as_deref(), Some("External audio editor cleared"));
        assert!(configured(&SettingsStore::at(&folder)).is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
