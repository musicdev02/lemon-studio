# Timing, tuning and remixing in Tesla

Select a range in the waveform before opening a tool. With no selection, the tool uses the whole sample.

## Warp markers

Open **Tools → Time → Warp markers** and click the source waveform to pin a frame. Drag its destination marker to move the sound earlier or later. Right-click a destination marker to remove it. The selection edges stay fixed, and each interval stretches at its own rate while preserving pitch. Cues, loop positions, the first downbeat and envelope points follow the warp.

**Preview** plays the edited range. **Apply** bakes it into the sample as one Undo step. The saved plugin state contains the edited audio and mapped metadata. The open editor's draft pins are temporary.

## Tune notes

Open **Tools → Time → Tune notes** on a monophonic recording. The editor shows regions of held pitch measured with YIN. Regular vibrato stays within a single region, so one drag can shift the whole held note. Drag a region up or down to choose a target note, or choose **Snap all** to target the nearest semitones. Right-click an individual region to reset its target.

**Preview** auditions your changes. **Apply** renders the individually shifted regions with formant preservation and keeps the original sample length. Unvoiced sections and unedited notes keep their original samples. Tuning applies a constant shift to each edited region, so the recorded movements within a note remain audible.

## Separate sources

Open **Tools → Spectral → Separate sources**. Tesla estimates four aligned layers called Voice estimate, Bass, Percussion and Other. **Preview** plays the selected layer. **Use selected** replaces the selected range with that layer, with one Undo step. **Export all** opens a save dialog for the set name and location. Tesla creates a new folder and writes four 32-bit floating-point WAV files with identical sample rates and frame counts. When hosted in Lemon Studio, **To Playlist** exports the same set and places all four clips at the current song position. A single Undo removes the clips, and the exported WAVs remain available.

The separator uses time-frequency median filters, a low-frequency harmonic mask, and a pitch-tracked spatial mask favoring a centered lead. Other holds the remaining signal, so the four WAVs reconstruct the input when played together at unity gain. Instruments sharing a pitch and stereo position can bleed between layers. The voice estimate is most useful when a single lead is centered and the accompaniment occupies distinct pitches or stereo positions.

The harmonic/percussive split follows Derry FitzGerald's *Harmonic/Percussive Separation using Median Filtering*, DAFx-10.
