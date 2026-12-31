#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Import Wyzowl's SFX Kit (https://github.com/wyzowl/sfx-kit, CC0-1.0) into
Concat's built-in audio bank.

    python -B tools/audio/sfx_kit.py --src <sfx-kit checkout> --bank <audio-bank dir>

The kit is pinned to the commit recorded in PINNED_COMMIT. Every WAV is checked
before anything is copied: a 48 kHz / 24-bit PCM header, the byte count the
manifest declares, and the SHA-256 the manifest carries. A bad file stops the
import: nothing in the bank is touched unless all 320 pass.

What lands in the bank (kept flat, beside the existing pack-* files):

    audio-bank/sfx-<id>.wav                 one per sound (320)
    audio-bank/catalogue.json               "pack-sfx-*" entries merged in
    audio-bank/sfx-kit/LICENSE              CC0 text, verbatim
    audio-bank/sfx-kit/sounds.json          the kit's manifest, verbatim
    audio-bank/sfx-kit/PROVENANCE.json      repo, commit, counts, digests

Each catalogue entry keeps everything the sound needs to be chosen, placed
and mixed: sync_at / sync_meets (where the sound's sync point falls and what
kind of moment it meets), under_voiceover_db, fits_seconds, tuning, adapt_rate,
character, plus the kit's original English tags and a Chinese name, Chinese
category and Chinese search keywords written here.

The import is idempotent: running it again replaces the 320 SFX Kit entries
in place and leaves every other entry and file alone. A catalogue without
SFX Kit entries is never written until all sounds have been verified.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import struct
import sys
import tempfile

PINNED_COMMIT = "92780e7ab0cdfb557497a988089c47f46e8c7412"
REPO = "https://github.com/wyzowl/sfx-kit"
CATEGORY = "SFX Kit"
ID_PREFIX = "pack-sfx-"
FILE_PREFIX = "sfx-"
EXPECTED_SOUNDS = 320
EXPECTED_RATE = 48000
EXPECTED_BITS = 24
EXPECTED_CHANNELS = (1, 2)

# Category ids in the kit's own order, with the names the panel shows. The
# order is also the order of the sidebar rows, so it is kept as a list.
CATEGORY_NAMES = [
    ("whooshes", "呼啸转场"),
    ("swishes-and-zips", "急掠拉链"),
    ("swipes", "屏幕滑动"),
    ("reverse-whooshes", "反向呼啸"),
    ("risers-and-fallers", "上升下降"),
    ("bounce-spin-zoom", "弹跳缩放"),
    ("impacts", "撞击"),
    ("cinematic-hits", "电影重击"),
    ("booms-and-bass", "低频轰鸣"),
    ("pops", "弹出"),
    ("appear-and-vanish", "出现消失"),
    ("shape-changes", "形状变化"),
    ("interface", "界面点击"),
    ("keyboard", "键盘输入"),
    ("writing-and-drawing", "书写绘画"),
    ("phone", "手机"),
    ("mechanical", "机械"),
    ("foley", "拟音"),
    ("everyday-props", "日常道具"),
    ("notifications", "通知提示"),
    ("tones", "单音"),
    ("shimmers", "闪耀"),
    ("logo-stings", "Logo 标识音"),
    ("celebration", "庆祝"),
    ("time", "时间"),
    ("money", "金钱"),
    ("digital", "数字科技"),
    ("data", "数据"),
]

