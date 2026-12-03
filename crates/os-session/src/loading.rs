// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Project loading: an opened project's samples are decoded on worker threads, then its sampler channels get their
//! Lemon Sampler instances a few per frame (their played samples are built on build threads), then its plugin
//! channels and mixer effects start a few per frame, while a progress panel shows and the window takes no input.
//! Opening a sampler afterwards never waits for a file.
//!
// spec: ui/project-loading.md

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use os_engine::Sample;

/// Time spent starting instances per UI tick, so the window keeps painting the progress.
pub const HOST_BUDGET: std::time::Duration = std::time::Duration::from_millis(12);

enum SampleRead {
    Ready(Arc<Sample>),
    Missing,
    Unreadable(String),
}

pub struct Loading {
    /// Distinct sample files of the project's sampler channels, and how many are decoded.
    pub files: usize,
    pub decoded: usize,
    /// Sampler channels, and how many have their instance.
    pub rows: usize,
    pub hosted: usize,
    /// Plugin channels and filled mixer slots, and how many have started or failed (`App::loading_tick`).
    pub plugins: usize,
    pub plugins_done: usize,
    /// The samplers are all started: their played samples are being built (`lemon_sampler::pending_builds`), and the
    /// most that were waiting at once.
    pub builds: Option<usize>,
    /// What is happening now (file or channel name).
    pub label: String,
    rx: Receiver<(String, SampleRead)>,
    /// The threads decoding (`workers`).
    #[cfg_attr(not(any(test, feature = "test-util")), allow(dead_code))]
    pub workers: usize,
    /// Decodes kept alive until the instances took them (`os_engine::sample::load_shared` hands out live ones).
    held: Vec<Arc<Sample>>,
    unreadable_samples: Vec<String>,
    queue: Arc<Mutex<Vec<PathBuf>>>,
}

impl Loading {
    /// Starts decoding the sample files of `project`'s sampler channels on worker threads.
    pub fn start(st: &crate::settings_file::SettingsStore, project: &os_model::Project) -> Loading {
        let samplers: Vec<&os_model::Channel> = project.channels.iter().filter(|c| c.kind.is_sampler()).collect();
        // The paths Lemon Sampler opens (`plugins::sampler_state`), each once.
        let files: BTreeSet<String> = samplers
            .iter()
            .map(|c| crate::plugins::resolve_sample(st, c.sample_path.as_deref().unwrap_or("")))
            .filter(|p| !p.is_empty())
            .collect();
        let queue = Arc::new(Mutex::new(files.iter().rev().map(PathBuf::from).collect::<Vec<_>>()));
        let (tx, rx) = channel();
        let workers = workers(st, files.len());
        for _ in 0..workers {
            let (queue, tx) = (queue.clone(), tx.clone());
            std::thread::spawn(move || loop {
                let Some(path) = queue.lock().ok().and_then(|mut q| q.pop()) else { break };
                let sample = match os_engine::sample::load_shared(&path) {
                    Ok(sample) => SampleRead::Ready(sample),
                    Err(error) if path.is_file() => SampleRead::Unreadable(error.to_string()),
                    Err(_) => SampleRead::Missing,
                };
                let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                if tx.send((name, sample)).is_err() {
                    break;
                }
                os_clap::wake();
            });
        }
        let plugins = project.channels.iter().filter(|c| c.kind == os_model::ChannelKind::Plugin).count()
            + project.mixer.iter().map(|m| m.slots.iter().flatten().count()).sum::<usize>();
        lemon_sampler::set_deferred_builds(true);
        Loading {
            files: files.len(),
            decoded: 0,
            rows: samplers.len(),
            hosted: 0,
            plugins,
            plugins_done: 0,
            builds: None,
            label: String::new(),
            rx,
            workers,
            held: Vec::new(),
            unreadable_samples: Vec::new(),
            queue,
        }
    }

