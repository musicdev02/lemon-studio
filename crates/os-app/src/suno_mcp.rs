// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The floating panel is an explicit client of a user-configured remote music server.

#[cfg(target_os = "android")]
use crate::text_clipboard as arboard;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use serde_json::{Map, Value};

use crate::app::{App, State, Win};
use crate::playlist::{self, EditTarget};

#[cfg(not(test))]
mod browser;
mod client;
mod media;
mod oauth;

use media::ProviderTool;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Url,
    Prompt,
    Arguments,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Edit(Field),
    Connect,
    SignIn,
    CopySignInLink,
    Disconnect,
    Tool(usize),
    ToolsPage(i8),
    Call,
    ConfirmExport,
    CancelExport,
    Clip(i8),
    Audio(i8),
    Download,
    Preview,
    StopPreview,
    Insert,
    ShowResult,
}

pub(crate) const TOOLS_PER_PAGE: usize = 5;

pub(crate) struct Panel {
    pub pos: (f32, f32),
    url: String,
    pub arguments: String,
    pub tools: Vec<client::Tool>,
    pub selected: Option<usize>,
    pub page: usize,
    pub result: Option<media::ResultInfo>,
    pub selected_audio: usize,
    pub downloaded: Vec<Option<media::Download>>,
    pub status: String,
    pub busy: bool,
    pub connected: bool,
    worker: Option<Worker>,
    challenge: Option<oauth::Challenge>,
    browser: Option<String>,
    clipboard: Option<arboard::Clipboard>,
    job_id: Option<Value>,
    pub clips: Vec<media::Clip>,
    pub selected_clip: usize,
    export: Option<Map<String, Value>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            pos: (382.0, 106.0),
            url: String::new(),
            arguments: "{}".into(),
            tools: Vec::new(),
            selected: None,
            page: 0,
            result: None,
            selected_audio: 0,
            downloaded: Vec::new(),
            status: "Enter the URL of a Suno MCP server to connect.".into(),
            busy: false,
            connected: false,
            worker: None,
            challenge: None,
            browser: None,
            clipboard: None,
            job_id: None,
            clips: Vec::new(),
            selected_clip: 0,
            export: None,
        }
    }
}

impl Panel {
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn needs_sign_in(&self) -> bool {
        self.challenge.is_some()
    }
    pub fn can_copy_sign_in_link(&self) -> bool {
        self.browser.is_some()
    }

    pub fn call_label(&self) -> &str {
        match self.selected.and_then(|i| self.tools.get(i)).map(|tool| ProviderTool::of(&tool.name)) {
            Some(ProviderTool::Create) => "Generate",
            Some(ProviderTool::Wait) => "Check status",
            Some(ProviderTool::Export) => "Review export",
            _ => "Run tool",
        }
    }

    pub fn export_id(&self) -> Option<&str> {
        self.export.as_ref()?.get("id").and_then(media::clip_id)
    }