# Extra Chinese words a search should find each category by, beyond its name.
CATEGORY_KEYWORDS = {
    "whooshes": ["转场", "过渡", "呼啸", "划过", "移动", "风声"],
    "swishes-and-zips": ["嗖", "拉链", "快速", "切换", "抽入", "弹出"],
    "swipes": ["滑动", "滑屏", "卡片", "轮播", "手势"],
    "reverse-whooshes": ["反向", "倒吸", "蓄力", "切入", "收起", "吸气"],
    "risers-and-fallers": ["上升", "下降", "蓄力", "渐强", "渐弱", "前奏", "揭示"],
    "bounce-spin-zoom": ["弹跳", "弹簧", "旋转", "缩放", "推近", "拉远", "动画"],
    "impacts": ["撞击", "落地", "碰撞", "重物", "敲击", "砸"],
    "cinematic-hits": ["电影感", "重击", "砸屏", "标题", "鼓", "宏大片头"],
    "booms-and-bass": ["低音", "轰鸣", "超低音", "808", "下沉", "低频"],
    "pops": ["弹出", "弹入", "弹去", "气泡", "冒泡"],
    "appear-and-vanish": ["出现", "消失", "溶解", "翻牌", "爆开", "显形"],
    "shape-changes": ["变形", "放大", "缩小", "拉伸", "填充", "膨胀"],
    "interface": ["界面", "点击", "按钮", "开关", "悬停", "鼠标", "拍手", "交互"],
    "keyboard": ["键盘", "打字", "按键", "回车", "空格", "输入"],
    "writing-and-drawing": ["书写", "写字", "画笔", "铅笔", "粉笔", "打勾", "高亮", "白板"],
    "phone": ["手机", "电话", "铃声", "振动", "拨号", "来电"],
    "mechanical": ["机械", "锁", "搭扣", "开关", "快门", "棘轮", "滑块"],
    "foley": ["拟音", "纸张", "布料", "塑料", "玻璃", "木头", "卡纸"],
    "everyday-props": ["道具", "翻页", "书本", "剪刀", "胶带", "纸箱", "拉链", "门铃", "水"],
    "notifications": ["通知", "提示", "成功", "失败", "错误", "消息", "提醒", "警告"],
    "tones": ["单音", "叮", "音阶", "递升", "提示音"],
    "shimmers": ["闪耀", "闪光", "高光", "揭示", "微光"],
    "logo-stings": ["Logo", "片头", "片尾", "标识", "标志", "落版"],
    "celebration": ["庆祝", "掌声", "礼花", "彩带", "烟花", "欢呼"],
    "time": ["时间", "时钟", "闹钟", "倒计时", "秒表", "计时", "滴答"],
    "money": ["钱", "硬币", "收银", "付款", "金币", "钞票"],
    "digital": ["科技", "数字", "扫描", "故障", "黑客", "静电", "断电", "开机", "信号"],
    "data": ["数据", "数字", "计数", "进度", "图表", "柱状", "递增"],
}

# Words for the variant dimensions, shared across categories.
SPEED = {"fast": "快速", "medium": "中速", "slow": "慢速"}
LENGTH = {"short": "短", "medium": "中", "long": "长"}
INTENSITY = {
    "soft": "轻柔",
    "medium": "适中",
    "hard": "硬朗",
    "firm": "干脆",
    "strong": "强劲",
    "big": "大气",
    "massive": "震撼",
    "subtle": "细微",
    "clear": "清晰",
}

NAMES = {
    # bounce-spin-zoom
    "bounce": "弹跳",
    "spring": "弹簧回弹",
    "spin": "旋转",
    "zoom-in": "推近",
    "zoom-out": "拉远",
    # appear-and-vanish
    "burst": "炸散",
    "dissolve": "溶解",
    "materialise": "凝聚显形",
    "flip-quick": "快速翻牌",
    "flip-slow": "慢速翻牌",
    "poof": "噗地消失",
    # shape-changes
    "grow": "放大",
    "shrink": "缩小",
    "morph": "变形",
    "stretch": "拉伸",
    "inflate": "膨胀",
    "deflate": "泄气收缩",
    "fill": "填充",
    "empty": "清空",
    # phone
    "vibrate-table": "桌面振动",
    "vibrate-hand": "手持振动",
    "ring-modern": "现代铃声",
    "ring-classic": "经典铃声",
    "keypad": "拨号按键音",
    # everyday-props
    "page-turn": "翻页",
    "book-close": "合上书",
    "scissors": "剪刀",
    "tape": "撕胶带",
    "box-open": "打开纸箱",
    "zip": "拉链",
    "shop-bell": "店铺门铃",
    "doorbell": "门铃",
    "splash": "水花溅起",
    "drip": "水滴",
    # celebration
    "applause-small": "稀疏掌声",
    "applause-big": "热烈掌声",
    "popper": "礼花拉炮",
    "confetti": "彩纸爆开",
    "fireworks": "烟花",
    # time
    "clock": "时钟滴答",
    "clock-fast": "快速滴答",
    "alarm": "闹钟",
    "timer": "定时结束",
    "stopwatch": "秒表",
    "countdown": "三二一倒计时",
    # money
    "coin-drop": "硬币落下",
    "coins-pour": "硬币倾泻",
    "coin-spin": "硬币旋转",
    "coin-stack": "硬币叠放",
    "register": "收银机",
    "card-tap": "刷卡感应",
    "notes": "数钞票",
}

