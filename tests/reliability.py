"""Exercise the built CLI. Domain checks below run on restored bytes."""
import csv
import json
import os
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples/vision_graph"))
from replay import replay

BINARY = os.environ["ONEDP"]


class Reliability(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.pipeline = self.root / "data"
        self.pipeline.mkdir()

    def cli(self, *args):
        return subprocess.check_output([BINARY, *args], cwd=self.pipeline, text=True)

    def history(self, name, baseline, mutation, malformed):
        self.cli("init")
        path = self.pipeline / name
        versions = [baseline, mutation, malformed]
        for i, data in enumerate(versions, 1):
            path.write_bytes(data)
            self.assertEqual(self.cli("snapshot").strip(), str(i))
            if i > 1:
                diff = self.cli("diff", str(i - 1), str(i))
                self.assertEqual([line.split("\t")[:2] for line in diff.splitlines()],
                                 [["M", json.dumps(name)]])
        recovered = []
        for i, expected in enumerate(versions, 1):
            target = self.root / str(i)
            self.cli("restore", str(i), "--path", name, "--to", target)
            recovered.append(target.read_bytes())
            self.assertEqual(recovered[-1], expected)
        self.assertEqual(path.read_bytes(), malformed)
        return recovered

    def test_chat(self):
        prompt = dict(role="user", content="2+2?")
        answer = dict(role="assistant", content="4")

        def record(*messages):
            return (json.dumps(dict(messages=messages)) + "\n").encode()

        pair = record(prompt, answer)
        before, after, broken = self.history("chat.jsonl", pair * 2, pair + record(prompt),
                                             pair + b'{"messages":')
        def unanswered(data):
            return [i for i, line in enumerate(data.splitlines(), 1)
                    if json.loads(line)["messages"][-1]["role"] != "assistant"]

        self.assertEqual(unanswered(before), [])
        self.assertEqual(unanswered(after), [2])
        with self.assertRaises(json.JSONDecodeError):
            unanswered(broken)

    def test_series(self):
        start = b"time,value\n2026-01-01T00:00:00Z,1\n"
        before, after, broken = self.history(
            "series.csv", start + b"2026-01-01T01:00:00Z,2\n",
            start + b"2026-01-01T02:00:00Z,2\n", start + b"invalid,2\n")

        def interval(data):
            rows = csv.DictReader(data.decode().splitlines())
            a, b = [datetime.strptime(row["time"], "%Y-%m-%dT%H:%M:%SZ") for row in rows]
            return (b - a).total_seconds()

        self.assertEqual(interval(before), 3600)
        self.assertEqual(interval(after), 7200)
        with self.assertRaises(ValueError):
            interval(broken)
        profile = json.loads(self.cli("graph", "profile", "3", "series.csv"))
        self.assertEqual(profile["current"]["rows"], 2)

    def test_geojson(self):
        def point(longitude):
            geometry = dict(type="Point", coordinates=[longitude, 40])
            feature = dict(type="Feature", geometry=geometry, properties={})
            return json.dumps(dict(type="FeatureCollection", features=[feature])).encode()

        def coordinates(data):
            x, y = json.loads(data)["features"][0]["geometry"]["coordinates"]
            if not (-180 <= x <= 180 and -90 <= y <= 90):
                raise ValueError("outside coordinate range")
            return x, y

        before, after, broken = self.history("map.geojson", point(-74), point(-73), point(181))
        self.assertEqual(coordinates(before), (-74, 40))
        self.assertEqual(coordinates(after), (-73, 40))
        with self.assertRaisesRegex(ValueError, "outside coordinate range"):
            coordinates(broken)

    def test_tabular(self):
        self.history("sales.csv", b"id,total\na,2\nb,4\n", b"id,total\na,2\nb,8\n",
                     b"id,total\na\n")
        def profile(snapshot):
            return json.loads(self.cli("graph", "profile", snapshot, "sales.csv", "--from", "1"))

        good = profile("2")
        self.assertEqual(good["baseline"]["columns"]["total"]["mean"], 3)
        self.assertEqual(good["current"]["columns"]["total"]["mean"], 5)
        self.assertEqual(good["delta"]["columns"]["total"]["mean"], 2)
        bad = profile("3")
        self.assertEqual(bad["current"]["coverage"], "unknown")
        self.assertEqual(bad["current"]["reason"], "invalid_or_unsupported_shape")
        self.assertIsNone(bad["delta"])

    def test_images(self):
        header = b"P6\n1 1\n255\n"
        before, after, broken = self.history("pixel.ppm", header + b"abc", header + b"abd",
                                             header + b"ab")
        def pixel(data):
            if not data.startswith(header) or len(data) != len(header) + 3:
                raise ValueError("expected one RGB pixel")
            return tuple(data[len(header):])

        self.assertEqual(pixel(before), (97, 98, 99))
        self.assertEqual(pixel(after), (97, 98, 100))
        with self.assertRaisesRegex(ValueError, "expected one RGB pixel"):
            pixel(broken)

    def test_vision_graph(self):
        report = replay(self.root, BINARY)
        old, new = report["versions"]
        self.assertEqual(old["derived_leakage"], [])
        self.assertEqual(new["derived_leakage"], [["train:image:1", "validation:image:1"]])
        self.assertEqual(report["derived_changed_images"], ["train:image:2", "validation:image:1"])
        self.assertEqual(report["derived_lost_labels"], ["bike"])
        self.assertEqual(report["bike_before"]["neighbors"]["items"][0]["id"], "train:annotation:2")
        self.assertEqual(report["bike_after"]["neighbors"]["items"], [])
        self.assertEqual(report["profile"]["delta"]["columns"]["labels"]["mean"], -0.5)
        changes = {item["id"]: item for item in report["changes"]["changes"]["items"]}
        image = changes["train:image:2"]
        self.assertEqual(image["pixel_change"], "changed")
        self.assertEqual(image["declared_transformation"], "color_update")
        self.assertEqual(image["declaration_check"], "consistent_with_color_update")
        self.assertEqual(image["cause"], "unknown")
        self.assertEqual(changes["train:annotation:2"]["status"], "removed")
        for version in [old, new]:
            for image in version["images"].values():
                self.assertEqual(image["observed"]["image_file"]["digest"], image["sha256"])
                self.assertEqual(image["observed"]["pixel_dimensions"], [1, 1])
        self.assertEqual(set(report["traces"]), {"train", "validation"})
        for trace in report["traces"].values():
            self.assertEqual(trace["metric_delta"], -1)
            self.assertFalse(trace["code_changed"])
            self.assertEqual(trace["current"]["exit_code"], 0)


if __name__ == "__main__":
    unittest.main()
