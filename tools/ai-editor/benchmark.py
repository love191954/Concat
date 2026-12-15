# SPDX-License-Identifier: AGPL-3.0-or-later
"""Local-only synthetic fixture. Run from the installed ai-editor folder."""

import argparse
import json
import subprocess
import sys
import time
import tempfile
import os
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import planner as p


def fixture(root, voice):
    clips = []
    for i, (color, rate) in enumerate(
        [("navy", 25), ("green", 50), ("purple", 25), ("maroon", 25)]
    ):
        path = root / f"test-{i}.mp4"
        sound = i == 0 and voice is not None
        audio = ["-i", voice] if sound else []
        size = "180x320" if i == 2 else "320x180"
        p.run(
            [
                p.tool("ffmpeg"),
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                f"color={color}:s={size}:r={rate}:d=14",
                *audio,
                "-vf",
                "drawbox=x=20:y=20:w=120:h=100:color=white:t=fill:enable='between(t,5.20,5.59)'",
                *(["-af", "apad", "-t", "14", "-c:a", "aac"] if sound else []),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                path,
            ]
        )
        clips.append(
            dict(
                id=f"m{i + 1}", path=str(path), duration=14, name=path.name, audio=sound
            )
        )
    return clips


def measure(req):
    start = time.monotonic()
    used = []
    ram = []
    q = subprocess.Popen(
        [sys.executable, "-I", "-X", "utf8", str(p.HERE / "planner.py")],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    q.stdin.write(json.dumps(req).encode())
    q.stdin.close()
    while q.poll() is None:
        try:
            used.append(
                int(
                    p.run(
                        [
                            "nvidia-smi",
                            "--query-gpu=memory.used",
                            "--format=csv,noheader,nounits",
                        ],
                        4,
                    ).splitlines()[0]
                )
            )
        except Exception:
            pass
        m = (p.ctypes.c_ulonglong * 8)()
        m[0] = 64
        p.ctypes.windll.kernel32.GlobalMemoryStatusEx(p.ctypes.byref(m))
        ram.append(round((m[1] - m[2]) / 2**30, 2))
        time.sleep(0.35)
    response = json.load(q.stdout)
    response.update(
        seconds=round(time.monotonic() - start, 2),
        gpuMiB=max(used, default=None),
        ramGiB=max(ram, default=None),
    )
    print(json.dumps(response, ensure_ascii=False), flush=True)
    if "error" in response:
        raise RuntimeError(response["error"])
    return response


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--voice", type=Path)
    ap.add_argument("--vision", action="store_true")
    ap.add_argument("--mode", type=int, choices=range(3), default=0)
    args = ap.parse_args()
    root = Path(tempfile.mkdtemp(prefix="concat-accept-", dir=os.getcwd()))
    print(root, flush=True)
    req = dict(
        job=str(root),
        prompt="剪一条30秒的短片，优先「扬州」",
        media=fixture(root, args.voice),
        vision=args.vision,
        mode=args.mode,
    )
    first = measure(req)
    assert len(first["shots"]) == 3 and sum(s["length"] for s in first["shots"]) == 30
    warm = measure(req)
    change = measure(dict(req, prompt="只替换第二镜", old=first["shots"]))
    assert change["replace"] == 1 and change["shots"][0]["id"] not in [
        s["id"] for s in first["shots"]
    ]
    (root / "result.json").write_text(json.dumps([first, warm, change]), "utf8")