KINDS = {
    # swishes-and-zips
    "swish": "嗖声",
    "zip-in": "吸入拉链",
    "zip-out": "抽出拉链",
    # cinematic-hits
    "drum": "鼓点",
    "slam": "砸落",
    "metal": "金属",
    "thunder": "雷鸣",
    # pops (in / out / bubble)
    "in": "弹出",
    "out": "缩回",
    "bubble": "气泡弹",
    # interface
    "tap": "轻触",
    "button": "按钮点击",
    "toggle": "拨动开关",
    "mouse": "鼠标点击",
    "hover": "悬停掠过",
    "toggle-on": "开关打开",
    "toggle-off": "开关关闭",
    "latch": "按压卡扣",
    "rocker": "翘板开关",
    "snap": "按扣合上",
    "clip": "弹簧夹",
    "clap": "拍手",
    # notifications
    "success": "成功",
    "error": "错误",
    "alert": "警报",
    "message-in": "收到消息",
    "message-out": "发出消息",
    "attention": "提醒",
    "failure": "失败",
    # digital
    "scan": "扫描",
    "process": "处理",
    "glitch": "故障杂讯",
    "blip": "电子提示",
}

SURFACES = {"soft": "软面", "firm": "实面", "hard": "硬面"}
WEIGHTS = {"light": "轻", "medium": "中等", "heavy": "沉重", "deep": "深沉"}
MATERIALS = {
    "paper": "纸张",
    "card": "卡纸",
    "fabric": "布料",
    "plastic": "塑料",
    "glass": "玻璃",
    "wood": "木头",
}
ACTIONS = {"touch": "触碰", "slide": "滑动", "write": "书写", "draw": "绘画", "tick": "打勾"}
TOOLS = {"pen": "钢笔", "pencil": "铅笔", "marker": "白板笔", "chalk": "粉笔"}
EXTRAS = {"eraser": "橡皮擦", "wipe": "白板擦除", "scribble": "涂鸦", "highlighter": "荧光笔标记"}
MECHANISMS = {
    "latch": "搭扣",
    "lock": "门锁",
    "switch": "开关",
    "shutter": "快门",
    "ratchet": "棘轮",
    "slider": "滑块",
}
KEYS = {"letter": "字母键", "space": "空格键", "return": "回车键"}
PACES = {"steady": "稳定打字", "quick": "快速打字"}
PITCH = {"low": "低", "mid": "中", "high": "高"}
CHARACTER = {
    "soft": "柔和",
    "bright": "明亮",
    "sparkle": "晶闪",
    "warm": "温暖",
    "bold": "大气",
    "minimal": "极简",
    "playful": "俏皮",
    "tech": "科技",
    "airy": "轻盈",
}
STYLES = {
    "chime": "钟音",
    "sparkle": "闪耀",
    "fanfare": "号角",
    "pluck": "拨弦",
    "bubble": "气泡",
    "ding-ding": "叮咚",
    "flourish": "华彩",
    "warm": "温暖",
    "fall": "下坠",
    "knock": "敲击",
    "thud": "闷响",
    "minor": "小调",
    "wobble": "摇晃",
    "deflate": "泄气",
    "low": "低沉",
}
EFFECTS = {
    "static": "电视雪花",
    "radio": "电台调频",
    "interference": "信号干扰",
    "signal-drop": "信号中断",
    "corrupt": "数据损坏",
    "scramble": "数据乱码",
    "hacker": "黑客杂音",
    "denied": "拒绝访问",
    "breach": "安全入侵",
    "decrypt": "解密成功",
    "power-up": "设备开机",
    "power-down": "设备关机",
}
DATA_ITEMS = {
    "tick": "计数滴答",
    "countup": "数字递增",
    "decrease": "数字递减",
    "progress": "进度填充",
    "bar": "柱条增长",
    "chart": "图表展开",
    "land": "数字落定",
}
BASS = {"808": "808 低音", "rumble": "低频隆隆", "sub-drop": "超低潜降"}
BOOM_KIND = {"hit": "重击", "drop": "下坠"}


