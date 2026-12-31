"""Run a reference pipeline offline against checked GrassClover inputs."""
import argparse
import csv
import hashlib
import io
import json
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from source import MEMBERS, URL, check, load

STAGES = ("normalize", "derive")


def cli(root, *args):
    command = ["onedp", *map(str, args)]
    print(f"$ {shlex.join(command)}", flush=True)
    result = subprocess.run(command, cwd=root, check=True, text=True, stdout=subprocess.PIPE)
    print(result.stdout, end="", flush=True)
    return result.stdout


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def verify_biomass(root, before, after, stage, original):
    check(len(cli(root, "diff", before, after).splitlines()) == 1, "Expected one modified CSV")
    raw = csv.DictReader(io.StringIO(original.decode("utf-8-sig")),
                         delimiter=";" if stage == "normalize" else ",")
    with (root / "biomass.csv").open(encoding="utf-8", newline="") as current:
        output = csv.DictReader(current)
        rows = list(output)
    check(len(rows) == 261, "Expected 261 training rows")
    if stage == "derive":
        check(rows[0].get("dry_clover_pct") == "20.58", "Unexpected derived percentage")
        check(all(0 <= float(row.pop("dry_clover_pct")) <= 100 for row in rows),
              "Derived percentages fell outside 0–100")
    check(list(raw) == rows, "Source rows or values changed")
    cli(root, "graph", "context", after)
    report = json.loads(cli(root, "graph", "discover", after))
    sources = report["sources"]
    check(not report["scan_truncated"] and not sources["truncated"], "Incomplete graph discovery")
    (source,) = [item for item in sources["items"] if item["path"] == "biomass.csv"]
    expected = "dry_clover_pct" if stage == "derive" else "dry_clover_fraction"
    check(any(field["path"] == [expected] for field in source["schema"]["fields"]),
          f"Missing sampled field {expected}")


def run_stage(root, recipe, stage, primary):
    original = (root / primary).read_bytes()
    command = ["python3", "-I", "-B", f"{recipe}.py", stage]
    write_json(root / "onedp.json", {"command": command})
    result = cli(root, "run")
    after = int(re.fullmatch(r"Snapshot (\d+)\n", result)[1])
    post = json.loads(cli(root, "lineage", after))
    before = post["snapshot"]["run"]["before"]
    pre = json.loads(cli(root, "lineage", before))
    check(post["snapshot"]["parent"] == before and
          post["snapshot"]["run"] == {"before": before, "command": command, "exit_code": 0},
          "Unexpected execution lineage")
    check(all(pre["files"][name] == post["files"][name]
              for name in (f"{recipe}.py", "onedp.json", "DATA.md", "source.json")),
          "Code, command, or attribution changed during execution")
    check(pre["files"][primary]["digest"] == hashlib.sha256(original).hexdigest(),
          "Unexpected input digest in lineage")
    verify_biomass(root, before, after, stage, original)

    with tempfile.TemporaryDirectory(prefix="verify-restore-", dir=root.parent) as scratch:
        restored = Path(scratch) / primary
        cli(root, "restore", before, "--path", primary, "--to", restored)
        check(restored.read_bytes() == original, "Restored bytes differ from the input")
    print(f"{stage}: before {before}, after {after}; output, graph, and recovery verified.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recipe", choices=MEMBERS)
    parser.add_argument("cache", type=Path)
    args = parser.parse_args()
    recipe = args.recipe
    if not shutil.which("onedp"):
        parser.exit(1, "Install onedp and add its bin directory to PATH.\n")
    try:
        data = load(recipe, args.cache)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{error}\nUse the documented opt-in download to prepare the source cache.\n")

    workspace = Path(tempfile.mkdtemp(prefix=f"onedp-{recipe}-")).resolve()
    root = workspace / "pipeline"
    print(f"Pipeline: {root}", flush=True)
    try:
        root.mkdir()
        here = Path(__file__).resolve().parent
        for name in (f"{recipe}.py", "DATA.md"):
            shutil.copyfile(here / name, root / name)
        member, _, _, _, digest = MEMBERS[recipe]
        primary = "biomass.csv"
        (root / primary).write_bytes(data)
        write_json(root / "source.json", {"archive": URL, "member": member, "sha256": digest})
        cli(root, "init", "--graph")
        for stage in STAGES:
            run_stage(root, recipe, stage, primary)
        cli(root, "log")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"{error}\nPipeline retained at {root}. Inspect onedp log and status before retrying.")


if __name__ == "__main__":
    main()
