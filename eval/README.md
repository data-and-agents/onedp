# Agent eval

Four tasks for a coding agent using the `onedp` CLI. Expected answers are in `agent_eval.py`, not in the task directories.

```sh
python3 eval/agent_eval.py setup /tmp/onedp-eval target/release/onedp .
# run an agent in each workdir listed in /tmp/onedp-eval/tasks.json
python3 eval/agent_eval.py check /tmp/onedp-eval target/release/onedp
```

The harness is not part of the published crate.