def zh_name(sound):
    """The Chinese shelf name for one kit sound, built from its category and
    variant so the 320 names stay systematic and unique within a category."""
    cat = sound["category"]
    v = sound.get("variant") or {}
    if cat == "whooshes":
        return "呼啸·{}·{}".format(SPEED[v["speed"]], INTENSITY[v["intensity"]])
    if cat == "swishes-and-zips":
        return "{}·{}".format(KINDS[v["kind"]], INTENSITY[v["intensity"]])
    if cat == "swipes":
        return "屏幕滑动·{}·{}".format(SPEED[v["speed"]], INTENSITY[v["intensity"]])
    if cat == "reverse-whooshes":
        return "反向呼啸·{}·{}".format(LENGTH[v["length"]], INTENSITY[v["intensity"]])
    if cat == "risers-and-fallers":
        verb = "上升蓄力" if v["direction"] == "rise" else "下降收尾"
        return "{}·{} 秒·{}".format(verb, v["length"][:-1], INTENSITY[v["intensity"]])
    if cat == "bounce-spin-zoom":
        return NAMES[v["item"]]
    if cat == "impacts":
        return "撞击·{}·{}".format(WEIGHTS[v["weight"]], SURFACES[v["surface"]])
    if cat == "cinematic-hits":
        return "电影重击·{}·{}".format(KINDS[v["kind"]], INTENSITY[v["intensity"]])
    if cat == "booms-and-bass":
        if "bass" in v:
            return "{}·{}".format(BASS[v["bass"]], LENGTH[v["length"]])
        return "轰鸣·{}·{}".format(BOOM_KIND[v["kind"]], INTENSITY[v["intensity"]])
    if cat == "pops":
        return "{}·{}".format(KINDS[v["kind"]], {"small": "小", "medium": "中", "large": "大"}[v["size"]])
    if cat == "appear-and-vanish":
        return NAMES[v["item"]]
    if cat == "shape-changes":
        return NAMES[v["item"]]
    if cat == "interface":
        return "{}·{}".format(KINDS[v["kind"]], INTENSITY[v["intensity"]])
    if cat == "keyboard":
        if "key" in v:
            return "{}·{}".format(KEYS[v["key"]], INTENSITY[v["intensity"]])
        return "{}·{}".format(PACES[v["pace"]], LENGTH[v["length"]])
    if cat == "writing-and-drawing":
        if "extra" in v:
            return EXTRAS[v["extra"]]
        return "{}{}".format(TOOLS[v["tool"]], ACTIONS[v["action"]])
    if cat == "phone":
        return NAMES[v["item"]]
    if cat == "mechanical":
        return "{}·{}".format(MECHANISMS[v["mechanism"]], {"light": "轻", "heavy": "重"}[v["weight"]])
    if cat == "foley":
        return "{}{}".format(MATERIALS[v["material"]], ACTIONS[v["action"]])
    if cat == "everyday-props":
        return NAMES[v["item"]]
    if cat == "notifications":
        if "kind" in v:
            return "{}·{}".format(KINDS[v["kind"]], INTENSITY[v["intensity"]])
        return "{}·{}".format(KINDS[v["outcome"]], STYLES[v["style"]])
    if cat == "tones":
        if v["kind"] == "ding":
            return "叮音·{}".format(PITCH[v["pitch"]])
        return "递升音·第 {} 级".format(v["step"])
    if cat == "shimmers":
        return "闪耀·{}·{}".format(LENGTH[v["length"]], CHARACTER[v["character"]])
    if cat == "logo-stings":
        return "Logo 标识音·{}·{}".format(CHARACTER[v["character"]], LENGTH[v["length"]])
    if cat == "celebration":
        return NAMES[v["item"]]
    if cat == "time":
        return NAMES[v["item"]]
    if cat == "money":
        return NAMES[v["item"]]
    if cat == "digital":
        if "effect" in v:
            return EFFECTS[v["effect"]]
        return "{}·{}".format(KINDS[v["kind"]], INTENSITY[v["intensity"]])
    if cat == "data":
        name = DATA_ITEMS[v["item"]]
        if "length" in v:
            return "{}·{}".format(name, LENGTH[v["length"]])
        return name
    raise KeyError("no Chinese naming rule for category " + cat)


