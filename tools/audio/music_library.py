# SPDX-License-Identifier: AGPL-3.0-or-later
"""Pack the locally generated music library into Concat's audio-bank.

Input is the `library.json` + per-track `song.flac` tree produced by the local
music-generation batch (16 categories, 12 tracks each). Output is flat MP3
files beside the existing audio-bank plus their entries merged into
`catalogue.json`, so the installed app lists them as `pack-*` sounds under
`category: "Music"` with a `subcategory` naming the shelf they belong to.

Usage:
    python tools/audio/music_library.py --library <dir with library.json> \
        --bank <audio-bank dir> --ffmpeg <ffmpeg.exe> [--bitrate 160k]
"""
import argparse
import concurrent.futures
import hashlib
import json
from pathlib import Path
import subprocess
import sys

PREFIX = "pack-music-"


def slug(track_id: str) -> str:
    return track_id.replace("_", "-").lower()


def build_entry(category: dict, track: dict, mp3: Path, audio: dict) -> dict:
    data = mp3.read_bytes()
    return {
        "id": PREFIX + slug(track["id"]),
        "name": track["title"],
        "category": "Music",
        "subcategory": category["name"],
        "bpm": int(track.get("bpm") or 0),
        "author": "Concat 内置音乐库",
        "source": "built-in music library (locally generated)",
        "license": "CC0-1.0",
        "file": mp3.name,
        "duration": round(float(track.get("duration") or 0), 3),
        "bytes": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
    }


def transcode(ffmpeg: str, bitrate: str, source: Path, target: Path, title: str, album: str):
    if target.is_file() and target.stat().st_size > 1024:
        return
    tmp = target.with_suffix(".part.mp3")
    cmd = [
        ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
        "-i", str(source), "-vn", "-ac", "2", "-ar", "44100",
        "-c:a", "libmp3lame", "-b:a", bitrate, "-joint_stereo", "1",
        "-id3v2_version", "3",
        "-metadata", f"title={title}", "-metadata", "artist=Concat音乐库",
        "-metadata", f"album={album}", str(tmp),
    ]
    subprocess.run(cmd, check=True)
    tmp.replace(target)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--library", required=True)
    parser.add_argument("--bank", required=True)
    parser.add_argument("--ffmpeg", required=True)
    parser.add_argument("--bitrate", default="160k")
    parser.add_argument("--workers", type=int, default=4)
    args = parser.parse_args()

    library = Path(args.library)
    bank = Path(args.bank)
    bank.mkdir(parents=True, exist_ok=True)
    meta = json.loads((library / "library.json").read_text(encoding="utf8"))
    categories = {c["slug"]: c for c in meta["categories"]}

    jobs = []
    for track in meta["tracks"]:
        category = categories[track["category"]]
        # `file` is the absolute path on the generating machine; the folder
        # between the category and song.flac is what we carry over.
        parts = Path(track["file"]).parts
        category_index = parts.index(track["category"])
        relative = Path(*parts[category_index:])
        source = library / "flac" / relative if (library / "flac").is_dir() else library / relative
        target = bank / f"m-{slug(track['id'])}.mp3"
        jobs.append((track, category, source, target))

    def run(job):
        track, category, source, target = job
        transcode(args.ffmpeg, args.bitrate, source, target, track["title"], category["name"])
        return job

    with concurrent.futures.ThreadPoolExecutor(args.workers) as pool:
        list(pool.map(run, jobs))

    entries = [build_entry(category, track, target, args) for track, category, _, target in jobs]
    ids = [e["id"] for e in entries]
    assert len(set(ids)) == len(ids), "duplicate ids"

    catalogue_path = bank / "catalogue.json"
    old = {"version": 1, "sounds": []}
    if catalogue_path.is_file():
        old = json.loads(catalogue_path.read_text(encoding="utf8"))
    others = [s for s in old.get("sounds", []) if not s.get("id", "").startswith(PREFIX)]
    sounds = entries + others
    catalogue_path.write_text(
        json.dumps({"version": 1, "sounds": sounds}, ensure_ascii=False, indent=2),
        encoding="utf8",
    )
    total = sum(e["bytes"] for e in entries)
    print(f"{len(entries)} tracks, {total / 1e6:.1f} MB, {len(sounds)} sounds in catalogue")


if __name__ == "__main__":
    sys.exit(main())