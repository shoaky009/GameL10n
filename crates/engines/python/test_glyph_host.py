"""CP932 planning and encoding through the shared component bridge."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from adapters.components import gamel10n_host as host


class GlyphHostTest(unittest.TestCase):
    def setUp(self):
        limit = patch.object(host, "_GLYPH_BATCH_SIZE", 2)
        limit.start()
        self.addCleanup(limit.stop)

    def test_plan_keeps_output_and_reserved_characters_separate(self):
        request = dict(texts=["overridden"], preservedTexts=("あ", "あう", "　"), map={"1": 2})
        output = ["😀京", "京", "😀"]
        with patch.object(host, "invoke", return_value={"result": {"map": request["map"]}}) as invoke:
            result = host.component("glyph_plan", request, texts=output, allowedSlots=[1])
        self.assertEqual(result, {"map": request["map"]})
        invoke.assert_called_once_with("component", dict(
            operation="glyph_plan", texts=["京😀"], preservedTexts=["　あう"], map={"1": 2}, allowedSlots=[1]))
        self.assertEqual(request["preservedTexts"], ("あ", "あう", "　"))
        self.assertEqual(output, ["😀京", "京", "😀"])

    def test_encoding_preserves_occurrences_order_and_parameters_across_batches(self):
        request = dict(operation="build", texts=["one", "", "two", "one", "last"], toolPaths={"hostCommand": ["x"]})
        mapping = {"57600": 27721}
        with patch.object(host, "invoke", side_effect=lambda _, p: {"result": {"values": p["texts"]}}) as invoke:
            result = host.component("glyph_encode", request, map=mapping)
        self.assertEqual(result, {"values": ["one", "", "two", "one", "last"]})
        self.assertEqual(request["operation"], "build")
        self.assertEqual(len(request["texts"]), 5)
        self.assertEqual([call.args for call in invoke.call_args_list], [
            ("component", dict(request, operation="glyph_encode", texts=batch, map=mapping))
            for batch in (["one", ""], ["two", "one"], ["last"])
        ])

    def test_failed_or_short_batch_cannot_return_partial_results(self):
        for failure in (RuntimeError("unmapped"), {"result": {"values": ["only one"]}}):
            with self.subTest(failure=failure), patch.object(
                host, "invoke", side_effect=[{"result": {"values": ["a", "b"]}}, failure]
            ) as invoke, self.assertRaises(RuntimeError):
                host.component("glyph_encode", texts=["a", "b", "c", "d", "e"])
            self.assertEqual(invoke.call_count, 2)

    def test_small_batches_invalid_plans_and_unrelated_operations_are_forwarded(self):
        for operation, texts in [
            ("glyph_encode", []), ("glyph_encode", ("a", "b")), ("glyph_plan", ["a", "a"]),
            ("glyph_plan", ["a", None, "b"]), ("glyph_plan", "invalid"), ("other", ["a"] * 3),
        ]:
            with self.subTest(operation=operation, texts=texts), patch.object(
                host, "invoke", return_value={"result": {"other": True}}
            ) as invoke:
                self.assertEqual(host.component(operation, texts=texts), {"other": True})
                invoke.assert_called_once_with("component", dict(operation=operation, texts=texts))


if __name__ == "__main__":
    unittest.main()