def wav_info(path):
    """Peek a WAV's fmt and data chunks. Returns (channels, rate, bits, frames,
    data_bytes). Only the chunk headers are read; the audio is not decoded."""
    with open(path, "rb") as f:
        head = f.read(12)
        if len(head) < 12 or head[:4] != b"RIFF" or head[8:12] != b"WAVE":
            raise ValueError("not a RIFF/WAVE file")
        fmt = None
        data_bytes = None
        size = os.path.getsize(path)
        while f.tell() + 8 <= size:
            chunk = f.read(8)
            cid, clen = chunk[:4], struct.unpack("<I", chunk[4:])[0]
            if cid == b"fmt ":
                body = f.read(clen)
                if clen < 16:
                    raise ValueError("fmt chunk too short")
                tag, channels, rate, _, _, bits = struct.unpack("<HHIIHH", body[:16])
                fmt = (tag, channels, rate, bits)
                if clen % 2:
                    f.read(1)
            elif cid == b"data":
                data_bytes = clen
                break
            else:
                f.seek(clen + (clen % 2), os.SEEK_CUR)
        if fmt is None or data_bytes is None:
            raise ValueError("missing fmt or data chunk")
        tag, channels, rate, bits = fmt
        if tag != 1:
            raise ValueError("not PCM (format tag {})".format(tag))
        bytes_per_frame = channels * bits // 8
        if bytes_per_frame <= 0:
            raise ValueError("bad frame size")
        frames = data_bytes // bytes_per_frame
        if frames * bytes_per_frame != data_bytes:
            raise ValueError("data chunk not a whole number of frames")
        return channels, rate, bits, frames, data_bytes


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def check_kit(src):
    """Verify the checkout and return (manifest, [(sound, wav path, info)])."""
    manifest_path = os.path.join(src, "sounds.json")
    with open(manifest_path, "r", encoding="utf-8") as f:
        manifest = json.load(f)
    if manifest.get("license") != "CC0-1.0":
        raise ValueError("manifest license is {!r}, expected CC0-1.0".format(manifest.get("license")))
    sounds = manifest["sounds"]
    if len(sounds) != EXPECTED_SOUNDS:
        raise ValueError("manifest lists {} sounds, expected {}".format(len(sounds), EXPECTED_SOUNDS))
    known = {cid for cid, _ in CATEGORY_NAMES}
    listed = [c["id"] for c in manifest["categories"]]
    if set(listed) != known:
        raise ValueError("manifest categories differ from the script's table")
    checked = []
    ids = set()
    problems = []
    for sound in sounds:
        sid = sound["id"]
        if sid in ids:
            problems.append("{}: duplicate id".format(sid))
            continue
        ids.add(sid)
        path = os.path.join(src, *sound["file"].split("/"))
        if not os.path.isfile(path):
            problems.append("{}: missing file {}".format(sid, sound["file"]))
            continue
        try:
            channels, rate, bits, frames, data_bytes = wav_info(path)
        except ValueError as error:
            problems.append("{}: {}".format(sid, error))
            continue
        if rate != EXPECTED_RATE or bits != EXPECTED_BITS or channels not in EXPECTED_CHANNELS:
            problems.append("{}: {} Hz / {} bit / {} ch".format(sid, rate, bits, channels))
            continue
        if sound.get("channels") not in (None, channels):
            problems.append("{}: manifest says {} ch, file has {}".format(sid, sound["channels"], channels))
            continue
        size = os.path.getsize(path)
        if data_bytes + 44 > size:
            problems.append("{}: truncated (data {} bytes, file {} bytes)".format(sid, data_bytes, size))
            continue
        digest = sha256_file(path)
        if digest.lower() != sound["sha256"].lower():
            problems.append("{}: sha256 mismatch".format(sid))
            continue
        checked.append((sound, path, (channels, rate, bits, frames, size, digest)))
    if problems:
        raise ValueError("{} kit file(s) failed verification:\n  ".format(len(problems)) + "\n  ".join(problems))
    return manifest, checked


