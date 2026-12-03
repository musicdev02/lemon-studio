<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/logo-light.png">
  <img alt="Lemon Studio" src="docs/assets/logo-light.png" width="520">
</picture>

<p>A free and open-source digital audio workstation, written in Rust, for Windows, Linux and macOS.</p>

<p>
  <a href="https://github.com/ItsAlphaNeon/Lemon-Studio/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/ItsAlphaNeon/Lemon-Studio/ci.yml?branch=main&style=flat-square&label=CI"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue?style=flat-square"></a>
  <img alt="Status: beta" src="https://img.shields.io/badge/status-beta-80c8ff?style=flat-square">
  <a href="https://discord.gg/yC2uCuGs3M"><img alt="Discord" src="https://img.shields.io/badge/discord-join_the_server-5865f2?style=flat-square&logo=discord&logoColor=white"></a>
</p>

<p>
  <a href="https://getlemonstudio.app/"><b>Website</b></a> ·
  <a href="https://github.com/tomasedisonn80/LM-STUDIO/releases/tag/codex-dex-beta-1835fc5a"><b>Download</b></a> ·
  <a href="https://getlemonstudio.app/wiki/"><b>Wiki</b></a> ·
  <a href="https://discord.gg/yC2uCuGs3M"><b>Discord</b></a>
</p>

<br>

<img alt="Lemon Studio with a song in the arranger, the instrument rack and the piano roll open" src="docs/assets/screenshot.webp" width="900">

</div>

---

## What is Lemon Studio?

Lemon Studio is a pattern-based music production program. You build patterns in the instrument rack and piano roll, lay
them out as a song in the arranger, and mix them in the mixer. It comes with its own instruments and effects, and it
loads your CLAP, VST3 and VST2 plugins.

> [!NOTE]
> **The `codex-dex` branch is in beta.** It is ready for testing everyday production workflows. Greyed-out controls
> indicate features still in development. Keep backups of projects you use with the beta.

## Features

- **Instrument rack.** Click steps to make a beat, with per-instrument loops, swing and mini piano rolls.
- **Piano roll.** Draw notes, edit velocity and other controls in lanes, and quantize, chop, strum, arpeggiate or
  randomize them.
- **Arranger.** Paint pattern, audio and automation clips, mark sections, keep several arrangements in one project, and
  launch clips live in performance mode.
- **Mixer.** Use up to 500 inserts, stack effects in slots, feed sidechains and build parallel stereo paths in a
  Container. Plugin delay compensation keeps paths in time.
- **Automation.** Automate instrument, mixer and plugin controls with clips, or record your moves into a pattern.
- **Recording and audio editing.** Record notes and audio, and edit audio in Tesla, the built-in audio editor.
- **Time stretching.** Fit samples and audio clips to the project's tempo.
- **Export.** Render the song, a pattern or stems to WAV, FLAC, MP3 and OGG at once. MIDI files import and export too.
- **MIDI controllers.** Link knobs, faders and plugin controls to your hardware with MIDI learn.
- **Themes.** Pick from 25 built-in themes or make your own.

<table>
  <tr>
    <td width="50%"><a href="docs/assets/screenshot-instrument-rack.webp"><img alt="The instrument rack: a column of named instruments, each with a row of steps" src="docs/assets/screenshot-instrument-rack.webp"></a></td>
    <td width="50%"><a href="docs/assets/screenshot-piano-roll.webp"><img alt="The piano roll with a melody over chords, and a velocity lane below" src="docs/assets/screenshot-piano-roll.webp"></a></td>
  </tr>
  <tr>
    <td align="center"><sub>Instrument rack</sub></td>
    <td align="center"><sub>Piano roll</sub></td>
  </tr>
  <tr>
    <td width="50%"><a href="docs/assets/screenshot-arranger.webp"><img alt="The arranger holding a 64-bar song of pattern, audio and automation clips under section markers" src="docs/assets/screenshot-arranger.webp"></a></td>
    <td width="50%"><a href="docs/assets/screenshot-mixer.webp"><img alt="The mixer with named tracks, faders and a column of effect slots for the selected track" src="docs/assets/screenshot-mixer.webp"></a></td>
  </tr>
  <tr>
    <td align="center"><sub>Arranger</sub></td>
    <td align="center"><sub>Mixer</sub></td>
  </tr>
