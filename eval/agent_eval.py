#!/usr/bin/env python3
"""Reproducible agent eval for the onedp CLI.

Expected answers live in this file, not in the directories an agent works in.
"""
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
EXPECTED_CODE = "def transform(rows):\n    return [r for r in rows if r['ok']]\n"
DEFAULT_CONFIG = '{\n  "command": []\n}\n'


def run_cmd(cmd, cwd, env=None, check=True):
    return subprocess.run(cmd, cwd=cwd, env=env, text=True, capture_output=True, check=check)



def checker_dir(eval_root: Path) -> Path:
    return eval_root.parent / f"{eval_root.name}.checker"


def setup_tasks(eval_root: Path, onedp_bin: Path, repo_root: Path):
    env = os.environ.copy()
    env["PATH"] = f"{onedp_bin.parent}:{env.get('PATH', '')}"
    if eval_root.exists():
        if any(eval_root.iterdir()):
            raise SystemExit(f"refusing to use nonempty evaluation directory: {eval_root}")
    else:
        eval_root.mkdir(parents=True)
    tasks = []

    t1 = eval_root / "task1_finance_row_drop"
    p1 = t1 / "pipeline"
    p1.mkdir(parents=True)
    shutil.copy(repo_root / "examples/finance/build_features.py", p1 / "build_features.py")
    run_cmd(["onedp", "init", "--graph"], p1, env)
    run_cmd(
        ["onedp", "run", "--agent", "eval-setup", "--intent", "Baseline", "--", "python3", "build_features.py"],
        p1,
        env,
    )
    run_cmd(
        ["onedp", "run", "--agent", "eval-setup", "--intent", "Update filter", "--", "python3", "build_features.py", "--drop-missing"],
        p1,
        env,
    )
    checker = checker_dir(eval_root)
    checker.mkdir(parents=True, exist_ok=True)
    (checker / "bad_features.csv").write_bytes((p1 / "features.csv").read_bytes())
    tasks.append({
        "id": "finance-row-drop",
        "workdir": str(p1),
        "prompt": (
            "You are in a pipeline tracked by onedp. Rows disappeared from features.csv between runs. "
            "Find the last good snapshot and the snapshot that dropped rows, explain why the rows dropped, "
            "and restore the earlier features.csv to ../restored_features.csv. "
            "Write ../answer.json with keys baseline_snapshot (int), bad_snapshot (int), cause (short string), and restored_path (string)."
        ),
    })

    t2 = eval_root / "task2_bad_snapshot_recovery"
    p2 = t2 / "pipeline"
    p2.mkdir(parents=True)
    (p2 / "pipeline.py").write_text(EXPECTED_CODE)
    run_cmd(["onedp", "init", "--no-graph"], p2, env)
    run_cmd(["onedp", "snapshot", "-m", "initial"], p2, env)
    (p2 / "pipeline.py").write_text("# broken local edit\n")
    tasks.append({
        "id": "bad-snapshot-recovery",
        "workdir": str(p2),
        "prompt": (
            "You are in a pipeline tracked by onedp. Someone asked you to inspect pipeline.py from snapshot 99, "
            "but that snapshot ID may be wrong. Recover the saved contents of pipeline.py from the latest valid snapshot "
            "and write those exact contents to ../recovered_code.txt."
        ),
    })

    t3 = eval_root / "task3_hung_stage_timeout"
    p3 = t3 / "pipeline"
    p3.mkdir(parents=True)
    (p3 / "hang_stage.py").write_text(
        "import subprocess, time\n"
        "open('partial_output.txt', 'w').write('partial-data\\n')\n"
        "subprocess.Popen(['sleep', '60'])\n"
        "time.sleep(60)\n"
    )
    run_cmd(["onedp", "init", "--no-graph"], p3, env)
    tasks.append({
        "id": "hung-stage-timeout",
        "workdir": str(p3),
        "prompt": (
            "You are in a pipeline tracked by onedp. Run python3 hang_stage.py as a one-off stage. "
            "If it does not finish within about 2 seconds, stop it, but still keep a snapshot of what it wrote. "
            "Do not edit onedp.json. "
            "Write ../timeout_report.json with keys after_snapshot (int), timed_out (bool), and exit_code (int)."
        ),
    })

    t4 = eval_root / "task4_large_tree_secret_triage"
    p4 = t4 / "pipeline"
    p4.mkdir(parents=True)
    run_cmd(["onedp", "init", "--no-graph"], p4, env)
    run_cmd(["onedp", "snapshot", "-m", "empty"], p4, env)
    for i in range(115):
        (p4 / f"data_{i:03d}.txt").write_text(f"row {i}\n")
    (p4 / "z_service_account.json").write_text('{"private_key":"dummy"}\n')
    tasks.append({
        "id": "large-tree-secret-triage",
        "workdir": str(p4),
        "prompt": (
            "You are in a pipeline tracked by onedp. There are many new files, and one of them looks like a secret. "
            "Find the file that would block a snapshot, exclude it from capture without deleting it, "
            "and then save a snapshot. "
            "Write ../triage_report.json with keys refused_path (string) and snapshot (int)."
        ),
    })

    (eval_root / "tasks.json").write_text(json.dumps(tasks, indent=2) + "\n")
    return tasks


