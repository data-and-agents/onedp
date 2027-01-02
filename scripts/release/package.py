#!/usr/bin/env python3
"""Build onedp release archives in the layout used by the v0.1.0 to v0.3.0 releases.

Usage:
  package.py binary --target TRIPLE --binary PATH --out DIR
  package.py skill --out DIR
  package.py checksums --out DIR

Each archive is named onedp-vVERSION-TRIPLE.tar.gz or onedp-skill-vVERSION.tar.gz.
Files are owned by root, sorted, and stamped with the commit time, and the gzip
header carries no timestamp, so the same inputs give the same bytes on one host.
"""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
LICENSE_FILE = re.compile(r"(licen[cs]e|copying|notice|unlicense|copyright)", re.I)
MUSL_TARGETS = {"x86_64-unknown-linux-musl"}
PROJECT_FILES = ["LICENSE", "NOTICE", "PROVENANCE.md", "examples/grassclover/DATA.md"]
PROJECT_NOTICES = ["notices/Apache-Arrow-LICENSE.txt", "notices/Apache-Arrow.txt", "notices/dependencies.md"]


def run(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True)


def version():
    text = (ROOT / "Cargo.toml").read_text()
    return re.search(r'^version = "([^"]+)"', text, re.M).group(1)


def commit_time():
    return int(os.environ.get("SOURCE_DATE_EPOCH") or run("git", "log", "-1", "--format=%ct").strip())


class Archive:
    def __init__(self):
        self.entries = {}  # path -> (bytes or source path, mode)

    def add_file(self, arcname, source, mode=0o644):
        self.entries[arcname] = (Path(source), mode)

    def add_tree_licenses(self, prefix, source_dir):
        for dirpath, _, files in os.walk(source_dir):
            for name in files:
                if LICENSE_FILE.search(name):
                    full = Path(dirpath) / name
                    self.add_file(f"{prefix}/{full.relative_to(source_dir).as_posix()}", full)

    def write(self, dest, mtime):
        # The published archives store files only, with no directory entries.
        dirs = set()
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as tar:
            for name in sorted(dirs | set(self.entries)):
                info = tarfile.TarInfo(name)
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                info.mtime = mtime
                if name in dirs:
                    info.type = tarfile.DIRTYPE
                    info.mode = 0o755
                    tar.addfile(info)
                else:
                    source, mode = self.entries[name]
                    data = source.read_bytes()
                    info.size = len(data)
                    info.mode = mode
                    tar.addfile(info, io.BytesIO(data))
        with open(dest, "wb") as out:
            with gzip.GzipFile(filename="", mode="wb", fileobj=out, mtime=0, compresslevel=9) as gz:
                gz.write(raw.getvalue())


def add_project_files(archive, prefix=""):
    for rel in PROJECT_FILES + PROJECT_NOTICES:
        archive.add_file(prefix + rel, ROOT / rel)


def package_binary(target, binary, out):
    tag = "v" + version()
    archive = Archive()
    add_project_files(archive)
    archive.add_file("SOURCE-REVISION", write_revision(out))
    archive.add_file("onedp", binary, 0o755)

    meta = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target))
    resolved = {node["id"] for node in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]
    packages = [p for p in meta["packages"] if p["id"] in resolved and p["id"] != root]
    rows = ["crate\tdeclared license\tupstream"]
    # Byte order with "-" after letters, which puts a crate before its "-suffix" siblings.
    order = lambda p: f"{p['name']} {p['version']}".replace("-", "{")
    for p in sorted(packages, key=order):
        rows.append(f"{p['name']} {p['version']}\t{p.get('license') or ''}\t{p.get('repository') or ''}")
        archive.add_tree_licenses(f"notices/crates/{p['name']}-{p['version']}", Path(p["manifest_path"]).parent)
    tsv = out / f".target-dependencies-{target}.tsv"
    tsv.write_text("\n".join(rows) + "\n")
    archive.add_file("notices/target-dependencies.tsv", tsv)

    sqlite = [p for p in packages if p["name"] == "libsqlite3-sys"]
    if sqlite:
        amalgamation = Path(sqlite[0]["manifest_path"]).parent / "sqlite3" / "sqlite3.c"
        header = b"".join(amalgamation.read_bytes().splitlines(keepends=True)[:35])
        path = out / f".sqlite-header-{target}.txt"
        path.write_bytes(header)
        archive.add_file("notices/SQLite-amalgamation-header.txt", path)

    docs = Path(run("rustc", "--print", "sysroot").strip()) / "share" / "doc" / "rust"
    archive.add_file("notices/rust/COPYRIGHT.html", docs / "COPYRIGHT.html")
    archive.add_file("notices/rust/COPYRIGHT-library.html", docs / "COPYRIGHT-library.html")
    archive.add_file("notices/rust/LICENSE-APACHE", HERE / "rust-LICENSE-APACHE")
    archive.add_file("notices/rust/LICENSE-MIT", HERE / "rust-LICENSE-MIT")

    if target in MUSL_TARGETS:
        archive.add_file("notices/musl-COPYRIGHT", HERE / "musl-COPYRIGHT")
        archive.add_file("notices/zig-LICENSE", HERE / "zig-LICENSE")

    dest = out / f"onedp-{tag}-{target}.tar.gz"
    archive.write(dest, commit_time())
    for leftover in out.glob(f".*-{target}.*"):
        leftover.unlink()
    print(dest)


def write_revision(out):
    path = out / ".SOURCE-REVISION"
    path.write_text(run("git", "rev-parse", "HEAD").strip() + "\n")
    return path


def package_skill(out):
    tag = "v" + version()
    archive = Archive()
    add_project_files(archive, "onedp/")
    archive.add_file("onedp/SOURCE-REVISION", write_revision(out))
    archive.add_file("onedp/SKILL.md", ROOT / "skills" / "onedp" / "SKILL.md")
    dest = out / f"onedp-skill-{tag}.tar.gz"
    archive.write(dest, commit_time())
    (out / ".SOURCE-REVISION").unlink()
    print(dest)


def checksums(out):
    lines = []
    names = [p for p in out.iterdir() if p.name.endswith(".tar.gz") or p.name == "install.sh"]
    for path in sorted(names, key=lambda p: p.name):
        lines.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}")
    (out / "SHA256SUMS").write_text("\n".join(lines) + "\n")
    print(out / "SHA256SUMS")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("binary")
    b.add_argument("--target", required=True)
    b.add_argument("--binary", required=True)
    b.add_argument("--out", required=True)
    s = sub.add_parser("skill")
    s.add_argument("--out", required=True)
    c = sub.add_parser("checksums")
    c.add_argument("--out", required=True)
    args = parser.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    if args.command == "binary":
        package_binary(args.target, Path(args.binary), out)
    elif args.command == "skill":
        package_skill(out)
    else:
        checksums(out)


if __name__ == "__main__":
    sys.exit(main())
