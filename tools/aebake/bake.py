"""Concat AE template baker (one-time conversion; the editor never runs AE).

Reads the plugin libraries installed on this PC, renders each chosen template
once with After Effects (text layers hidden), scales the transparent movie to
1920x1080 with ffmpeg and writes a self-contained Concat template package into
%APPDATA%\\app.concat.editor.personal\\ae-templates\\<id>\\.

Usage:  python bake.py [--only id1,id2] [--no-ae] [--keep-raw]
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = Path(r"D:\ct-tmp\aebake")
RAW = WORK / "raw"
JOBS = WORK / "jobs.tsv"
LOG = WORK / "bake.log"
AE = Path(r"C:\Program Files\Adobe\Adobe After Effects 2026\Support Files\AfterFX.exe")
FFMPEG = Path(r"D:\Concat Personal\App\motion\ffmpeg.exe")
FFPROBE = Path(r"D:\Concat Personal\App\motion\ffprobe.exe")
CONFIG = Path(os.environ.get("APPDATA", r"C:\Users\LEGION\AppData\Roaming")) / "app.concat.editor.personal" / "ae-templates"

FXMONSTER = Path(os.environ["APPDATA"]) / "Aniom" / "FxMonster Extension"
ATOM_PREVIEW = Path(r"D:\360Downloads\AE解压文件夹\Atom Preview Assets")
ATOM_MAIN = Path(r"D:\360Downloads\AE解压文件夹\Atom After Effects")

# field: provider, id, name, group, aep, comp, seconds, preview
TEMPLATES = []
for _n in range(1, 13):
    TEMPLATES.append(dict(
        provider="AtomX", id=f"atom-simple-{_n:02d}", name=f"极简标题 {_n:02d}", group="Simple Titles",
        aep=ATOM_MAIN / "01 - Simple Titles.aep", comp=f"Simple Title_{_n:02d}", seconds=4.0,
        preview=ATOM_PREVIEW / "01 - Simple Titles" / f"Simple Title_{_n:02d}.png"))
_FX = FXMONSTER
for _n in range(1, 5):
    _name = f"MSFF_Lyric_{_n:02d}"
    TEMPLATES.append(dict(
        provider="FxMonster", id=f"fx-lyric-{_n:02d}", name=f"歌词标题 {_n:02d}", group="Lyric Titles",
        aep=_FX / "Lyric Titles" / "FxMonster After Effects" / "Lyric Titles" / f"{_name}.aep", comp=_name,
        seconds=4.5, preview=_FX / "Lyric Titles" / "FxMonster Preview Assets" / "Lyric Titles" / f"{_name}.png"))
# FxMonster's "2DFX Generator / Titles" templates keep almost all of their
# look inside animated text layers: with the text hidden their decoration
# renders empty, so they cannot be baked as decor + editable text and are
# left out of the pilot. Lyric Titles keep their paint-splatter decoration.


def probe(path):
    out = subprocess.run([str(FFPROBE), "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "stream=width,height,pix_fmt,r_frame_rate,nb_frames:format=duration",
                          "-of", "json", str(path)], capture_output=True, text=True, encoding="utf8", errors="replace")
    try:
        j = json.loads(out.stdout)
        s = j["streams"][0]
        return dict(width=s.get("width"), height=s.get("height"), pix_fmt=s.get("pix_fmt"),
                    fps=s.get("r_frame_rate"), frames=s.get("nb_frames"), duration=float(j["format"]["duration"]))
    except Exception as exc:
        return dict(error=str(exc), raw=out.stdout[:300], err=out.stderr[:300])


def run_ae(selected):
    WORK.mkdir(parents=True, exist_ok=True)
    lines = []
    for t in selected:
        outdir = RAW / t["id"]
        outdir.mkdir(parents=True, exist_ok=True)
        lines.append("\t".join([t["id"], str(t["aep"]), t["comp"], str(outdir), str(t["seconds"])]))
    JOBS.write_text("\n".join(lines) + "\n", encoding="utf8")
    for p in (LOG,):
        if p.exists():
            p.unlink()
    for t in selected:
        for f in (RAW / t["id"]).glob("*"):
            f.unlink()
    subprocess.Popen([str(AE), "-r", str(HERE / "bake.jsx")], cwd=str(AE.parent))
    deadline = time.time() + 900
    while time.time() < deadline:
        if LOG.exists():
            text = LOG.read_text(encoding="utf8", errors="replace")
            first = [l for l in lines if l]
            done_all = "DONE" in text.splitlines()
            job_lines = [l for l in text.splitlines() if l.startswith("JOB ")]
            if done_all and len(job_lines) >= len(selected):
                break
        time.sleep(3)
    return LOG.read_text(encoding="utf8", errors="replace") if LOG.exists() else ""


def postprocess(t, style_override=None):
    raw = RAW / t["id"] / f"{t['id']}_raw.mov"
    meta_path = RAW / t["id"] / f"{t['id']}.json"
    if not raw.exists() or not meta_path.exists():
        return None, f"missing raw/meta for {t['id']}"
    meta = json.loads(meta_path.read_text(encoding="utf8"))
    pkg = CONFIG / t["id"]
    pkg.mkdir(parents=True, exist_ok=True)
    decor = pkg / "decor.mov"
    # transparent ProRes 4444 scaled to the editor canvas (1920x1080)
    cmd = [str(FFMPEG), "-y", "-v", "error", "-i", str(raw),
           "-vf", "scale=1920:1080:flags=lanczos", "-c:v", "prores_ks", "-profile:v", "4",
           "-pix_fmt", "yuva444p10le", "-vendor", "apl0", "-qscale:v", "13", "-an", str(decor)]
    subprocess.run(cmd, check=True)
    # preview picture: the plugin's own PNG/GIF when present, else a frame of the raw render
    preview = None
    src_prev = Path(t["preview"]) if t.get("preview") else None
    if src_prev and src_prev.exists():
        preview = pkg / "preview.png"
        if src_prev.suffix.lower() == ".png":
            shutil.copyfile(src_prev, preview)
        else:
            subprocess.run([str(FFMPEG), "-y", "-v", "error", "-i", str(src_prev), "-frames:v", "1", str(preview)])
    else:
        preview = pkg / "preview.png"
        subprocess.run([str(FFMPEG), "-y", "-v", "error", "-ss", "1", "-i", str(raw), "-frames:v", "1", str(preview)])
    st = meta.get("style") or {}
    size_frac = float(st.get("sizeFrac") or 0.07)
    font_size = max(0.022, min(0.30, size_frac * 0.72))
    centre_y = float(st.get("centerY") or 0.5)
    offset_y = max(-0.42, min(0.42, centre_y - 0.5))
    weight = 700
    font = (st.get("font") or "").lower()
    if "thin" in font or "light" in font:
        weight = 300
    elif "medium" in font:
        weight = 500
    elif "black" in font or "heavy" in font:
        weight = 900
    tracking = 0.0
    try:
        tracking = float(st.get("tracking") or 0) / 1000.0 * font_size * 0.6
    except Exception:
        pass
    out = dict(
        id=t["id"], name=t["name"], provider=t["provider"], group=t["group"],
        seconds=round(float(meta.get("seconds") or t["seconds"]), 3),
        decor="decor.mov", preview="preview.png", sample=t.get("sample", "字幕示例"),
        width=1920, height=1080,
        fontFamily=t.get("fontFamily", "Microsoft YaHei"), fontSize=round(font_size, 4),
        fontWeight=t.get("fontWeight", weight), italic=False,
        color=(style_override or {}).get("color") or st.get("color") or "#ffffff",
        offsetY=round(offset_y, 4), tracking=round(tracking, 5),
        shadow=t.get("shadow", True),
        strokeWidth=t.get("strokeWidth", 0.0),
        strokeColor=t.get("strokeColor", "#000000"),
        sourceComp=meta.get("comp"), sourceFont=st.get("font"), sourceSizePx=st.get("sizePx"),
        disabledTextLayers=meta.get("disabledTextLayers"), textCount=meta.get("textCount"),
    )
    (pkg / "template.json").write_text(json.dumps(out, ensure_ascii=False, indent=1), encoding="utf8")
    info = probe(decor)
    return dict(out=out, decor=info, bytes=decor.stat().st_size), None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", default="")
    ap.add_argument("--no-ae", action="store_true")
    ap.add_argument("--keep-raw", action="store_true")
    args = ap.parse_args()
    selected = [t for t in TEMPLATES if (not args.only or t["id"] in args.only.split(","))]
    if not selected:
        print("no templates selected")
        return 1
    if not args.no_ae:
        log = run_ae(selected)
        print("---- AE log ----")
        print(log[-4000:])
    ok = 0
    for t in selected:
        res, err = postprocess(t)
        if err:
            print("FAIL", t["id"], err)
        else:
            ok += 1
            print("OK", t["id"], json.dumps(res["out"], ensure_ascii=False))
            print("   decor", res["decor"], f"{res['bytes']/1048576:.1f} MB")
    print(f"baked {ok}/{len(selected)} -> {CONFIG}")
    return 0 if ok == len(selected) else 2


if __name__ == "__main__":
    sys.exit(main())