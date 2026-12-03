# Copyright (C) 2026 OpenAI
# SPDX-License-Identifier: GPL-3.0-or-later
# This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

class Console:
    def __init__(self):
        self.text = ""
        self.truncated = False

    def write(self, text):
        available = 2048 - len(self.text)
        self.text += text[:available]
        self.truncated |= len(text) > available
        return len(text)

    def flush(self):
        pass

    def output(self):
        return self.text + ("\n[Output truncated]" if self.truncated else "")
