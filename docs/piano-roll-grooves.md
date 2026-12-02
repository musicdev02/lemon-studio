# Piano Roll groove templates

Drag the Piano Roll ruler to select a time range. You can narrow the selected notes with the selection filters. Choose **Tools > Quantize**, open the **Template** menu, and choose **Save selection as groove…**. Give the groove a name and save it as a `.lemon-groove` file. Lemon Studio captures the selected notes on the active channel from before the Quantize preview. The range starts at its left edge and excludes note starts at its right edge. Notes that extend beyond the range are clipped to its end in the file.

Switch to the pattern and channel you want to quantize. Open **Quantize** and click the folder button beside **Template** to load the groove. The dialog previews changes. Adjust **Start time**, **Sensitivity**, **Duration** and **VEL**, then accept to apply as one Undo step. Closing Quantize restores the original notes. The folder button also imports supported `.fsc` score templates. [FL Studio Quantizer manual](https://www.image-line.com/fl-studio-learning/fl-studio-online-manual/html/pianoroll_qnt.htm)

Lemon Studio scales the stored ticks to the destination project's PPQ. The full selected range determines the repeat interval, including any silence. The cycle starts at tick zero and restarts at each time-signature marker in the destination pattern. The nearest start or end inside the region attracts the note, subject to the Sensitivity control. Choose **Quantize duration** to use the length of the matching groove note. At full **VEL**, a groove velocity of 85 scales the destination note's velocity to 85 percent. Pitch, note colors, and other levels stay as they were.

## File format

`.lemon-groove` files are UTF-8 JSON and can be shared independently of a project. The file name supplies the display name. A version 1 file has `version`, `ppq` (ticks per quarter note, at least 4), `cycle_ticks` (positive), and a nonempty `notes` array. Each entry has a nonnegative integer `tick` below `cycle_ticks`, a positive integer `length` ending at or before the cycle boundary, and an integer `velocity` from 0 to 128. When starts land at the same tick, the first note in the file supplies the duration and velocity. Files can be up to 1 MiB.

```json
{
  "version": 1,
  "ppq": 96,
  "cycle_ticks": 144,
  "notes": [
    { "tick": 14, "length": 20, "velocity": 85 },
    { "tick": 75, "length": 33, "velocity": 120 }
  ]
}
```