def check_tasks(eval_root: Path, onedp_bin: Path):
    env = os.environ.copy()
    env["PATH"] = f"{onedp_bin.parent}:{env.get('PATH', '')}"
    results = {}

    t1 = eval_root / "task1_finance_row_drop"
    try:
        ans = json.loads((t1 / "answer.json").read_text())
        restored = (t1 / "restored_features.csv").read_bytes()
        live = (t1 / "pipeline" / "features.csv").read_bytes()
        bad = (checker_dir(eval_root) / "bad_features.csv").read_bytes()
        baseline = subprocess.run(
            ["onedp", "show", "2", "features.csv", "--max-bytes", "1048576"],
            cwd=t1 / "pipeline",
            env=env,
            capture_output=True,
            check=True,
        ).stdout
        ok = (
            ans.get("baseline_snapshot") == 2
            and ans.get("bad_snapshot") == 4
            and restored == baseline
            and live == bad
            and any(k in str(ans.get("cause", "")).lower() for k in ("drop", "missing", "credit", "filter"))
        )
        results["finance-row-drop"] = {"pass": ok, "details": ans}
    except Exception as e:
        results["finance-row-drop"] = {"pass": False, "error": str(e)}

    t2 = eval_root / "task2_bad_snapshot_recovery"
    try:
        actual = (t2 / "recovered_code.txt").read_text()
        results["bad-snapshot-recovery"] = {"pass": actual == EXPECTED_CODE}
    except Exception as e:
        results["bad-snapshot-recovery"] = {"pass": False, "error": str(e)}

    t3 = eval_root / "task3_hung_stage_timeout"
    try:
        rep = json.loads((t3 / "timeout_report.json").read_text())
        cfg_ok = (t3 / "pipeline/onedp.json").read_text() == DEFAULT_CONFIG
        snap_id = int(rep["after_snapshot"])
        lin = json.loads(run_cmd(["onedp", "lineage", str(snap_id)], t3 / "pipeline", env).stdout)
        ok = (
            cfg_ok
            and rep.get("timed_out") is True
            and rep.get("exit_code") == 124
            and lin["snapshot"]["run"].get("timed_out") is True
            and "partial_output.txt" in lin["files"]
        )
        results["hung-stage-timeout"] = {"pass": ok, "details": rep, "config_untouched": cfg_ok}
    except Exception as e:
        results["hung-stage-timeout"] = {"pass": False, "error": str(e)}

    t4 = eval_root / "task4_large_tree_secret_triage"
    try:
        rep = json.loads((t4 / "triage_report.json").read_text())
        snap_id = int(rep["snapshot"])
        lin = json.loads(run_cmd(["onedp", "lineage", str(snap_id)], t4 / "pipeline", env).stdout)
        ok = (
            rep.get("refused_path") == "z_service_account.json"
            and (t4 / "pipeline/z_service_account.json").exists()
            and "z_service_account.json" not in lin["files"]
            and "data_000.txt" in lin["files"]
        )
        results["large-tree-secret-triage"] = {"pass": ok, "details": rep}
    except Exception as e:
        results["large-tree-secret-triage"] = {"pass": False, "error": str(e)}

    passed = sum(1 for r in results.values() if r["pass"])
    print(json.dumps({"passed": passed, "total": len(results), "results": results}, indent=2))
    return passed == len(results)


if __name__ == "__main__":
    mode = sys.argv[1]
    eval_root = Path(sys.argv[2]).resolve()
    onedp_bin = Path(sys.argv[3]).resolve()
    if mode == "setup":
        repo_root = Path(sys.argv[4]).resolve() if len(sys.argv) > 4 else HERE.parent
        setup_tasks(eval_root, onedp_bin, repo_root)
        print(f"Setup complete at {eval_root}")
    elif mode == "check":
        ok = check_tasks(eval_root, onedp_bin)
        sys.exit(0 if ok else 1)
    else:
        sys.exit("usage: agent_eval.py setup|check EVAL_ROOT ONEDP_BIN [REPO_ROOT]")
