"""Generate two tiny COCO datasets with overlapping local IDs."""
import json
import sys
from pathlib import Path

changed = sys.argv[1] == "changed"
datasets = []
counts = []
for split, pixels in [("train", [10, 20]), ("validation", [30])]:
    if changed:
        pixels = [10, 21] if split == "train" else [10]
    directory = Path(split)
    directory.mkdir(exist_ok=True)
    images = []
    annotations = []
    for i, red in enumerate(pixels, 1):
        name = f"{i}.ppm"
        (directory / name).write_bytes(b"P6\n1 1\n255\n" + bytes([red, 0, 0]))
        images.append(dict(id=i, file_name=name, height=1, width=1))
        if not (changed and i == 2):
            annotations.append(dict(id=i, image_id=i, category_id=i, bbox=[0, 0, 1, 1]))
    categories = [dict(id=1, name="car"), dict(id=2, name="bike")]
    path = f"{split}.json"
    Path(path).write_text(json.dumps(dict(images=images, annotations=annotations,
                                          categories=categories)))
    datasets.append(dict(id=split, annotations=path, images=split))
    if changed and split == "train":
        datasets[-1]["transformations"] = [dict(image_id=2, kind="color_update")]
    counts.append(dict(split=split, labels=len(annotations)))

Path("onedp-graph.json").write_text(json.dumps(dict(datasets=datasets)))
Path("counts.json").write_text(json.dumps(counts))
Path("metrics.json").write_text(json.dumps(dict(labels=sum(c["labels"] for c in counts))))