    /// The played samples still being built, once every instance has started: true when there are none left.
    pub fn builds_done(&mut self) -> bool {
        let left = lemon_sampler::pending_builds();
        let most = self.builds.unwrap_or(0).max(left);
        self.builds = Some(most);
        left == 0
    }

    fn builds_left(&self) -> usize {
        self.builds.map_or(0, |_| lemon_sampler::pending_builds())
    }

    /// Takes finished decodes; true when every file has been checked.
    pub fn decode_done(&mut self) -> bool {
        while let Ok((name, s)) = self.rx.try_recv() {
            self.decoded += 1;
            self.label = name;
            match s {
                SampleRead::Ready(sample) => self.held.push(sample),
                SampleRead::Unreadable(error) => self.unreadable_samples.push(error),
                SampleRead::Missing => {}
            }
        }
        self.decoded >= self.files
    }

    /// Progress 0..=1 over decoding, starting instances, starting plugins and building the played samples.
    pub fn progress(&self) -> f32 {
        let built = self.builds.map_or(0, |most| most - self.builds_left());
        let total = self.files + self.rows + self.plugins + self.builds.unwrap_or(0);
        if total == 0 {
            return 1.0;
        }
        (self.decoded + self.hosted + self.plugins_done.min(self.plugins) + built) as f32 / total as f32
    }

    /// The panel's text: the step and the item it is on.
    pub fn status(&self) -> String {
        if self.decoded < self.files {
            format!("Loading samples  {} / {}", self.decoded, self.files)
        } else if self.hosted < self.rows {
            format!("Starting samplers  {} / {}", self.hosted, self.rows)
        } else if self.builds.is_none() {
            format!("Starting plugins  {}", self.plugins_done)
        } else {
            format!("Preparing samples  {} left", self.builds_left())
        }
    }
}

/// Threads to decode `files` files on: General ▸ Advanced ▸ Threaded project sample loading on, up to 4 (as many as
/// the machine runs at once); off, one, a file at a time. Either way off the UI thread, behind the progress panel.
/// Spec: ui/settings-choices.md "Advanced: Fast sample preview, Auto keep long audio on disk, Threaded project sample
/// loading (2026-10-16)".
pub fn workers(st: &crate::settings_file::SettingsStore, files: usize) -> usize {
    let most = if st.check(&crate::prefs::THREADED_SAMPLE_LOADING) {
        std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4)
    } else {
        1
    };
    most.min(files)
}

impl Drop for Loading {
    /// A project opened or closed meanwhile: the workers stop after their current file. Samplers started from now on
    /// build their played sample as they start.
    fn drop(&mut self) {
        if let Ok(mut q) = self.queue.lock() {
            q.clear();
        }
        lemon_sampler::set_deferred_builds(false);
    }
}

/// Project loading on each tick (spec: ui/project-loading.md): samples decode on worker threads first, then the sampler
/// instances, the plugin channels and the mixer effects start a few per tick (`HOST_BUDGET`) so the progress panel keeps
/// moving. Without a loading project, new sampler rows are hosted at once (`None`). `Some(true)`: the project has just
/// finished loading; `Some(false)`: it is still loading.
pub fn tick(ses: &mut crate::session::Session, scanning: bool) -> Option<bool> {
    let Some(decoded) = ses.loading.as_mut().map(|l| l.decode_done()) else {
        sync_samplers(ses, None);
        return None;
    };
    let deadline = std::time::Instant::now() + HOST_BUDGET;
    // Then the plugin channels and mixer effects, under the same budget, then the samplers' played samples.
    if decoded && sync_samplers(ses, Some(deadline)) && host_plugins(ses, deadline, scanning) && ses.loading.as_mut().is_some_and(|l| l.builds_done()) {
        crate::project_plugins::report_unavailable(ses, crate::native::enabled());
        if let Some(mut loading) = ses.loading.take() {
            ses.missing.unreadable_samples = std::mem::take(&mut loading.unreadable_samples);
        }
        ses.samples.wait = false;
        return Some(true);
    }
    Some(false)
}

