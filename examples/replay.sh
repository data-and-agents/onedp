#!/bin/sh
set -eu

case "${1:-}" in
    finance)
        code=build_features.py
        dataset=features.csv
        pointer=/default_rate
        change=--drop-missing
        intent="Drop loans without a credit score"
        ;;
    vision)
        code=curate.py
        dataset=annotations.json
        pointer=/pedestrian_child
        change=--prune
        intent="Raise the confidence threshold to 0.7"
        ;;
    *)
        echo "Usage: sh examples/replay.sh finance|vision" >&2
        exit 2
        ;;
esac

root=$(mktemp -d)
echo "Example directory: $root"
mkdir "$root/pipeline"
cp "$(dirname "$0")/$1/$code" "$root/pipeline/"
cd "$root/pipeline"
onedp init --graph

run_stage() {
    printf '{"command":["python3","%s"%s]}\n' "$code" "$2" > onedp.json
    onedp run --agent demo --intent "$1"
}

trace_metric() {
    onedp graph trace "$1" "$2" --code "$code" --dataset "$dataset" \
        --metric metrics.json --pointer "$pointer" --human
}

run_stage "Build baseline" ""
cp "$dataset" ../baseline
run_stage "$intent" ",\"$change\""
onedp graph profile 4 "$dataset" --from 2
trace_metric 2 4

if run_stage "Simulate an interrupted write" ',"--crash"'; then
    echo "Expected the pipeline to fail" >&2
    exit 1
else
    test "$?" -eq 1
fi
onedp lineage 6
trace_metric 4 6
onedp restore 2 --to ../recovered
cmp ../baseline "../recovered/$dataset"
test "$(cat "$dataset")" = partial
echo "Verified the recovered dataset. The interrupted file remains in pipeline/."
