# Lemon Step Repeat

Insert **Lemon Step Repeat** on a Mixer track and start playback. The effect records the input for each grid step. On the next step it can replay the preceding step forward or backward, mixed with the current input. It captures the original input each time, so repeated steps do not feed back into the capture.

- **Direction** chooses forward **Repeat** or **Reverse**.
- **Step rate** sets the grid in steps per quarter note. Four steps per beat makes one 16-step pattern span four quarter notes.
- **Step 1–16** set the wet mix on the corresponding grid step. Zero lets the current signal through. At 100%, the captured step replaces the current signal when a complete recording is available.
- **Amount** scales all step mixes. **Edge fade** brings the original input in at both ends of each step to soften edits.

The grid follows the host’s musical position. If the tempo changes, the effect maps the captured source to the playback step by its beat positions. After a start, seek, loop wrap, or change of step rate, the effect passes the current signal until a new complete step has been captured. Steps longer than four seconds cannot be captured. When transport stops the effect passes the input immediately.

Lemon Studio saves the pattern and controls with the project. The effect adds no delay to the dry signal and is compiled into the stock Mixer catalogue.