def entry_for(sound, info, manifest):
    """The catalogue entry for one kit sound, in the field order the bank
    already uses (identity first, then provenance, then the SFX metadata)."""
    channels, rate, bits, frames, size, digest = info
    cat_zh = dict(CATEGORY_NAMES)[sound["category"]]
    tags = list(sound.get("tags") or [])
    for word in [cat_zh] + CATEGORY_KEYWORDS[sound["category"]]:
        if word not in tags:
            tags.append(word)
    sync = sound.get("sync") or {}
    level = sound.get("level") or {}
    adapt = sound.get("adapt") or {}
    entry = {
        "id": ID_PREFIX + sound["id"],
        "name": zh_name(sound),
        "name_en": sound["name"],
        "category": CATEGORY,
        "subcategory": sound["category"],
        "file": FILE_PREFIX + sound["id"] + ".wav",
        "duration": round(frames / float(rate), 4),
        "channels": channels,
        "sample_rate": rate,
        "bit_depth": bits,
        "bytes": size,
        "author": "Wyzowl · SFX Kit",
        "source": "{}/blob/{}/{}".format(REPO, PINNED_COMMIT, sound["file"]),
        "license": "CC0-1.0",
        "sha256": digest,
        "description": sound.get("description", ""),
        "tags": tags,
        "use_for": list(sound.get("use_for") or []),
        "avoid_for": list(sound.get("avoid_for") or []),
        "sync_at": float(sync.get("at", 0.0)),
        "sync_meets": sync.get("meets", "instant"),
        "sync_how": sync.get("how", ""),
        "under_voiceover_db": sound.get("under_voiceover_db"),
        "lufs": level.get("lufs"),
        "true_peak_dbtp": level.get("true_peak_dbtp"),
        "fits_seconds": list(sound.get("fits_seconds") or []),
        "adapt_rate": list(adapt.get("rate") or []),
        "character": sound.get("character", ""),
        "pairs_with": [p.get("category") for p in (sound.get("pairs_with") or []) if isinstance(p, dict)],
    }
    if sound.get("tuning"):
        entry["tuning"] = sound["tuning"]
    if sound.get("span_seconds") is not None:
        entry["span_seconds"] = sound["span_seconds"]
    return entry