/// Every sampler channel is played and edited by Lemon Sampler (owner, 2026-10-10; spec: plugins/lemon-sampler.md §7):
/// a channel without an instance gets one, started from the channel's sample and envelopes. Without Lemon Sampler
/// (plugin not found) sampler channels keep the engine's own sample playback.
/// With a `deadline` it stops after the instance that passes it; returns whether every sampler row is done.
pub fn sync_samplers(ses: &mut crate::session::Session, deadline: Option<std::time::Instant>) -> bool {
    let Some(index) = ses.plugins.index_of(crate::plugins::LEMON_SAMPLER) else { return true };
    let mut added = false;
    let mut done = true;
    for row in 0..ses.project.channels.len() {
        let ch = &ses.project.channels[row];
        if !ch.kind.is_sampler() || ses.hosted_rows.contains(&row) || ses.plugins.sampler_failed.contains(&row) {
            continue;
        }
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            done = false;
            break;
        }
        let st = crate::plugins::sampler_state(&ses.settings, ch);
        if let Some(l) = &mut ses.loading {
            l.hosted += 1;
            l.label = ch.name.clone().unwrap_or_default();
        }
        match ses.plugins.create_with(row, index, Some(&st)) {
            Ok(_) => {
                ses.hosted_rows.push(row);
                added = true;
                // A channel just added (ADD ▸ Lemon Sampler): its window is about to open (spec:
                // ui/settings-choices.md "Miscellaneous: naming, detached plugins and startup").
                if ses.pending_open == Some(row) {
                    ses.plugins.added(&ses.settings, row);
                }
            }
            Err(e) => {
                ses.plugins.sampler_failed.push(row);
                ses.touched.views.push(crate::session::View::Message(format!("Lemon Sampler: {e}")));
            }
        }
    }
    if added {
        ses.transport.set_instruments(ses.plugins.instruments());
        ses.dirty = true;
    }
    done
}

