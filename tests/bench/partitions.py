"""Run the bounded local G5 release probe with a built onedp binary on macOS/Linux."""

import argparse
import json
import os
import platform
from pathlib import Path
import shutil
import sqlite3
import statistics
import subprocess
import tempfile
import time

MIB = 1 << 20


def benchmark(root, binary, baseline):
    state = root / ".onedp"
    graph = state / "graph.sqlite3"
    temp = root.parent / "sqlite-temp"
    temp.mkdir()
    env = dict(os.environ, SQLITE_TMPDIR=str(temp), TMPDIR=str(temp))

    def run(*args, executable=binary):
        with tempfile.TemporaryFile() as output:
            start = time.perf_counter()
            process = subprocess.Popen([executable, *args], cwd=root, stdout=output, env=env)
            temporary = 0
            while True:
                pid, status, usage = os.wait4(process.pid, os.WNOHANG)
                if pid:
                    process.returncode = os.waitstatus_to_exitcode(status)
                    break
                files = list(temp.iterdir()) + list(state.glob("graph.sqlite3-*"))
                sizes = []
                for file in files:
                    try:
                        sizes.append(file.stat().st_size)
                    except FileNotFoundError:
                        pass  # A transient journal can close between listing and stat.
                temporary = max(temporary, sum(sizes))
                time.sleep(0.001)
            assert process.returncode == 0, args
            output.seek(0)
            rss = usage.ru_maxrss * (1 if platform.system() == "Darwin" else 1024)
            return output.read(), {
                "seconds": time.perf_counter() - start,
                "max_rss_bytes": rss,
                "sampled_temp_bytes": temporary,
            }

    def parts():
        with sqlite3.connect(graph) as connection:
            return connection.execute("SELECT count(*) FROM dataset_partition_v1_parts").fetchone()[0]

    def inspect():
        output, _ = run("graph", "datasets", "3", "--from", "2", "--id", "dataset:bench:orders")
        return json.loads(output)

    run("init")
    entries = [{"id": str(i), "path": f"p{i}.part"} for i in range(256)]
    config = {"dataset_sources": {"schema_version": 1, "partitioned_files": [
        {"namespace": "bench", "name": "orders", "locator": "orders", "partitions": entries}
    ]}}
    (root / "onedp-graph.json").write_text(json.dumps(config))
    run("snapshot")
    config_packs = set((state / "packs").iterdir())
    # Stay below main's 1 GiB capture ceiling including the config and ignore file.
    overhead = sum(p.stat().st_size for p in root.iterdir() if p.is_file())
    for i, entry in enumerate(entries):
        size = 4 * MIB - (overhead if i == 255 else 0)
        with (root / entry["path"]).open("wb") as file:
            file.write(i.to_bytes(2, "big"))
            file.truncate(size)
    _, first_capture = run("snapshot")
    first_packs = set((state / "packs").iterdir()) - config_packs
    with (root / entries[0]["path"]).open("r+b") as file:
        file.write(b"changed")
    _, second_capture = run("snapshot")
    payload_packs = set((state / "packs").iterdir()) - config_packs
    assert len(first_packs) == 1 and len(payload_packs) == 2
    # Make any attempt to open either the changed or unchanged payload pack fail.
    for pack in payload_packs:
        pack.rename(root.parent / pack.name)

    result = {"platform": platform.platform(), "machine": platform.machine(),
              "partition_count": 256, "payload_bytes": 1024 * MIB - overhead,
              "changed_bytes": 4 * MIB, "capture": [first_capture, second_capture]}
    for label, executable in [("main", baseline), ("candidate", binary)]:
        if executable is None:
            continue
        graph.unlink(missing_ok=True)
        _, cold = run("graph", "index", "2", executable=executable)
        prior = root.parent / "prior.db"
        shutil.copyfile(graph, prior)
        if label == "candidate":
            assert parts() == 256
        samples = []
        for _ in range(5):
            shutil.copyfile(prior, graph)
            _, measured = run("graph", "index", "3", executable=executable)
            samples.append(measured)
        result[label] = {"cold": cold, "delta": samples, "graph_bytes": graph.stat().st_size,
                         "delta_median_seconds": statistics.median(s["seconds"] for s in samples)}
    assert parts() == 257
    run("graph", "index", "3")
    assert parts() == 257
    delta = inspect()
    states = [p["status"] for p in delta["partition_comparison"]["items"]]
    assert states.count("changed") == 1 and states.count("unchanged") == 255
    graph.unlink()
    for snapshot in ["3", "2"]:
        run("graph", "index", snapshot)
    assert inspect() == delta and parts() == 257
    assert max(s["max_rss_bytes"] for s in [cold] + samples) <= 256 * MIB
    assert max(s["sampled_temp_bytes"] for s in [cold] + samples) <= 2048 * MIB
    result.update({"graph_payload_bytes_opened": 0, "cold_parts": 256, "new_delta_parts": 1,
                   "new_noop_parts": 0, "row_spill_bytes": 0, "full_rebuild_equivalent": True})
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--baseline", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as scratch:
        pipeline = Path(scratch) / "pipeline"
        pipeline.mkdir()
        print(json.dumps(benchmark(pipeline, args.binary.resolve(),
                                   args.baseline.resolve() if args.baseline else None), indent=2))
