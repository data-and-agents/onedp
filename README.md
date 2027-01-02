# onedp

**[Visit onedp.dev](https://onedp.dev)**

Build data pipelines with agents. Version every meaningful change. Give future agents the context to understand, reproduce and improve them.

- **CLI** saves local snapshots, runs a pipeline command, compares file and graph evidence, and restores saved bytes.
- **`$onedp` agent skill** guides discovery, safe execution, validation, recovery, and handoff. [Set up the skill](#set-up-the-agent-skill).
- **Reference pipeline** normalizes real crop biomass labels. [Run the GrassClover example](examples/grassclover/README.md).
- **Synthetic examples** [Trace and restore finance and vision datasets](examples/README.md).

## Install the CLI

Download the prebuilt binary for Apple Silicon macOS or x86-64 Linux. This needs
no Rust toolchain.

```sh
curl -fsSL https://raw.githubusercontent.com/data-and-agents/onedp/main/install.sh | sh
```

The installer picks the newest release, checks its SHA256 checksum, and puts
`onedp` in `$HOME/.local/bin`. Add that directory to `PATH` if your shell
cannot find `onedp`. To install a specific release or the agent skill too:

```sh
curl -fsSL https://raw.githubusercontent.com/data-and-agents/onedp/main/install.sh | sh -s -- --version v0.3.0
curl -fsSL https://raw.githubusercontent.com/data-and-agents/onedp/main/install.sh | sh -s -- --skill
```

`onedp --version` prints the installed version.

[Cargo and manual downloads](#installation-alternatives) · [Set up the agent skill](#set-up-the-agent-skill)

## Installation alternatives

<a name="install-with-cargo"></a>
<details>
<summary>Install with Cargo</summary>

Install stable Rust and Cargo via [rustup](https://rustup.rs/) and a C compiler
for SQLite.

```sh
cargo install onedp --locked
onedp --version
```

</details>

<a name="prebuilt-binaries-and-checksums"></a>
<details>
<summary>Prebuilt binaries and checksums</summary>

Download the archive for Apple Silicon macOS or x86-64 Linux and its
`SHA256SUMS` from the same [GitHub release](https://github.com/data-and-agents/onedp/releases).
Before extracting an archive, run `shasum -a 256 ARCHIVE` on macOS or
`sha256sum ARCHIVE` on Linux, replacing `ARCHIVE` with its filename. Check that
the digest matches the entry for that filename in `SHA256SUMS`. Extract the
verified archive and place `onedp` in a directory on your `PATH`.

The macOS binary is ad hoc signed. If Gatekeeper blocks it,
[install from source](#install-from-source).

</details>

<a name="install-from-source"></a>
<details>
<summary>Install from source</summary>

`cargo install onedp --locked` uses the published crates.io package and its
lockfile. To try checkout features such as `onedp preview` if they are
unavailable in your installed version, build from the repository root.
Install the Xcode Command Line Tools on macOS or `build-essential` on Debian
or Ubuntu if you need a C compiler.

```sh
cargo +stable install --locked --path .
onedp --version
```

Cargo's bin directory defaults to `$HOME/.cargo/bin`. Add it to `PATH` if your
shell cannot find `onedp` after either Cargo install. Add `--offline` to the
install command when the required crates are already cached.

</details>

## Set up the agent skill

<details>
<summary>Install and use the skill</summary>

Download the `onedp-skill` archive from the
[GitHub release](https://github.com/data-and-agents/onedp/releases) for your
CLI version. [Verify its checksum](#prebuilt-binaries-and-checksums) before
extracting it. Review any existing skill at the destination before replacing it.

```sh
skill_dir="$HOME/.agents/skills/onedp"
mkdir -p "$skill_dir"
cp onedp/SKILL.md "$skill_dir/SKILL.md"
```

From a source checkout, use [`skills/onedp/SKILL.md`](skills/onedp/SKILL.md)
as the source file.

Start a new session after installing the skill. In Codex, select it with
`$onedp` or ask in plain language.

> Help me use onedp to track changes and recover files in my project.

</details>

## Preview a capture

- `onedp preview` checks selection and refusals before capture. Requires
  0.4.0. [Build from source](#install-from-source) if your published build lacks it.
- Keep secrets outside the pipeline. Includes and negations cannot authorize
  likely secrets. [Capture rules and overrides](docs/onedp-local.md#preview-and-capture-rules)

## Read the evidence and recover data

| Command | Action |
| --- | --- |
| `onedp log` | Find snapshot IDs. |
| `onedp diff 1 2` | Compare saved files using your IDs. |
| `onedp restore 1 --to ../recovered` | Restore to a new path outside any initialized pipeline. |

[File recovery](docs/onedp-local.md) · [Dataset evidence](docs/onedp-graph.md)

## Troubleshoot a run

- Wrong history? Check the nearest ancestor with `.onedp`.
- Run failed? The command may already have run. Check saved IDs and live outputs before retrying.
- Graph warning? Keep the saved ID. [Rebuild its index](docs/onedp-graph.md#rebuild-the-graph).

<a name="machine-readable-output-and-exit-codes"></a>

Run only trusted commands. They use your permissions. [JSON, exit codes, and recovery](docs/onedp-local.md#automation-and-recovery)

## Local storage and limits

Stop writers before capturing or backing up all of `.onedp`.

| File | Tree | Catalog | Directory depth |
| --- | --- | --- | --- |
| 256 MiB | 1 GiB | 4 GiB | 64 levels |

[Storage guide](docs/onedp-local.md#storage-and-limits)

[Apache-2.0](LICENSE) · [Notice](NOTICE) · [Contributing](CONTRIBUTING.md) ·
[Security](SECURITY.md) · [Provenance](PROVENANCE.md)