/// Starts the opened project's plugin channels and mixer effects until `deadline` (`project_plugins::sync_wrapped`
/// and the other hosts stop after the instance that passes it): true when none is left to start. `scanning`: a plugin
/// scan is running (`project_plugins::host_native`).
fn host_plugins(ses: &mut crate::session::Session, deadline: std::time::Instant, scanning: bool) -> bool {
    ses.plugins.host_deadline = Some(deadline);
    ses.plugins.host_more = false;
    crate::project_plugins::sync_effects(ses);
    crate::project_plugins::sync_wrapped(ses);
    crate::osc3::sync_osc3(ses);
    crate::citrus::sync_citrus(ses);
    crate::smith::sync_smith(ses);
    crate::slicer::sync_slicer(ses);
    crate::drums::sync_drums(ses);
    crate::soundfont::sync_soundfont(ses);
    if crate::native::enabled() {
        crate::project_plugins::host_native(ses, scanning);
    }
    ses.plugins.host_deadline = None;
    let samplers = ses.hosted_rows.iter().filter(|&&r| ses.project.channels.get(r).is_some_and(|c| c.kind.is_sampler())).count();
    let done = (ses.plugins.hosted.len() + ses.plugins.wrap_failed.len() + ses.plugins.fx_failed.len() + ses.plugins.native_failed.len()).saturating_sub(samplers);
    let more = ses.plugins.host_more;
    if let Some(l) = &mut ses.loading {
        l.label.clear();
        l.plugins_done = done;
        // Plugins no host plays (FL's own effects without a recreation) are not waited for.
        if !more {
            l.plugins = done;
        }
    }
    !more
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_imported_aiff_sampler_sustains_its_forward_loop_after_native_reopen() {
        use crate::{plugins::Plugins, project_io, session::Session};
        use os_engine::{Engine, PlayMode};
        use os_model::{ChannelSound, Note, Pattern, Project};

        fn chunk(form: &mut Vec<u8>, id: &[u8; 4], data: &[u8]) {
            form.extend(id);
            form.extend((data.len() as u32).to_be_bytes());
            form.extend(data);
            if data.len() % 2 != 0 {
                form.push(0);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("Sustain.aiff");
        let mut media = b"FORM\0\0\0\0AIFF".to_vec();
        // Mono, 2048 frames, 16 bits, 48000 Hz in the AIFF 80-bit extended representation.
        chunk(&mut media, b"COMM", &[0, 1, 0, 0, 8, 0, 0, 16, 0x40, 0x0e, 0xbb, 0x80, 0, 0, 0, 0, 0, 0]);
        let mut pcm = vec![0; 8];
        for frame in 0..2048 {
            let value: i16 = match frame {
                0..512 => 16384,
                512..1024 => 8192,
                _ => -16384,
            };
            pcm.extend(value.to_be_bytes());
        }
        chunk(&mut media, b"SSND", &pcm);
        // Sustain mode 1 names marker 3 as the start and marker 7 as the exclusive end.
        chunk(&mut media, b"INST", &[60, 0, 0, 127, 1, 127, 0, 0, 0, 1, 0, 3, 0, 7, 0, 0, 0, 0, 0, 0]);
        let mut markers = 2u16.to_be_bytes().to_vec();
        markers.extend([0, 3, 0, 0, 2, 0, 1, b'A']);
        markers.extend([0, 7, 0, 0, 4, 0, 2, b'B', b'C', 0]);
        chunk(&mut media, b"MARK", &markers);
        let form_len = (media.len() - 8) as u32;
        media[4..8].copy_from_slice(&form_len.to_be_bytes());
        std::fs::write(&audio, &media).unwrap();

        let mut project = crate::projects::test_project();
        project.channels.truncate(3);
        project.tempo = Some(120.0);
        project.patterns.clear();
        let flags = [ChannelSound::USE_LOOP, 0, ChannelSound::USE_LOOP | ChannelSound::KEEP_ON_DISK];
        for (row, flags) in flags.into_iter().enumerate() {
            let channel = &mut project.channels[row];
            channel.mixer_track = 0;
            channel.sample_path = Some(audio.to_str().unwrap().to_owned());
            channel.sound.declick = 0;
            channel.sound.sampler_flags = Some(flags);
            project.patterns.push(Pattern {
                number: row as u16 + 1,
                notes: vec![Note { key: 60, length: 96, ..Note::step(row as u16, 0) }],
                ..Pattern::default()
            });
        }
        let imported = dir.path().join("Sampler loops.flp");
        let mut flp = os_flp::project::create(&project).unwrap();
        os_flp::project::apply(&project, &mut flp).unwrap();
        let original = flp.to_bytes().unwrap();
        std::fs::write(&imported, &original).unwrap();

        let open = |path: &std::path::Path| {
            let mut ses = Session::new(Project::default(), crate::transport::Transport::new(None),
                crate::settings_file::SettingsStore::memory());
            ses.plugins = Plugins::builtins();
            ses.plugins.set_rate(48000);
            project_io::open_headless(&mut ses, path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while tick(&mut ses, false) == Some(false) {
                assert!(std::time::Instant::now() < deadline, "project load timed out");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(ses.hosted_rows.len(), 3);
            assert_eq!(ses.project.channels.iter().map(|c| c.sound.sampler_flags.unwrap()).collect::<Vec<_>>(), flags);
            ses
        };
        let render = |s: &Session, pattern| {
            let mut library = crate::transport::host_library(None);
            Engine::with_instruments(&s.project, &mut library, 48000, PlayMode::Pattern(pattern),
                &s.plugins.instruments()).render_all(512)
        };
        let mut session = open(&imported);
        let first = render(&session, 1);
        let one_shot = render(&session, 2);
        let disk = render(&session, 3);
        let held = 8000..16000;
        let min = |pcm: &[f32]| pcm[held.clone()].iter().copied().fold(f32::INFINITY, f32::min);
        eprintln!("AIFF held-window minima: RAM {}, disk {}, loop disabled {}", min(&first), min(&disk), min(&one_shot));
        assert!(one_shot[1200..1800].iter().any(|v| *v > 0.01), "the one-shot control must decode the same sample");
        assert!(one_shot[2400..3000].iter().any(|v| *v < -0.01), "the one-shot must play past the sustain marker");
        assert!(one_shot[held.clone()].iter().all(|v| *v == 0.0));
        assert!(min(&first) > 0.01 && min(&disk) > 0.01, "the held note should repeat only the positive sustain region");
        assert!([&first, &disk].into_iter().all(|pcm| pcm[56000..64000].iter().all(|v| *v == 0.0)),
            "the loop must stop after the note ends at frame 24000");
        assert_eq!(lemon_sampler::source_info(&audio).1.file_loop, Some((512, 1023)));
        let native = dir.path().join("Sampler loops.lemon");
        let (saved, message) = project_io::save(&mut session, &native);
        assert!(saved.is_ok(), "{message}");
        drop(session);
        let reopened = open(&native);
        assert_eq!(render(&reopened, 1), first);
        assert_eq!(render(&reopened, 2), one_shot);
        assert_eq!(render(&reopened, 3), disk);
        assert_eq!(std::fs::read(imported).unwrap(), original);
        assert_eq!(std::fs::read(audio).unwrap(), media);
    }

    #[test]
    fn a_reopened_realtime_sampler_starts_at_its_looped_offset() {
        use crate::{plugins::Plugins, project_io, session::Session};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::{Note, Pattern, stretch_mode};
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("lemon-realtime-offset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let mut project = crate::projects::test_project();
        project.channels.truncate(2);
        project.tempo = Some(120.0);
        project.patterns.clear();
        for (row, tail) in [[0.0, 0.0], [0.7, -0.4]].into_iter().enumerate() {
            let path = dir.join(format!("Loop {row}.wav"));
            let frames = 1 << 20;
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            os_engine::wav::write_f32_stereo_header_with_trailing_bytes(&mut file, 48000, frames, 68).unwrap();
            for i in 0..frames {
                let stereo = if (1024..1088).contains(&i) {
                    let phase = (i - 1024) as f32 * std::f32::consts::TAU / 64.0;
                    [0.25 * phase.sin(), 0.125 * phase.cos()]
                } else if i >= 1088 {
                    tail
                } else {
                    [0.0; 2]
                };
                for v in stereo { file.write_all(&v.to_le_bytes()).unwrap(); }
            }
            file.write_all(b"smpl").unwrap();
            file.write_all(&60u32.to_le_bytes()).unwrap();
            for v in [0u32, 0, 20833, 60, 0, 0, 0, 1, 0, 0, 0, 1024, 1087, 0, 0] {
                file.write_all(&v.to_le_bytes()).unwrap();
            }
            file.flush().unwrap();
            let ch = &mut project.channels[row];
            ch.mixer_track = 0;
            ch.sample_path = Some(path.to_string_lossy().into_owned());
            ch.sound.start_offset_bits = 0.875f64.to_bits();
            ch.sound.set_stretch_multiplier(1.5);
            ch.sound.stretch[3] = stretch_mode::STRETCH as u32;
            project.patterns.push(Pattern { number: row as u16 + 1,
                notes: vec![Note { key: 60, length: 48, ..Note::step(row as u16, 0) }], ..Default::default() });
        }
        let session = |project, rate| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), settings.clone());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(rate);
            s
        };
        let mut s = session(project, 48000);
        let native = dir.join("Looped start offset.lemon");
        let before = s.project.clone();
        project_io::write_in(&mut s, &native, before, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&native).unwrap();
        assert!(reopened.channels.iter().all(|ch| ch.sound.start_offset() == 0.875 && ch.sound.stretch_mode() == stretch_mode::STRETCH));
        let measured: Vec<_> = [44100, 48000].into_iter().map(|rate| {
            let mut r = session(reopened.clone(), rate);
            assert!(sync_samplers(&mut r, None));
            assert_eq!(r.hosted_rows.len(), 2);
            let render = |pattern| Engine::with_instruments(&r.project, &mut SampleLibrary::default(), rate,
                PlayMode::Pattern(pattern), &r.plugins.instruments()).render_all(512);
            let a = render(1);
            let b = render(2);
            let window = &a[..8192];
            let rms = (window.iter().map(|v| v * v).sum::<f32>() / window.len() as f32).sqrt();
            let delta = window.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
            (rate, rms, delta)
        }).collect();
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        for &(rate, rms, delta) in &measured {
            eprintln!("Hosted Loop/Stretch offset at {rate} Hz: loop RMS {rms}, outside-loop difference {delta}");
        }
        assert!(measured.iter().all(|&(_, rms, delta)| rms > 0.03 && delta < 1e-7), "only the shared loop should sound");
    }

    #[test]
    fn reopened_disk_audio_clip_ends_at_its_non_bleeding_trim() {
        use crate::{plugins::Plugins, project_io, session::Session};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::ChannelSound;

        let dir = std::env::temp_dir().join(format!("lemon-disk-trim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("Sound after trim.wav");
        let audio: Vec<_> = (0..24000).flat_map(|frame| {
            let value = match frame {
                0..6000 => (frame as f32 * 0.08).sin() * 0.25,
                6000..12000 => 0.0,
                _ => 0.75,
            };
            [value, -value]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wav).unwrap(), 48000, &audio).unwrap();
        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut s = session(crate::projects::empty_project(&crate::settings_file::SettingsStore::memory()));
        let clip = crate::edit::playlist::add_audio_clip_on(&mut s, wav.to_str().unwrap(), 0, 0, Some(0), None).unwrap();
        let row = s.project.channels.len() - 1;
        let render_rate = 48000;
        let save = dir.join("Sound after trim.lemon");
        let before = s.project.clone();
        project_io::write_in(&mut s, &save, before, Vec::new(), project_io::WriteKind::Project, &mut |snapshot| {
            snapshot.tempo = Some(120.0);
            snapshot.channels[row].sound.declick = 0;
            let length = u32::from(snapshot.ppq) / 2;
            let placed = &mut snapshot.arrangements[0].clips[clip];
            placed.length = length;
            placed.window = Some((0.0, 250.0));
            let silent = os_model::Clip { id: os_model::Id::NONE, position: length, muted: true, ..*placed };
            snapshot.arrangements[0].clips.push(silent);
        }).0.unwrap();
        let (_, reopened, _) = project_io::read(&save).unwrap();
        assert_eq!(reopened.arrangements[0].clips[clip].window, Some((0.0, 250.0)));
        assert_ne!(reopened.channels[row].sound.sampler_flags.unwrap() & ChannelSound::KEEP_ON_DISK, 0);
        let mut r = session(reopened);
        let render = |s: &mut Session| {
            assert!(sync_samplers(s, None));
            assert!(s.hosted_rows.contains(&row));
            s.plugins.set_offline(true);
            Engine::with_instruments(&s.project, &mut SampleLibrary::default(), render_rate, PlayMode::Song, &s.plugins.instruments()).render_all(512)
        };
        let disk = render(&mut r);
        let mut ram_project = r.project.clone();
        *ram_project.channels[row].sound.sampler_flags.as_mut().unwrap() &= !ChannelSound::KEEP_ON_DISK;
        let mut ram = session(ram_project);
        let from_ram = render(&mut ram);
        let peak = |audio: &[f32]| audio.iter().map(|v| v.abs()).fold(0.0, f32::max);
        let (disk_end, ram_end) = (peak(&disk[24000..25000]), peak(&from_ram[24000..25000]));
        drop(ram);
        drop(r);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("Trimmed Song close at 48 kHz: RAM peak {ram_end}, disk peak {disk_end}");
        assert!(peak(&disk[..10000]) > 0.05 && ram_end < 1e-7);
        assert!(disk_end < 1e-7 && disk == from_ram, "Keep on disk must respect the same trim as memory: {disk_end}, {ram_end}");
    }
}

