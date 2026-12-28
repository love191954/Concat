"""Create portable Concat Composer data packs. Python 3.10+, no dependencies."""
import argparse
import json
import math
from pathlib import Path
import re

TICKS = 705_600_000

def edge(name, seconds):
    if not math.isfinite(seconds) or not 0.05 <= seconds <= 60:
        raise ValueError("duration must be 0.05 to 60 seconds")
    return {"name": name, "len": round(seconds * TICKS)}

def letters(kind="rise", unit="character", duration=0.28, stagger=0.06, strength=0.8, curve=0):
    if not (0.02 <= duration <= 10 and 0 <= stagger <= 5 and 0 <= strength <= 3 and curve in range(5)):
        raise ValueError("invalid animator parameters")
    return dict(kind=kind, unit=unit, duration=duration, stagger=stagger,
                strength=strength, curve=curve, delay=0, range_start=0, range_end=1)

def preset(name, enter=None, exit=None, animator=None, repeat=None):
    motion = {k:v for k,v in dict(enter=enter, exit=exit, repeat=repeat).items() if v is not None}
    if not (motion or animator):
        raise ValueError("empty preset")
    return dict(name=name, animator=animator, motion=motion)

def pack(identifier, title, version, presets):
    if not re.fullmatch(r"[a-zA-Z0-9._-]{1,64}", identifier) or not 0 < version < 2**32:
        raise ValueError("invalid id or version")
    names=[p["name"] for p in presets]
    if not 1 <= len(names) <= 128 or len(set(names)) != len(names):
        raise ValueError("invalid count or duplicate name")
    for name in [title, *names]:
        if name.strip()!=name or not 1<=len(name)<=32 or any(ord(x)<32 for x in name):
            raise ValueError("invalid title or name")
    return dict(api=1, id=identifier, title=title, version=version, presets=presets)

def write(path, data):
    payload=json.dumps(data, ensure_ascii=False, indent=2, allow_nan=False).encode()
    if len(payload)>524288:
        raise ValueError("over 512 KiB")
    with Path(path).open("xb") as dest:
        dest.write(payload)

if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args=parser.parse_args()
    write(args.output, pack("starter.titles", "标题入门", 1, [
        preset("开场推近", edge("zoom-in",0.6), edge("fade",0.4)),
        preset("错落标题", exit=edge("slide-up",0.28), animator=letters("cascade")),
        preset("逐词跟读", animator=letters("karaoke","speech")),
        preset("双行标题", animator=letters("stack")),
    ]))
