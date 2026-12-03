"""Whale file selection through the bundled native parser."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


WORKER = Path(__file__).resolve().parents[3] / "target/runtime/vntextpatch" / (
    "GameL10n.VnTextPatch.exe" if os.name == "nt" else "GameL10n.VnTextPatch"
)


@unittest.skipUnless(WORKER.is_file(), "requires the native VNTextPatch worker")
class WhaleProbeTest(unittest.TestCase):
    def test_each_file_needs_a_text_command_or_named_quotation(self):
        samples = {
            "notes.txt": "【更新情報】（2026/1/1）\n■表示を修正しました。",
            "form.txt": "【お問い合わせ】\nお名前を記入してください。\n【記入欄】「　」",
            "query.txt": "SELECT * FROM scenes\n対象を選択します。",
            "settings.txt": "CS 1,2\n設定を保存します。",
            "thought.txt": "【花子】（どうしよう）",
            "speech": "【花子,S002_A_0020】「こんにちは」  ",
            "choice.txt": 'SELECT "行く,*yes","帰る,*no"',
            "caption.txt": 'CS 1,"出発しよう"',
            "scene.txt": 'MS.HS "また会おう"\n朝が来た。\n【花子】（どうしよう）',
        }
        with tempfile.TemporaryDirectory() as directory:
            for name, content in samples.items():
                (Path(directory) / name).write_bytes(content.encode("cp932"))

            request = dict(protocolVersion=1, operation="probe", format="Whale", sourceDirectory=directory)
            reply = subprocess.run([WORKER], input=json.dumps(request), encoding="utf-8",
                                   capture_output=True, check=True, timeout=15)
            self.assertEqual(json.loads(reply.stdout)["probe"]["requiredFiles"],
                             ["caption.txt", "choice.txt", "scene.txt", "speech"])
