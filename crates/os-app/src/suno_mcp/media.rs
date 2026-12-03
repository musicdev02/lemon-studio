// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::client;

const MAX_MEDIA_BYTES: usize = 256 * 1024 * 1024;
const MAX_PCM_FRAMES: usize = 32 * 1024 * 1024;
const MAX_AUDIO_ITEMS: usize = 32;

#[derive(Clone, PartialEq)]
enum Source {
    Remote(Arc<str>),
    Inline(Arc<str>),
    Resource(Arc<str>),
}

#[derive(Clone)]
pub(crate) struct Audio {
    pub title: String,
    source: Source,
}

/// Provider-specific shapes apply only to these names. Other servers keep generic MCP result handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProviderTool {
    Create,
    Wait,
    Export,
    Generic,
}

impl ProviderTool {
    pub fn of(name: &str) -> Self {
        match name {
            "audio-create" => Self::Create,
            "audio-wait" => Self::Wait,
            "audio-download" => Self::Export,
            _ => Self::Generic,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Clip {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<String>,
}

pub(super) fn clip_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty() && id.len() <= 512 && id.trim() == *id && !id.chars().any(char::is_control)
    })
}

pub(crate) struct ResultInfo {
    pub error: bool,
    pub text: String,
    pub audio: Vec<Audio>,
    pub job_id: Option<Value>,
    pub clips: Vec<Clip>,
}

pub(crate) struct Download {
    pub path: PathBuf,
    pub seconds: f64,
}

impl ResultInfo {
    #[cfg(test)]
    pub fn new(value: Value) -> Self {
        Self::for_tool(ProviderTool::Generic, value, None)
    }

    pub(super) fn for_tool(tool: ProviderTool, value: Value, title: Option<&str>) -> Self {
        let mut result = Self {
            error: value["isError"] == true, text: String::new(), audio: Vec::new(), job_id: None, clips: Vec::new(),
        };
        result.collect_provider(tool, &value, title);
        if let Some(structured) = value.get("structuredContent") {
            result.collect_provider(tool, structured, title);
        }
        if let Some(content) = value["content"].as_array() {
            for item in content {
                if let Some(text) = item["text"].as_str() {
                    if result.text.len() < 16_384 {
                        if !result.text.is_empty() {
                            result.text.push('\n');
                        }
                        result.text.extend(text.chars().take(4_096));
                    }
                    if let Ok(inner) = serde_json::from_str::<Value>(text) {
                        result.collect_provider(tool, &inner, title);
                        result.collect(&inner, title, 0);
                    } else {
                        for url in text.split_whitespace().filter_map(audio_link) {
                            result.add(title, Source::Remote(Arc::from(url)));
                        }
                    }
                }
            }
        }
        if result.text.is_empty() {
            let readable = value.get("structuredContent").unwrap_or(&value);
            let ids: Vec<_> = ["taskId", "task_id", "jobId", "status", "message"]
                .into_iter()
                .filter_map(|key| readable[key].as_str().map(|text| format!("{key}: {}", short(text))))
                .collect();
            result.text = ids.join("\n");
        }
        result.collect(&value, title, 0);
        if result.text.is_empty() {
            if let Some(id) = &result.job_id {
                result.text = format!("Task ID {id}");
            }
        }
        if result.text.is_empty() && !result.clips.is_empty() {
            result.text = result.clips.iter().map(|clip| {
                format!("{}  {}  {}", clip.id, clip.title.as_deref().unwrap_or(""), clip.status.as_deref().unwrap_or(""))
            }).collect::<Vec<_>>().join("\n");
        }
        result
    }

    fn collect_provider(&mut self, tool: ProviderTool, value: &Value, title: Option<&str>) {
        if self.error || tool == ProviderTool::Generic {
            return;
        }
        for data in std::iter::once(value).chain(value.get("data").filter(|value| value.is_object())) {
            match tool {
                ProviderTool::Create => {
                    for id in data["clip_ids"].as_array().into_iter().flatten().take(MAX_AUDIO_ITEMS).filter_map(clip_id) {
                        merge_clip(&mut self.clips, Clip { id: id.into(), title: None, status: None });
                    }
                }
                ProviderTool::Wait => {
                    for item in data["clips"].as_array().into_iter().flatten().take(MAX_AUDIO_ITEMS) {
                        let Some(id) = clip_id(&item["id"]) else { continue };
                        let label = |name: &str| item[name].as_str().map(short).filter(|s| !s.trim().is_empty());
                        merge_clip(&mut self.clips, Clip { id: id.into(), title: label("title"), status: label("status") });
                    }
                }
                ProviderTool::Export => {
                    if let Some(url) = data["url"].as_str().filter(|url| client::uri(url).is_ok()) {
                        // An explicitly requested export may return a signed URL without a filename.
                        // The download worker still validates the audio header and decodes the body.
                        let title = data["title"].as_str().or(title);
                        self.add(title, Source::Remote(Arc::from(url)));
                    }
                }
                ProviderTool::Generic => {}
            }
        }
    }

