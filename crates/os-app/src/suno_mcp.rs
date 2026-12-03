// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The floating panel is an explicit client of a user-configured remote music server.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use serde_json::{Map, Value};

use crate::app::{App, State, Win};
use crate::playlist::{self, EditTarget};

mod client;
mod media;
mod oauth;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Url,
    Token,
    Prompt,
    Arguments,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Edit(Field),
    Connect,
    SignIn,
    Disconnect,
    Tool(usize),
    ToolsPage(i8),
    Call,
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
    token: String,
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
    job_id: Option<Value>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            pos: (382.0, 106.0),
            url: String::new(),
            token: String::new(),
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
            job_id: None,
        }
    }
}

impl Panel {
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn has_token(&self) -> bool {
        !self.token.is_empty()
    }
    pub fn needs_sign_in(&self) -> bool {
        self.challenge.is_some()
    }

    fn select_tool(&mut self, index: usize) {
        let Some(tool) = self.tools.get(index) else { return };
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
        self.arguments = Value::Object(args).to_string();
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
        self.downloaded.clear();
    }

    fn connect(&mut self, challenge: Option<oauth::Challenge>) {
        self.disconnect();
        match Worker::spawn(self.url.clone(), self.token.clone(), challenge) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.status = "Connecting and discovering tools…".into();
                self.busy = true;
            }
            Err(error) => self.status = error,
        }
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
        match serde_json::from_str::<Map<String, Value>>(&self.arguments) {
            Ok(arguments) => {
                let request = Request::Call(tool.name.clone(), arguments.into());
                self.result = None;
                self.downloaded.clear();
                self.selected_audio = 0;
                self.action(request, "Waiting for the tool…");
            }
            Err(error) => self.status = format!("Arguments must be a JSON object. {error}"),
        }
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
        self.busy = false;
        match event {
            Event::Connected(Ok(tools)) => {
                self.connected = true;
                self.status = match tools.len() {
                    1 => "Connected. One tool available.".into(),
                    count => format!("Connected. {count} tools available."),
                };
                self.tools = tools;
                self.select_tool(0);
            }
            Event::Connected(Err(error)) => {
                self.disconnect();
                self.status = error;
            }
            Event::NeedsSignIn(challenge) => {
                self.disconnect();
                self.challenge = Some(challenge);
                self.status = "This server requires sign-in or an access token.".into();
            }
            Event::Browser(url) => {
                self.browser = Some(url);
                self.status = "Finish signing in in your browser…".into();
                self.busy = true;
            }
            Event::Result(Ok(result)) => {
                if !result.error && result.job_id.is_some() {
                    self.job_id = result.job_id.clone();
                }
                self.status = if result.error {
                    "The server reported a tool error".into()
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
            Event::Result(Err(error)) | Event::Downloaded(_, Err(error)) => self.status = error,
        }
        true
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
        Field::Token => panel.token.clone(),
        Field::Prompt => panel.prompt(),
        Field::Arguments => panel.arguments.clone(),
    }
}

pub(crate) fn set_text(panel: &mut Panel, field: Field, text: String) {
    let max = match field {
        Field::Url => 8_192,
        Field::Token => 16_384,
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
                panel.token.clear();
                panel.status = "Enter the access token for this server if required, then connect.".into();
            }
            panel.url = text;
            panel.challenge = None;
        }
        Field::Token => panel.token = text,
        Field::Arguments => panel.arguments = text,
        Field::Prompt => {
            if let Some(key) = panel.prompt_field().map(str::to_owned) {
                match serde_json::from_str::<Map<String, Value>>(&panel.arguments) {
                    Ok(mut args) => {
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
    Call(String, Value),
    Download(usize, media::Audio, PathBuf),
}

enum Event {
    Connected(Result<Vec<client::Tool>, String>),
    NeedsSignIn(oauth::Challenge),
    Browser(String),
    Result(Result<media::ResultInfo, String>),
    Downloaded(usize, Result<media::Download, String>),
}

impl Worker {
    fn spawn(url: String, token: String, challenge: Option<oauth::Challenge>) -> Result<Self, String> {
        let (send, commands) = mpsc::channel();
        let (events, recv) = mpsc::channel();
        std::thread::Builder::new()
            .name("Suno MCP".into())
            .spawn(move || {
                let credentials = if let Some(challenge) = challenge {
                    oauth::sign_in(
                        &url,
                        challenge,
                        |url| events.send(Event::Browser(url)).is_ok(),
                        || matches!(commands.try_recv(), Err(TryRecvError::Disconnected)),
                    )
                } else {
                    oauth::Credentials::manual(&token)
                };
                let credentials = match credentials {
                    Ok(credentials) => credentials,
                    Err(error) => {
                        let _ = events.send(Event::Connected(Err(error)));
                        return;
                    }
                };
                let anonymous = credentials.access.is_empty();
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
                        Request::Call(name, args) => {
                            Event::Result(client.call(&name, args).map(media::ResultInfo::new))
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
        if let Some(url) = self.state.suno.browser.take() {
            crate::help_links::open(&url);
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
            Act::Disconnect => panel.disconnect(),
            Act::Tool(index) => panel.select_tool(index),
            Act::ToolsPage(shift) => {
                let last = panel.tools.len().saturating_sub(1) / TOOLS_PER_PAGE;
                panel.page = panel.page.saturating_add_signed(isize::from(shift)).min(last);
            }
            Act::Call => panel.call(),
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