    fn select_tool(&mut self, index: usize) {
        if self.busy || index >= self.tools.len() {
            return;
        }
        self.cancel_export();
        let tool = &self.tools[index];
        self.selected = Some(index);
        self.page = index / TOOLS_PER_PAGE;
        let mut args = Map::new();
        if let Some(properties) = tool.schema["properties"].as_object() {
            for (name, schema) in properties {
                if let Some(id) = self.job_id.as_ref().filter(|_| media::job_field(name)) {
                    args.insert(name.clone(), id.clone());
                    continue;
                }
                let required = tool.schema["required"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item == name.as_str()));
                if required || prompt_key(name) {
                    if let Some(default) = schema.get("default").or_else(|| schema["enum"].get(0)) {
                        args.insert(name.clone(), default.clone());
                    } else {
                        let value = match schema["type"].as_str() {
                            Some("integer" | "number") => 0.into(),
                            Some("boolean") => false.into(),
                            Some("array") => Vec::<Value>::new().into(),
                            Some("object") => Map::new().into(),
                            _ => "".into(),
                        };
                        args.insert(name.clone(), value);
                    }
                }
            }
        }
        match ProviderTool::of(&tool.name) {
            ProviderTool::Wait if !self.clips.is_empty() && accepts(tool, "ids", "array") => {
                args.insert("ids".into(), self.clips.iter().map(|clip| Value::from(clip.id.as_str())).collect::<Vec<_>>().into());
            }
            ProviderTool::Export => {
                if accepts(tool, "id", "string") {
                    if let Some(clip) = self.clips.get(self.selected_clip) {
                        args.insert("id".into(), Value::from(clip.id.as_str()));
                    }
                }
                if accepts(tool, "confirm", "boolean") {
                    args.insert("confirm".into(), Value::Bool(false));
                }
            }
            _ => {}
        }
        self.arguments = Value::Object(args).to_string();
    }

    fn select_clip(&mut self, shift: i8) {
        if self.busy || self.clips.is_empty() {
            return;
        }
        let index = self.selected_clip.saturating_add_signed(isize::from(shift)).min(self.clips.len() - 1);
        if index == self.selected_clip {
            return;
        }
        self.selected_clip = index;
        self.cancel_export();
        let Some(tool) = self.selected.and_then(|i| self.tools.get(i)) else { return };
        if ProviderTool::of(&tool.name) == ProviderTool::Export && accepts(tool, "id", "string") {
            if let Ok(mut args) = serde_json::from_str::<Map<String, Value>>(&self.arguments) {
                args.insert("id".into(), self.clips[index].id.as_str().into());
                if accepts(tool, "confirm", "boolean") {
                    args.insert("confirm".into(), Value::Bool(false));
                }
                self.arguments = Value::Object(args).to_string();
            }
        }
    }

    fn cancel_export(&mut self) {
        if self.export.take().is_some() {
            self.status = "Review the selected clip to request an export.".into();
        }
    }

    pub fn prompt_field(&self) -> Option<&str> {
        let tool = self.tools.get(self.selected?)?;
        let properties = tool.schema["properties"].as_object()?;
        properties
            .iter()
            .find_map(|(name, value)| (prompt_key(name) && value["type"] == "string").then_some(name.as_str()))
    }

    pub fn prompt(&self) -> String {
        self.prompt_field()
            .and_then(|key| {
                serde_json::from_str::<Value>(&self.arguments)
                    .ok()
                    .and_then(|args| args[key].as_str().map(str::to_owned))
            })
            .unwrap_or_default()
    }

    fn disconnect(&mut self) {
        self.worker = None;
        self.challenge = None;
        self.browser = None;
        self.connected = false;
        self.busy = false;
        self.status = "Disconnected".into();
        self.tools.clear();
        self.page = 0;
        self.selected = None;
        self.result = None;
        self.job_id = None;
        self.clips.clear();
        self.selected_clip = 0;
        self.export = None;
        self.downloaded.clear();
    }

    fn connect(&mut self, challenge: Option<oauth::Challenge>) {
        self.disconnect();
        match Worker::spawn(self.url.clone(), challenge.clone()) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.status = if challenge.is_some() { "Preparing browser sign-in…" } else { "Connecting…" }.into();
                self.busy = true;
            }
            Err(error) => self.status = error,
        }
        self.challenge = challenge;
    }

    fn copy_sign_in_link(&mut self) {
        let Some(url) = &self.browser else { return };
        self.status = match arboard::Clipboard::new().and_then(|mut clipboard| {
            clipboard.set_text(url.as_str())?;
            Ok(clipboard)
        }) {
            Ok(clipboard) => {
                // X11 clipboard ownership must outlive this click.
                self.clipboard = Some(clipboard);
                "Sign-in link copied. Paste it into your browser.".into()
            }
            Err(_) => "Could not copy the sign-in link.".into(),
        };
    }

    fn action(&mut self, action: Request, status: &str) {
        if self.busy || !self.connected {
            return;
        }
        if self.worker.as_ref().is_some_and(|worker| worker.send.send(action).is_ok()) {
            self.status = status.into();
            self.busy = true;
        } else {
            self.disconnect();
            self.status = "Connection closed. Connect again to continue.".into();
        }
    }

    fn call(&mut self) {
        if self.busy || !self.connected {
            return;
        }
        let Some(tool) = self.selected.and_then(|i| self.tools.get(i)) else { return };
        let args = match serde_json::from_str::<Map<String, Value>>(&self.arguments) {
            Ok(args) => args,
            Err(error) => {
                self.status = format!("Arguments must be a JSON object. {error}");
                return;
            }
        };
        if ProviderTool::of(&tool.name) == ProviderTool::Export {
            if args.get("id").and_then(media::clip_id).is_none() {
                self.status = "Choose a clip or enter its ID before requesting an export.".into();
                return;
            }
            if !accepts(tool, "id", "string") || !accepts(tool, "confirm", "boolean") {
                self.status = "This export tool does not accept a clip ID and confirmation.".into();
                return;
            }
            self.export = Some(args);
            self.status = "Review the clip, then confirm the provider export.".into();
            return;
        }
        self.run(tool.name.clone(), args, None);
    }

    fn confirm_export(&mut self) {
        if self.busy || !self.connected {
            return;
        }
        let Some(tool) = self.selected.and_then(|i| self.tools.get(i)) else { return };
        if ProviderTool::of(&tool.name) != ProviderTool::Export {
            return;
        }
        let Some(mut args) = self.export.take() else { return };
        let title = args.get("id").and_then(media::clip_id).and_then(|id| {
            self.clips.iter().find(|clip| clip.id == id).and_then(|clip| clip.title.clone())
        });
        args.insert("confirm".into(), Value::Bool(true));
        self.run(tool.name.clone(), args, title);
    }

    fn run(&mut self, name: String, args: Map<String, Value>, title: Option<String>) {
        self.result = None;
        self.downloaded.clear();
        self.selected_audio = 0;
        self.action(Request::Call(name, args.into(), title), "Waiting for the tool…");
    }

    fn poll(&mut self) -> bool {
        let Some(worker) = &self.worker else { return false };
        let event = match worker.recv.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.disconnect();
                self.status = "Connection closed. Connect again to continue.".into();
                return true;
            }
        };
        let was_busy = std::mem::replace(&mut self.busy, false);
        match event {
            Event::Connected(Ok(tools)) => {
                self.connected = true;
                let status = if self.challenge.take().is_some() { "Signed in" } else { "Connected" };
                self.status = match tools.len() {
                    1 => format!("{status}. One tool available."),
                    count => format!("{status}. {count} tools available."),
                };
                self.tools = tools;
                self.select_tool(0);
            }
            Event::Connected(Err(error)) => {
                let challenge = self.challenge.take();
                self.disconnect();
                self.challenge = challenge;
                self.status = error;
            }
            Event::NeedsSignIn(challenge) => {
                self.disconnect();
                self.challenge = Some(challenge);
                self.status = "Sign in with your web browser.".into();
            }
            Event::Browser(url) => {
                self.browser = Some(url);
                self.status = "Complete sign-in in your default browser…".into();
                self.busy = true;
            }
            Event::BrowserFailed(error) => {
                if self.browser.is_some() {
                    self.status = error;
                }
                self.busy = was_busy;
            }
            Event::VerifyingSignIn => {
                self.browser = None;
                self.status = "Verifying sign-in and loading tools…".into();
                self.busy = true;
            }
            Event::Result(tool, Ok(result)) => {
                if !result.error {
                    if tool == ProviderTool::Create {
                        self.clips.clear();
                        self.selected_clip = 0;
                    }
                    for clip in &result.clips {
                        media::merge_clip(&mut self.clips, clip.clone());
                    }
                }
                if !result.error && result.job_id.is_some() {
                    self.job_id = result.job_id.clone();
                }
                self.status = if result.error {
                    "The server reported a tool error".into()
                } else if !result.clips.is_empty() {
                    match tool {
                        ProviderTool::Create => format!("{} clips returned. Check their status.", self.clips.len()),
                        _ => "Clip status updated.".into(),
                    }
                } else {
                    match result.audio.len() {
                        1 => "Tool finished with one audio result.".into(),
                        count => format!("Tool finished with {count} audio results."),
                    }
                };
                self.downloaded = std::iter::repeat_with(|| None).take(result.audio.len()).collect();
                self.result = Some(result);
            }
            Event::Downloaded(index, Ok(download)) => {
                if let Some(media) = self.downloaded.get_mut(index) {
                    *media = Some(download);
                }
                self.status = "Audio ready to preview or add at the playhead".into();
            }
            Event::Result(_, Err(error)) | Event::Downloaded(_, Err(error)) => self.status = error,
        }
        true
    }
}

