"""Synthetic annotations with a low-confidence pedestrian class."""

import json
import sys
from pathlib import Path

output = Path("annotations.json")
if "--crash" in sys.argv:
    output.write_text("partial")
    sys.exit(1)

annotations = [
    {"image": "a.png", "label": "vehicle", "confidence": 0.91},
    {"image": "b.png", "label": "pedestrian_child", "confidence": 0.62},
    {"image": "c.png", "label": "person", "confidence": 0.85},
]
threshold = 0.7 if "--prune" in sys.argv else 0.4
kept = [row for row in annotations if row["confidence"] >= threshold]
output.write_text(json.dumps(kept))

children = sum(row["label"] == "pedestrian_child" for row in kept)
Path("metrics.json").write_text(json.dumps({"pedestrian_child": children}))
