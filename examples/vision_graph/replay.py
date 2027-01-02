"""Query pinned native evidence and join restored images across splits."""
import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def files(directory):
    return {str(p.relative_to(directory)): p.read_bytes()
            for p in directory.rglob("*") if p.is_file() and ".onedp" not in p.parts}


def version(directory, snapshot, graph):
    mappings = json.loads((directory / "onedp-graph.json").read_text())["datasets"]
    images = {}
    labels = {}
    for index, mapping in enumerate(mappings):
        split = mapping["id"]
        path = mapping["annotations"]
        data = json.loads((directory / path).read_text())
        categories = {c["id"]: c["name"] for c in data["categories"]}
        for image in data["images"]:
            entity = f'{split}:image:{image["id"]}'
            evidence = graph("explain", snapshot, entity)["evidence"]
            source = evidence["image_file"]["path"]
            digest = hashlib.sha256((directory / source).read_bytes()).hexdigest()
            images[entity] = dict(path=source, sha256=digest, split=split,
                                  declaration=f"onedp-graph.json#/datasets/{index}",
                                  observed=evidence)
        for i, annotation in enumerate(data["annotations"]):
            entity = f'{split}:annotation:{annotation["id"]}'
            labels[entity] = dict(image=f'{split}:image:{annotation["image_id"]}',
                                  label=categories[annotation["category_id"]],
                                  category=f'{split}:category:{annotation["category_id"]}',
                                  source=f"{path}#/annotations/{i}")
    leakage = [[a, b] for a, x in images.items() for b, y in images.items()
               if a < b and x["split"] != y["split"] and x["sha256"] == y["sha256"]]
    return dict(snapshot=snapshot, datasets=mappings, images=images,
                annotations=labels, derived_leakage=leakage)


def replay(root, binary):
    pipeline = root / "pipeline"
    pipeline.mkdir()
    shutil.copyfile(Path(__file__).with_name("curate.py"), pipeline / "curate.py")

    def cli(*args):
        return subprocess.check_output([binary, *args], cwd=pipeline, text=True)

    def graph(*args):
        return json.loads(cli("graph", *args))

    cli("init", "--graph")
    for stage in ["baseline", "changed"]:
        command = [sys.executable, "curate.py", stage]
        (pipeline / "onedp.json").write_text(json.dumps(dict(command=command)))
        cli("run", "--agent", "demo", "--intent", stage)
        if stage == "baseline":
            baseline = files(pipeline)
    damaged = files(pipeline)
    versions = []
    for snapshot in ["2", "4"]:
        destination = root / snapshot
        cli("restore", snapshot, "--to", destination)
        versions.append(version(destination, snapshot, graph))
    if files(root / "2") != baseline or files(root / "4") != damaged or files(pipeline) != damaged:
        raise RuntimeError("restore mismatch or live tree changed")

    old, new = versions
    changed = [key for key, item in old["images"].items()
               if item["sha256"] != new["images"][key]["sha256"]]

    def names(v):
        return {a["label"] for a in v["annotations"].values()}

    traces = {d["id"]: graph("trace", "2", "4", "--code", "curate.py",
                             "--dataset", d["annotations"], "--metric", "metrics.json",
                             "--pointer", "/labels") for d in new["datasets"]}
    report = dict(versions=versions, traces=traces,
                  changes=graph("changes", "3", "4", "--dataset", "train"),
                  profile=graph("profile", "4", "counts.json", "--from", "2"),
                  bike_before=graph("neighbors", "2", "train:category:2"),
                  bike_after=graph("neighbors", "4", "train:category:2"),
                  derived_changed_images=changed, derived_lost_labels=sorted(names(old) - names(new)))
    (root / "evidence.json").write_text(json.dumps(report, indent=2))
    return report


if __name__ == "__main__":
    root = Path(tempfile.mkdtemp())
    print(root)
    report = replay(root, "onedp")
    print("Lost labels", report["derived_lost_labels"])
    print("Changed images", report["derived_changed_images"])
    print("Leakage", report["versions"][1]["derived_leakage"])
    print("Label delta", report["traces"]["train"]["metric_delta"])