fn accepts(tool: &client::Tool, key: &str, kind: &str) -> bool {
    if let Some(field) = tool.schema["properties"].get(key) {
        match &field["type"] {
            Value::String(value) => value == kind,
            Value::Array(types) => types.iter().any(|value| value == kind),
            _ => true,
        }
    } else {
        tool.schema["additionalProperties"] != false
    }
}

fn prompt_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "prompt" | "description" | "gpt_description_prompt" | "gptdescriptionprompt"
    )
}

pub(crate) fn edit_text(panel: &Panel, field: Field) -> String {
    match field {
        Field::Url => panel.url.clone(),
        Field::Prompt => panel.prompt(),
        Field::Arguments => panel.arguments.clone(),
    }
}

pub(crate) fn set_text(panel: &mut Panel, field: Field, text: String) {
    let max = match field {
        Field::Url => 8_192,
        _ => 64 * 1024,
    };
    if text.len() > max {
        panel.status = "The field is too long".into();
        return;
    }
    match field {
        Field::Url => {
            if !panel.url.trim().is_empty() && panel.url.trim() != text.trim() {
                panel.disconnect();
                panel.status = "Connect to check whether this server requires sign-in.".into();
            }
            panel.url = text;
            panel.challenge = None;
        }
        Field::Arguments => {
            panel.cancel_export();
            panel.arguments = text;
        }
        Field::Prompt => {
            if let Some(key) = panel.prompt_field().map(str::to_owned) {
                match serde_json::from_str::<Map<String, Value>>(&panel.arguments) {
                    Ok(mut args) => {
                        panel.cancel_export();
                        args.insert(key, text.into());
                        panel.arguments = Value::Object(args).to_string();
                    }
                    Err(_) => panel.status = "Fix the arguments JSON before editing the prompt".into(),
                }
            }
        }
    }
}

