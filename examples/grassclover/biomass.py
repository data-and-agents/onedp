"""Normalize the official biomass labels and derive a clover percentage."""
import csv
import io
import sys
from decimal import Decimal, ROUND_HALF_UP
from pathlib import Path

path = Path("biomass.csv")
stage = sys.argv[1]
if stage not in {"normalize", "derive"}:
    sys.exit(f"Unknown stage: {stage}")
with path.open(encoding="utf-8-sig", newline="") as source:
    reader = csv.DictReader(source, delimiter=";" if stage == "normalize" else ",")
    columns = reader.fieldnames
    rows = list(reader)
if not columns or len(columns) != 20 or not {"image_file_name", "dry_clover_fraction"} <= set(columns):
    sys.exit("Expected the 20-column GrassClover biomass training schema")
if any(None in row or None in row.values() for row in rows):
    sys.exit("Unexpected biomass row width")
ids = [row["image_file_name"] for row in rows]
if not all(ids) or len(ids) != len(set(ids)):
    sys.exit("Expected unique, nonempty image names")

if stage == "derive":
    columns = [*columns, "dry_clover_pct"]
    for row in rows:
        fraction = Decimal(row["dry_clover_fraction"])
        if not fraction.is_finite() or not 0 <= fraction <= 1:
            sys.exit("Expected a finite dry_clover_fraction between zero and one")
        row["dry_clover_pct"] = (100 * fraction).quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)

output = io.StringIO(newline="")
writer = csv.DictWriter(output, columns, lineterminator="\n")
writer.writeheader()
writer.writerows(rows)
path.write_bytes(output.getvalue().encode("utf-8"))