def write_atomic(path, data):
    folder = os.path.dirname(path)
    os.makedirs(folder, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".tmp-", dir=folder)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def import_kit(src, bank, dry_run=False):
    manifest, checked = check_kit(src)
    catalogue_path = os.path.join(bank, "catalogue.json")
    if os.path.isfile(catalogue_path):
        with open(catalogue_path, "r", encoding="utf-8") as f:
            catalogue = json.load(f)
    else:
        catalogue = {"version": 1, "sounds": []}
    kept = [s for s in catalogue.get("sounds", []) if not str(s.get("id", "")).startswith(ID_PREFIX)]
    fresh = [entry_for(sound, info, manifest) for sound, _, info in checked]
    # New entries go after the existing ones, in the kit's category order, so
    # the bank's earlier numbering and ordering never move.
    order = {cid: i for i, (cid, _) in enumerate(CATEGORY_NAMES)}
    fresh.sort(key=lambda e: order.get(e["subcategory"], 99))
    merged = {"version": catalogue.get("version", 1), "sounds": kept + fresh}
    if dry_run:
        return len(kept), len(fresh), sum(e["bytes"] for e in fresh)
    os.makedirs(bank, exist_ok=True)
    # 1. Audio first: a catalogue that points at files must never outrun them.
    copied = 0
    for sound, path, info in checked:
        target = os.path.join(bank, FILE_PREFIX + sound["id"] + ".wav")
        digest = info[5]
        if os.path.isfile(target) and os.path.getsize(target) == info[4] and sha256_file(target) == digest:
            continue
        shutil.copyfile(path, target)
        copied += 1
    # 2. Provenance files beside the audio.
    meta_dir = os.path.join(bank, "sfx-kit")
    os.makedirs(meta_dir, exist_ok=True)
    licence_src = next((os.path.join(src, n) for n in ("LICENSE", "LICENCE", "License.txt") if os.path.isfile(os.path.join(src, n))), None)
    if licence_src:
        shutil.copyfile(licence_src, os.path.join(meta_dir, "LICENSE"))
    with open(os.path.join(src, "sounds.json"), "rb") as f:
        manifest_bytes = f.read()
    write_atomic(os.path.join(meta_dir, "sounds.json"), manifest_bytes)
    provenance = {
        "name": "SFX Kit",
        "author": "Wyzowl",
        "repo": REPO,
        "homepage": "https://wyzowl.com/sfx-kit/",
        "commit": PINNED_COMMIT,
        "version": manifest.get("version"),
        "license": manifest.get("license"),
        "credit": manifest.get("credit"),
        "sounds": len(fresh),
        "categories": len(CATEGORY_NAMES),
        "bytes": sum(e["bytes"] for e in fresh),
        "sounds_json_sha256": hashlib.sha256(manifest_bytes).hexdigest(),
    }
    write_atomic(
        os.path.join(meta_dir, "PROVENANCE.json"),
        (json.dumps(provenance, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
    )
    # 3. The catalogue last, swapped in one rename.
    write_atomic(catalogue_path, (json.dumps(merged, ensure_ascii=False, indent=2) + "\n").encode("utf-8"))
    return len(kept), len(fresh), copied


def main(argv=None):
    parser = argparse.ArgumentParser(description="Import SFX Kit (CC0) into a Concat audio bank")
    parser.add_argument("--src", required=True, help="checkout of github.com/wyzowl/sfx-kit (pinned commit %s)" % PINNED_COMMIT[:12])
    parser.add_argument("--bank", required=True, help="audio-bank directory holding catalogue.json")
    parser.add_argument("--dry-run", action="store_true", help="verify only; write nothing")
    args = parser.parse_args(argv)
    try:
        kept, added, copied = import_kit(args.src, args.bank, args.dry_run)
    except (OSError, ValueError, KeyError) as error:
        print("SFX Kit import failed: {}".format(error), file=sys.stderr)
        return 1
    verb = "would keep" if args.dry_run else "kept"
    print("SFX Kit: {} existing entries {}, {} SFX entries merged, {} WAV files copied".format(kept, verb, added, copied))
    return 0


if __name__ == "__main__":
    sys.exit(main())