struct Worker {
    send: Sender<Request>,
    recv: Receiver<Event>,
}

enum Request {
    Call(String, Value, Option<String>),
    Download(usize, media::Audio, PathBuf),
}

enum Event {
    Connected(Result<Vec<client::Tool>, String>),
    NeedsSignIn(oauth::Challenge),
    Browser(String),
    BrowserFailed(String),
    VerifyingSignIn,
    Result(ProviderTool, Result<media::ResultInfo, String>),
    Downloaded(usize, Result<media::Download, String>),
}

impl Worker {
    fn spawn(url: String, challenge: Option<oauth::Challenge>) -> Result<Self, String> {
        let (send, commands) = mpsc::channel();
        let (events, recv) = mpsc::channel();
        std::thread::Builder::new()
            .name("Suno MCP".into())
            .spawn(move || {
                let credentials = if let Some(challenge) = challenge {
                    oauth::sign_in(
                        &url,
                        challenge,
                        |url| {
                            if events.send(Event::Browser(url.clone())).is_err() {
                                return false;
                            }
                            #[cfg(not(test))]
                            launch_browser(url, &events);
                            true
                        },
                        || matches!(commands.try_recv(), Err(TryRecvError::Disconnected)),
                    )
                } else {
                    Ok(oauth::Credentials::anonymous())
                };
                let credentials = match credentials {
                    Ok(credentials) => credentials,
                    Err(error) => {
                        let _ = events.send(Event::Connected(Err(error)));
                        return;
                    }
                };
                let anonymous = credentials.access.is_empty();
                if !anonymous && events.send(Event::VerifyingSignIn).is_err() {
                    return;
                }
                let mut client = match client::Client::connect(&url, credentials) {
                    Ok((client, tools)) => {
                        if events.send(Event::Connected(Ok(tools))).is_err() {
                            return;
                        }
                        client
                    }
                    Err(client::Failure::Authorize(challenge)) if anonymous => {
                        let _ = events.send(Event::NeedsSignIn(challenge));
                        return;
                    }
                    Err(error) => {
                        let _ = events.send(Event::Connected(Err(error.message())));
                        return;
                    }
                };
                for command in commands {
                    let event = match command {
                        Request::Call(name, args, title) => {
                            let tool = ProviderTool::of(&name);
                            Event::Result(tool, client.call(&name, args).map(|value| {
                                media::ResultInfo::for_tool(tool, value, title.as_deref())
                            }))
                        }
                        Request::Download(index, audio, folder) => Event::Downloaded(
                            index,
                            audio.resolve(&mut client).and_then(|audio| audio.download(&folder)),
                        ),
                    };
                    if events.send(event).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Could not start the server connection: {error}"))?;
        Ok(Self { send, recv })
    }
}

#[cfg(not(test))]
fn launch_browser(url: String, events: &Sender<Event>) {
    let notify = events.clone();
    let launch = std::thread::Builder::new().name("Suno sign-in browser".into()).spawn(move || {
        if let Err(error) = browser::open(&url) {
            let _ = notify.send(Event::BrowserFailed(error));
        }
    });
    if launch.is_err() {
        let _ = events.send(Event::BrowserFailed("Could not start the default browser.".into()));
    }
}

fn directory(s: &State) -> Option<PathBuf> {
    crate::data_folder::resolve(&s.session.project, s.session.path.as_deref())
        .or_else(crate::user_dir::theme_dir)
        .map(|path| path.join("Generated").join("Suno"))
}

impl App {
    pub(crate) fn suno_tick(&mut self) {
        if self.state.suno.poll() && self.state.shown(Win::Suno) {
            self.invalidate();
        }
    }

    pub(crate) fn suno_act(&mut self, action: Act) {
        let s = &mut self.state;
        let panel = &mut s.suno;
        match action {
            Act::Edit(field) => {
                let rect = crate::views::suno_mcp::field_rect(s, field);
                playlist::start_edit(s, EditTarget::Suno(field), (rect.x, rect.y));
                if let Some(edit) = &mut s.playlist.edit {
                    edit.sel = true;
                }
            }
            Act::Connect => panel.connect(None),
            Act::SignIn => {
                if let Some(challenge) = panel.challenge.take() {
                    panel.connect(Some(challenge));
                }
            }
            Act::CopySignInLink => panel.copy_sign_in_link(),
            Act::Disconnect => panel.disconnect(),
            Act::Tool(index) => panel.select_tool(index),
            Act::ToolsPage(shift) => {
                let last = panel.tools.len().saturating_sub(1) / TOOLS_PER_PAGE;
                panel.page = panel.page.saturating_add_signed(isize::from(shift)).min(last);
            }
            Act::Call => panel.call(),
            Act::ConfirmExport => panel.confirm_export(),
            Act::CancelExport => panel.cancel_export(),
            Act::Clip(shift) => panel.select_clip(shift),
            Act::Audio(shift) => {
                if let Some(result) = &panel.result {
                    panel.selected_audio = panel
                        .selected_audio
                        .saturating_add_signed(isize::from(shift))
                        .min(result.audio.len().saturating_sub(1));
                }
            }
            Act::Download => {
                let index = panel.selected_audio;
                let Some(audio) = panel.result.as_ref().and_then(|result| result.audio.get(index)).cloned() else {
                    return;
                };
                match directory(s) {
                    Some(folder) => {
                        s.suno.action(Request::Download(index, audio, folder), "Downloading and checking the audio…")
                    }
                    None => {
                        s.suno.status = "Save the project or configure a user folder before downloading audio".into()
                    }
                }
            }
            Act::Preview => {
                if let Some(audio) = panel.downloaded.get(panel.selected_audio).and_then(Option::as_ref) {
                    s.session
                        .transport
                        .preview(crate::projects::preview_project(&s.session.settings, &audio.path.to_string_lossy()));
                }
            }
            Act::StopPreview => s.session.transport.stop_preview(),
            Act::Insert => {
                if let Some(audio) = panel.downloaded.get(panel.selected_audio).and_then(Option::as_ref) {
                    let secs = audio.seconds;
                    let path = audio.path.to_string_lossy().into_owned();
                    let start = s.session.song_pos;
                    let tempo = s.session.project.tick_tempo(s.tempo().max(1.0));
                    let ticks = (secs * tempo / 60.0 * f64::from(s.session.project.ppq.max(1))).ceil() as u32;
                    let row =
                        crate::edit::playlist::free_track(&s.session, 0, start, start.saturating_add(ticks.max(1)));
                    s.suno.status = if playlist::add_audio_clip_as(s, &path, row, start, "Import Suno audio").is_some()
                    {
                        format!("Added audio to Track {} at the playhead", row + 1)
                    } else {
                        "Could not add the downloaded audio to this arrangement".into()
                    };
                }
            }
            Act::ShowResult => {
                let Some(text) = panel.result.as_ref().map(|result| result.text.clone()) else { return };
                self.append_script_output("Suno MCP response", &text);
                if !self.state.shown(Win::ScriptOutput) {
                    self.act(crate::app::Action::ToggleWin(Win::ScriptOutput));
                }
            }
        }
        self.invalidate();
    }
}

#[cfg(test)]
mod tests;