</table>

### Built-in plugins

Lemon Studio has 31 plugins built in. Its instruments and effects also ship as free VST3 and CLAP plugins for other
DAWs. The [catalogue](https://getlemonstudio.app/instruments-and-effects/) describes the standalone plugins.

| Kind | Plugins |
|---|---|
| Instruments | Lemon Sampler, Lemon Trio, Citrus, Smith, Lemon Slicer, Lemon Drum Sampler, Lemon SoundFont Player |
| Effects | Lemon Parametric EQ, Lemon Limiter, Lemon Reverb, Lemon Delay, Lemon Chorus, Lemon Flanger, Lemon Phaser, Lemon Filter, Lemon Vocoder, Lemon Soft Clipper, Lemon Fast Distortion, Lemon Transient Processor, Lemon Balance, Lemon Stereo Enhancer, Lemon Stereo Shaper, Pulp Filter, Press, Lemon Drop |
| Controllers | Lemon Peak Controller, Lemon Formula Controller, Lemon Control Surface |
| Tools | Tesla, Lemon MIDI Out, Lemon Container |

### Project files

Lemon Studio saves projects as `.lemon` files and can convert `.flp` projects saved by FL Studio 10 and later.
It saves the conversion to a separate file, preserves unrecognized project data, and reports missing media,
unsupported FL plugins and files it cannot open. Keep the source project and its samples alongside the conversion.
[Project files](https://getlemonstudio.app/wiki/reference/project-files/)

## Status

✅ works · 🚧 partly works

| Area | Status | Coverage |
|---|:---:|---|
| Instrument rack | ✅ | Step sequencing, channel loops, arpeggio, echo, gate, time shift, tracking, layers and pattern groups |
| Piano roll | ✅ | Note colors and properties, scales, chords, note tools and release velocity on compatible instruments |
| Arranger | ✅ | Variable meter, per-clip pitch, pan and reverse, track heights and plugin-aware consolidation and stems |
| Mixer and routing | ✅ | Up to 500 inserts, eight layouts, sends, sidechains and parallel stereo Containers |
| Plugin hosting | ✅ | CLAP, VST3 and VST2 with multi-output instruments |
| Built-in plugins | ✅ | Slicer stretching, drum pad buses and envelopes, Vocoder controls, EQ audition and SoundFont sends |
| Automation | ✅ | Editable clip targets, Control Surface, controller links, recorded gestures and an event editor |
| Recording | ✅ | Mixer and Quick Record audio, loop takes, range comping and playlist punch markers |
| Audio editing (Tesla) | ✅ | |
| Time stretching | ✅ | |
| Audio and MIDI export | ✅ | |
| MIDI controllers and sync | ✅ | |
| Project files | ✅ | Native saves and FLP conversion with import diagnostics |
| Undo | ✅ | Project-wide history, grouped step graph edits and recording file restoration |
| Settings and themes | ✅ | Live theme controls, sampler quality, display and browser settings and external audio editor integration |

See the supported formats, plugin capabilities and platform limits in [docs/status.md](docs/status.md).

## Get Lemon Studio

| System | You need | Audio |
|---|---|---|
| Windows | Windows 10 or 11, x64 | WASAPI, ASIO |
| Linux | x64, on X11, or on Wayland through XWayland | PulseAudio or PipeWire, ALSA, JACK |
| macOS | macOS 11 or newer. Downloads are for Apple silicon | Core Audio |

The CI workflow covers Windows, Linux and macOS.

### Download

Install Lemon Studio 0.0.1 beta manually from the `codex-dex` release. The Linux build passed recording,
recovery, and export checks. The Windows and Apple silicon macOS packages passed platform startup checks.

| Platform | Download |
|---|---|
| Windows x64 | [LemonStudio.exe](https://github.com/tomasedisonn80/LM-STUDIO/releases/download/codex-dex-beta-1835fc5a/LemonStudio.exe) |
| macOS Apple silicon | [App ZIP](https://github.com/tomasedisonn80/LM-STUDIO/releases/download/codex-dex-beta-1835fc5a/LemonStudio-0.0.1-macos-aarch64.zip) |
| Linux x64 | [LemonStudio.AppImage](https://github.com/tomasedisonn80/LM-STUDIO/releases/download/codex-dex-beta-1835fc5a/LemonStudio.AppImage) |

[SHA-256 checksums](https://github.com/tomasedisonn80/LM-STUDIO/releases/download/codex-dex-beta-1835fc5a/SHA256SUMS)

### Build from source

You need [Rust](https://rustup.rs/) (stable, 1.89 or newer) and a few system packages. The
[build guide](https://getlemonstudio.app/wiki/reference/build-from-source/) lists them for each system, and also shows how
to install Lemon Studio with its icon and menu entry.

```bash
git clone https://github.com/ItsAlphaNeon/Lemon-Studio.git
cd Lemon-Studio
cargo run -p lemonstudio --release
```

The first run takes a while. It also builds Lemon Studio's plugins and installs them as VST3 and CLAP plugins for your
other DAWs. A copy built from source never updates itself: to update it, run `git pull` and build it again.

To install it as `lemonstudio` in Cargo's `bin` folder, run `cargo install --path crates/lemonstudio`. If you installed
it from `crates/os-app` before it moved, add `--force` once to replace that copy.

### Learn to use it

Start with the [getting started guide](https://getlemonstudio.app/wiki/getting-started/), or look something up in the
[wiki](https://getlemonstudio.app/wiki/).

## Plans

### The first upstream alpha

✅ done · 🚧 in progress · ⏳ not started

| Step | Status |
|---|:---:|
| Self-updating builds, and nightly builds with their own name and icon | ✅ |
| HELP menu that opens the website and wiki | ✅ |
| Stop plugin crashes from closing Lemon Studio on macOS and Linux (done on Windows) | 🚧 |
| Review remaining compatibility gaps for the first alpha | 🚧 |
| Publish the first nightly builds | ⏳ |
| Tag `v0.1.0`, the first alpha | ⏳ |

Nightly builds come first. Tagged releases follow once the [alpha checklist](docs/alpha-checklist.md) is done. Every
upstream `0.x` release is an alpha, and `v1.0.0` will be the first stable release.

### After the alpha

- Glides for plugin instruments, and more automation targets.
- Free routing between the plugins inside a Lemon Container.

The item-by-item roadmap is on the [Discord server](https://discord.gg/yC2uCuGs3M).

## Community and contributing

Join the [Discord server](https://discord.gg/yC2uCuGs3M) to follow development and talk about the project. Support isn't
offered at this stage, but you can [report a bug](https://github.com/ItsAlphaNeon/Lemon-Studio/issues/new/choose).

Lemon Studio isn't accepting outside contributions yet. Once it does, all contributions must be **clean-room** work:
decompiled code, and code or pseudocode derived from decompiled output, won't be accepted in any form.

Lemon Studio is developed independently. File-format and behaviour details needed for interoperability are first written
down as specifications, and the code is implemented from those specifications and public documentation. All artwork,
icons and interface graphics are original or come from openly licensed projects.

Tests, the code layout, command-line tools and scripting are covered in [docs/development.md](docs/development.md).

## License

Copyright (C) 2026 ItsAlphaNeon and the Lemon Studio contributors. Each source file names its copyright holders in its
header.

Lemon Studio is free software: you can redistribute it and/or modify it under the terms of the
[GNU General Public License](LICENSE), version 3 or (at your option) any later version. A Windows build includes the ASIO
SDK under its GPLv3 option, so that build is GPLv3. Lemon Studio is distributed in the hope that it will be useful, but
WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
GNU General Public License for more details.

Third-party components keep their authors' copyright and licences. Their notices are in
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt), which goes with every copy of Lemon Studio.

**A request, not a licence term.** As the author, I'd ask that Lemon Studio's code not be used in ArtCraft. This is only
a request: it is not part of Lemon Studio's licence, adds no condition to the GPL, and takes away none of the rights the
GPL gives you.

## Trademarks

FL Studio is a trademark of Image-Line Software. Lemon Studio is an independent project and is not affiliated with,
sponsored by or endorsed by Image-Line Software. FL Studio and its `.flp` file format are referred to solely to describe
interoperability.

<img alt="ASIO Compatible logo" src="crates/os-app/asiosdk/logo/ASIO-compatible-logo-Steinberg-TM-BW.png" width="96">

VST and ASIO are registered trademarks of Steinberg Media Technologies GmbH. All other trademarks are the property of
their respective owners.
