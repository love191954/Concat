# SPDX-License-Identifier: AGPL-3.0-or-later
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import caption_engine as engine
import worker


class Captions(unittest.TestCase):
    def render(self, text, limit=16, ask=False):
        words = [dict(text=c, start=i/5, end=(i+1)/5) for i, c in enumerate(text)]
        result = engine.segment(words, limit, ask)
        for cue in result:
            self.assertEqual(cue["text"], "".join(w["text"] for w in cue["words"]).strip())
            self.assertLess(cue["start"], cue["end"])
        self.assertTrue(all(a["end"] <= b["start"] for a, b in zip(result, result[1:])))
        return [cue["text"] for cue in result]

    def test_titles_and_punctuation(self):
        self.assertEqual(self.render("读《红楼梦》，也读《西游记》！"), ["读《红楼梦》也读《西游记》"])
        self.assertEqual(self.render("。！？"), [])
        self.assertEqual(self.render(""), [])

    def test_boundaries(self):
        for term in ("工作人员", "志愿者", "2021年", "《一本很长很长的书名》"):
            text = "我们一起来到这里" + term + "一起努力"
            parts = self.render(text, 10)
            self.assertIn(term, max((x for x in parts if term in x), key=len, default=""))
            self.assertEqual("".join(parts), text)

    def test_review_or_skip(self):
        with patch.object(engine, "review", return_value={"0": "迫不及待", "1": "已经"}):
            self.assertEqual(self.render("迫不急待以经", ask=True), ["迫不及待已经"])
        with patch.object(engine, "review", return_value={}):
            self.assertEqual(self.render("迫不急待", ask=True), ["迫不急待"])

    def test_local_terms(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "caption-terms.json"
            path.write_text(json.dumps({"杨州":"扬州"}), encoding="utf8")
            with patch.object(engine, "__file__", str(path)):
                self.assertEqual(self.render("欢迎来到杨州。"), ["欢迎来到扬州"])

    def test_mode_switch(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(worker, "DATA", Path(folder)/"tts"):
            self.assertFalse(worker.standard("tts"))
            (Path(folder)/"tts-mode.txt").write_text("original", encoding="utf-8-sig")
            self.assertTrue(worker.standard("tts"))
            self.assertFalse(worker.standard("asr"))
