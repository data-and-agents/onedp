# Run the GrassClover biomass pipeline

For an agent-guided run, see the [onedp skill setup](../../README.md#set-up-the-agent-skill).

> Help me run the onedp GrassClover biomass example. Tell me what it needs before we start. Show what changed, check that every row was kept, and show me how to recover the original data.

Use Python 3.9 or newer and an installed `onedp` on `PATH`.

## Fetch and verify the source

Review the [data terms and full citation](DATA.md). From the checkout, choose
a cache outside the checkout and any initialized pipeline.

```sh
cache="$(mktemp -d)"
python3 -B examples/grassclover/source.py biomass "$cache"
```

The downloader requests a pinned byte range from the AI Lab copy of the
archive and verifies the CSV’s size and digest. It verifies an existing
cached CSV before reuse. If the server does not provide the range, use a
verified copy of the exact member and run the same command.

## Run and recover

```sh
python3 -B examples/grassclover/run.py biomass "$cache"
```

The runner uses the cached input without network access and prints the new
pipeline directory. The normalize stage converts the CSV encoding and
delimiter in snapshots 1 and 2. The derive stage adds the dry clover
percentage in snapshots 3 and 4. The runner checks that all 261 source rows
and their order are preserved. It verifies byte recovery at each stage.

From the printed pipeline directory, inspect the evidence and restore the
original CSV to a fresh path.

```sh
onedp log
onedp diff 3 4
onedp graph discover 4
onedp restore 1 --path biomass.csv --to ../original-biomass.csv
```

Discovery samples schema information. Use the saved CSVs to verify row-level
changes. Keep the source identity and attribution with the pipeline.
