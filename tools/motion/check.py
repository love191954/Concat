# SPDX-License-Identifier: AGPL-3.0-or-later
"""Exercise the installed Node runtime, template and media tools before publishing."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

home = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory(prefix="Concat 中文 ") as temp:
    p = Path(temp)
    params = dict(width=640, height=360, seconds=2, fps="25", kind=0, title="扬州 · 运河",
                  sub="受访者 <演示> & Test", color=0, font=0, speed=1, spring=2)
    (p/"motion.json").write_text(json.dumps(params), encoding="utf-8")
    subprocess.run([home/"node.exe", home/"motion.mjs", p], check=True, timeout=300)
    alpha = subprocess.check_output([home/"ffmpeg.exe", "-v", "error", "-i", p/"overlay.mov",
                                     "-vf", "alphaextract", "-pix_fmt", "gray", "-f", "rawvideo", "-"])
    frame = 640 * 360
    middle = alpha[25*frame:26*frame]
    if len(alpha) != 50*frame or min(middle) != 0 or max(middle) < 200 or alpha[:frame] == middle:
        raise ValueError("Transparent overlay did not animate as expected")
    print("50 frames, transparent background and animated foreground verified")
