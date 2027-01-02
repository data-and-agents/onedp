"""A tiny synthetic loan table with one missing credit score."""

import csv
import json
import sys
from pathlib import Path

output = Path("features.csv")
if "--crash" in sys.argv:
    output.write_text("partial")
    sys.exit(1)

loans = [(1, 710, 0), (2, None, 1), (3, 660, 0), (4, 690, 1)]
if "--drop-missing" in sys.argv:
    loans = [row for row in loans if row[1] is not None]

with output.open("w", newline="") as stream:
    writer = csv.writer(stream)
    writer.writerow(["id", "credit_score", "default_label"])
    for key, score, label in loans:
        writer.writerow([key, 690 if score is None else score, label])

rate = sum(label for _, _, label in loans) / len(loans)
Path("metrics.json").write_text(json.dumps({"default_rate": rate}))
