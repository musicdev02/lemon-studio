# Two sources in Lemon Slicer

Use the **Source A** and **Source B** tabs to choose which loop to edit. With either tab selected, **Load** opens a loop for that source. Lemon Slicer reads its named WAV cues when available and otherwise detects slices. Click a slice in the waveform to audition it.

Source A keeps its existing note assignments. With both sources loaded, Source A plays on MIDI keys 60–127 and Source B supports up to 60 slices and plays on keys 0–59. Move any existing Source A assignment below key 60 before loading Source B. The two sources can play at once. Pitch, stretch, and fade controls apply to both, and **Fit Tempo** uses each loop’s own tempo.

Slice edits and WAV export apply to the selected source. Right-click **Source B** and choose **Remove source B** to remove its loop and markers. Automatic note dump pauses while two sources are loaded so the score keeps the notes for both loops. A manual dump replaces the channel’s current pattern notes with the selected source’s sequence.

Native projects save both source paths and slice lists. Portable ZIP export can include both source files. Source B uses Lemon Slicer’s own plugin state, and projects with existing single-source Fruity Slicer channels retain that format until a second source is added.