    fn add(&mut self, title: Option<&str>, source: Source) {
        if self.audio.len() >= MAX_AUDIO_ITEMS || self.audio.iter().any(|audio| audio.source == source) {
            return;
        }
        let title = title.filter(|s| !s.is_empty()).map_or_else(|| format!("Audio {}", self.audio.len() + 1), short);
        self.audio.push(Audio { title, source });
    }

    fn collect(&mut self, value: &Value, title: Option<&str>, depth: usize) {
        if depth > 12 || self.audio.len() == MAX_AUDIO_ITEMS {
            return;
        }
        match value {
            Value::Array(items) => {
                for item in items.iter().take(256) {
                    self.collect(item, title, depth + 1);
                }
            }
            Value::Object(values) => {
                let title = value["title"].as_str().or_else(|| value["name"].as_str()).or(title);
                let audio_mime = value["mimeType"].as_str().is_some_and(|mime| mime.starts_with("audio/"));
                let linked = value["type"] == "resource_link" && audio_mime;
                if linked {
                    if let Some(uri) =
                        value["uri"].as_str().filter(|uri| uri.len() <= 8_192 && url::Url::parse(uri).is_ok())
                    {
                        self.add(title, Source::Resource(Arc::from(uri)));
                    }
                }
                if value["type"] == "audio" || audio_mime {
                    if let Some(data) = value["data"].as_str().or_else(|| value["blob"].as_str()) {
                        self.add(title, Source::Inline(Arc::from(data)));
                    }
                }
                for (key, value) in values {
                    if self.job_id.is_none()
                        && job_field(key)
                        && (value.as_str().is_some_and(|id| !id.is_empty() && id.len() <= 512)
                            || value.is_i64()
                            || value.is_u64())
                    {
                        self.job_id = Some(value.clone());
                    }
                    let key: String =
                        key.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
                    if let Some(url) = value.as_str().filter(|s| s.starts_with("http://") || s.starts_with("https://"))
                    {
                        let is_audio =
                            matches!(key.as_str(), "audiourl" | "streamaudiourl" | "downloadurl" | "mp3url" | "wavurl")
                                || audio_mime && matches!(key.as_str(), "url" | "uri")
                                || audio_link(url).is_some();
                        if is_audio && !(linked && key == "uri") && client::uri(url).is_ok() {
                            self.add(title, Source::Remote(Arc::from(url)));
                        }
                    } else if value.is_array() || value.is_object() {
                        self.collect(value, title, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn merge_clip(clips: &mut Vec<Clip>, update: Clip) {
    if let Some(current) = clips.iter_mut().find(|clip| clip.id == update.id) {
        if update.title.is_some() {
            current.title = update.title;
        }
        if update.status.is_some() {
            current.status = update.status;
        }
    } else if clips.len() < MAX_AUDIO_ITEMS {
        clips.push(update);
    }
}

pub(super) fn job_field(key: &str) -> bool {
    let key: String = key.chars().filter(|ch| ch.is_ascii_alphanumeric()).map(|ch| ch.to_ascii_lowercase()).collect();
    matches!(key.as_str(), "taskid" | "jobid" | "generationid" | "requestid")
}

fn audio_link(text: &str) -> Option<&str> {
    let text = text.trim_matches(['(', ')', '[', ']', '<', '>', '"', '\'', ',', '.']);
    let uri = client::uri(text).ok()?;
    crate::browser_index::is_audio_file(uri.path()).then_some(text)
}

fn short(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).take(256).collect()
}

impl Audio {
    pub fn resolve(mut self, client: &mut client::Client) -> Result<Self, String> {
        let Source::Resource(uri) = &self.source else { return Ok(self) };
        let result = client.resource(uri)?;
        let blob = result["contents"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|content| {
                let matches = content["uri"].as_str() == Some(uri.as_ref());
                matches.then(|| content["blob"].as_str()).flatten()
            })
            .ok_or("The server did not return audio for the selected MCP resource")?;
        self.source = Source::Inline(Arc::from(blob));
        Ok(self)
    }

    pub fn download(self, directory: &Path) -> Result<Download, String> {
        let mut input: Box<dyn Read> = match self.source {
            Source::Inline(data) if data.len() <= MAX_MEDIA_BYTES * 4 / 3 + 4 => {
                let bytes = STANDARD.decode(data.as_bytes()).map_err(|_| "The server returned invalid inline audio")?;
                Box::new(Cursor::new(bytes))
            }
            Source::Inline(_) => return Err("The audio is too large".into()),
            Source::Resource(_) => return Err("This audio first needs to be read from the MCP server".into()),
            Source::Remote(url) => {
                let uri = client::uri(&url)?;
                // Audio URLs are independently signed or public. Never forward the MCP access token.
                let agent = client::agent(&uri, 180, 5);
                let response = agent.get(url.as_ref()).call().map_err(client::network_error)?;
                Box::new(response.into_body().into_reader())
            }
        };
        let mut header = [0u8; 12];
        input.read_exact(&mut header).map_err(|_| "The response is too short to contain audio")?;
        let ext = audio_extension(&header).ok_or("The response is not a supported audio file")?;
        std::fs::create_dir_all(directory).map_err(|e| format!("Could not prepare the audio folder: {e}"))?;
        let mut staged = tempfile::Builder::new()
            .prefix(".suno-")
            .suffix(&format!(".{ext}"))
            .tempfile_in(directory)
            .map_err(|e| format!("Could not open a download file: {e}"))?;
        let (size, hash) = stage_audio(Cursor::new(header).chain(input), staged.as_file_mut())?;
        staged.as_file().sync_all().map_err(|e| format!("Could not write the audio: {e}"))?;
        let stem: String =
            self.title.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' ')).take(60).collect();
        let path = directory.join(format!("{}-{}.{ext}", stem.trim().trim_matches(['-', '_']), &hash[..16]));
        let seconds = {
            use os_engine::sample::{SampleError, load_bounded};
            let sample = load_bounded(staged.path(), MAX_PCM_FRAMES).map_err(|error| match error {
                SampleError::Decode { message, .. } => format!("Could not decode the downloaded audio. {message}"),
                SampleError::Io { source, .. } => format!("Could not read the downloaded audio. {source}"),
            })?;
            if sample.frames() == 0 || sample.rate == 0 {
                return Err("The downloaded audio is empty".into());
            }
            sample.frames() as f64 / f64::from(sample.rate)
        };
        if let Err(error) = staged.persist_noclobber(&path) {
            if error.error.kind() != std::io::ErrorKind::AlreadyExists
                || path.is_symlink()
                || !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == size as u64)
                || !std::fs::File::open(&path).is_ok_and(|file| {
                    stage_audio(file, std::io::sink()).is_ok_and(|candidate| candidate == (size, hash))
                })
            {
                return Err(format!("Could not save the audio: {}", error.error));
            }
        }
        Ok(Download { path, seconds })
    }
}

fn stage_audio(mut input: impl Read, mut output: impl Write) -> Result<(usize, String), String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut size = 0;
    loop {
        let count = input.read(&mut buffer).map_err(|_| "Could not read the downloaded audio")?;
        if count == 0 {
            return Ok((size, format!("{:x}", digest.finalize())));
        }
        size += count;
        if size > MAX_MEDIA_BYTES {
            return Err("The audio is too large".into());
        }
        let chunk = &buffer[..count];
        output.write_all(chunk).map_err(|e| format!("Could not write the audio: {e}"))?;
        digest.update(chunk);
    }
}

fn audio_extension(data: &[u8]) -> Option<&'static str> {
    if (data.starts_with(b"RIFF") || data.starts_with(b"RF64")) && data.get(8..12) == Some(b"WAVE") {
        Some("wav")
    } else if data.starts_with(b"ID3")
        || data.starts_with(&[0xff]) && data.get(1).is_some_and(|byte| byte & 0xe0 == 0xe0)
    {
        Some("mp3")
    } else if data.starts_with(b"fLaC") {
        Some("flac")
    } else if data.starts_with(b"OggS") {
        Some("ogg")
    } else if data.starts_with(b"FORM") && matches!(data.get(8..12), Some(b"AIFF" | b"AIFC")) {
        Some("aiff")
    } else if data.get(4..8) == Some(b"ftyp") {
        Some("m4a")
    } else {
        None
    }
}
