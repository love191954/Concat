# SPDX-License-Identifier: AGPL-3.0-or-later
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
import planner
import transfer


class Safety(unittest.TestCase):
    def test_unknown_subject_is_not_evidence(self):
        old = [dict(id="a", length=4)]
        media = [dict(id="b", duration=7, name="b.mp4", tags=["手部未知"], words=[])]
        with self.assertRaisesRegex(ValueError, "缺镜"):
            planner.choose(dict(prompt="第一镜换成手部", old=old), media, set(), 0)

    def test_voiceover_and_unknown_attachment(self):
        with tempfile.TemporaryDirectory() as folder:
            src = Path(folder, "source")
            dst = Path(folder, "package")
            board = src / "director" / "2026-12-16"
            board.mkdir(parents=True)
            (board / "voiceover.txt").write_bytes(b"test")
            transfer.boards(src, dst)
            self.assertEqual(
                (dst / "director/2026-12-16/voiceover.txt").read_bytes(), b"test"
            )
            (board / "other.wav").write_bytes(b"audio")
            with self.assertRaisesRegex(ValueError, "附件"):
                transfer.boards(src, Path(folder, "other"))

    def test_cancel(self):
        with (
            tempfile.TemporaryDirectory() as folder,
            patch.object(planner, "JOB", Path(folder)),
        ):
            Path(folder, "cancel").touch()
            with self.assertRaises(InterruptedError):
                planner.guard()

    def test_same_name_is_not_the_same_asset(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            project = root / "original"
            dst = root / "transfer"
            dst.mkdir()
            for name in ("template.concat", "template.json", "video.mp4"):
                (dst / name).write_bytes(b"a")
            args = dict(folder=dst, project=project)
            transfer.transfer(dict(args, action="seal"))
            transfer.transfer(dict(args, action="verify"))
            (dst / "video.mp4").write_bytes(b"b")
            with self.assertRaisesRegex(ValueError, "校验失败"):
                transfer.transfer(dict(args, action="verify"))


if __name__ == "__main__":
    unittest.main()
