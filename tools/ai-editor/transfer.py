# SPDX-License-Identifier: AGPL-3.0-or-later
"""Offline verification of a Concat template and optional Kanvis plans."""

import hashlib
import json
import shutil
from pathlib import Path


def digest(path):
    with path.open("rb") as src:
        return hashlib.file_digest(src, "sha256").hexdigest()


def files(folder):
    if folder.is_symlink() or folder.is_junction():
        raise ValueError("迁移包不能含目录链接")
    for child in folder.iterdir():
        if child.is_symlink() or child.is_junction():
            raise ValueError("迁移包不能含链接")
        if child.is_file():
            yield child
        elif child.is_dir():
            yield from files(child)
        else:
            raise ValueError("迁移包含异常文件")


def boards(src, dest):
    folder = src / "director"
    if folder.exists():
        for file in files(folder):
            if file.name not in ("draft.json", "scene-plan.json", "voiceover.txt"):
                raise ValueError(
                    f"分镜含未支持附件 {file.name}，请保留原工程并手动核对"
                )
            if file.is_file():
                target = dest / file.relative_to(src)
                target.parent.mkdir(parents=True, exist_ok=True)
                if target.exists():
                    raise FileExistsError(str(target))
                shutil.copyfile(file, target)


def index(root):
    return {
        p.relative_to(root).as_posix(): digest(p)
        for p in files(root)
        if p != root / "sha256.json"
    }


def transfer(req):
    root = Path(req["folder"])
    action = req["action"]
    check = root / "sha256.json"
    if action == "seal":
        boards(Path(req["project"]), root)
        data = index(root)
        with check.open("x", encoding="utf8") as out:
            json.dump(data, out)
    elif action == "verify":
        expected = json.loads(check.read_text("utf8"))
        if (
            index(root) != expected
            or not {"template.concat", "template.json"} <= expected.keys()
        ):
            raise ValueError("校验失败，文件缺失或内容变动。请重新复制完整迁移包。")
    elif action == "finish":
        dest = Path(req["project"])
        boards(root, dest)
        expected = json.loads(check.read_text("utf8"))
        for rel, h in expected.items():
            if rel.startswith(("assets/", "director/")):
                p = dest / rel
                if not p.resolve().is_relative_to(dest.resolve()) or digest(p) != h:
                    raise ValueError("接收副本校验失败，请勿使用新副本")
    return {"ok": True}
