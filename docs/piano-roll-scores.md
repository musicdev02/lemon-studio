# Piano Roll scores

Choose **Options > File > Save score as…** to save all the active channel's notes in the current pattern as an `.fsc` file. Saving uses the committed notes while a note tool previews changes. It leaves the active selection and project history in place.

Choose **Options > File > Open score…** to replace the active channel's notes in the current pattern with a score. Lemon Studio converts the score's ticks to the project timebase, selects the imported notes, and records one Undo step. Other channels and the destination instrument's settings and automation stay as they were.

Scores carry note timing, key, fine pitch, color, group, mute, slide, portamento, repeat, velocity, release, pan, and Mod X/Y values. Lemon Studio fills absent properties with defaults when it reads an older score. It reads one note block from a standalone FSC score and writes modern 24-byte note records. [FL Studio Piano Roll file commands](https://www.image-line.com/fl-studio-learning/fl-studio-online-manual/html/pianoroll_menu.htm) · [PyFLP file format reference](https://pyflp.readthedocs.io/en/latest/reference/project.html#pyflp.project.FileFormat)
