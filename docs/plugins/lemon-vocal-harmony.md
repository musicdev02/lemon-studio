# Lemon Vocal Harmony

Insert **Lemon Vocal Harmony** on the mixer track carrying a single sung melody. It detects the input note, moves it toward the nearest note in the chosen scale, and can add one shifted harmony voice. It works on live input and during project playback and export.

- **Key** and **Scale** set the target notes. Chromatic allows all twelve notes. Major and natural minor follow the key.
- **Correction** controls how far the detected pitch moves toward its target.
- **Response** sets how quickly the correction follows changes in pitch.
- **Interval** shifts the harmony by the chosen number of semitones relative to the corrected lead. **Level** sets its mix.

Set Harmony Level to zero for pitch correction alone. Set Correction to zero to add harmony without tuning the lead. The effect reports a fixed processing delay to the mixer so parallel tracks can compensate. Unvoiced input fades toward the delayed dry signal.

The detector is designed for a single foreground voice. A choir, a chord, or a full mix can produce ambiguous pitch estimates. The harmony interval uses semitones and may fall outside the selected scale. Both voices use Signalsmith Stretch. The lead preserves formants and the harmony transposes its formants with the note.
