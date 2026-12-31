"""Fetch and verify individual members of the public GrassClover biomass ZIP."""
import argparse
import hashlib
import io
import struct
import sys
import urllib.request
import zlib
from pathlib import Path

URL = "https://share.theailab.dk/share/GrassClover/biomass_data.zip"
ARCHIVE_SIZE = 2_188_069_519
# Inclusive byte ranges from the ZIP directory, including each local header.
MEMBERS = {
    "biomass": (
        "train/biomass_train_data.csv", 873129708, 873143089, 37337,
        "bed4efd6f40fec31f39f5fa0f4273097e361fc7d3a3c75d51749942518fcfceb",
    ),
}


def check(condition, message):
    if not condition:
        raise ValueError(message)


def verify(recipe, data):
    member, _, _, size, digest = MEMBERS[recipe]
    check(len(data) == size and hashlib.sha256(data).hexdigest() == digest,
          f"Size or SHA-256 mismatch for {member}")
    return data


def load(recipe, directory):
    member, _, _, size, _ = MEMBERS[recipe]
    path = directory / Path(member).name
    with path.open("rb") as source:
        return verify(recipe, source.read(size + 1))


def fetch(recipe):
    member, start, end, size, _ = MEMBERS[recipe]
    byte_range = f"bytes={start}-{end}"
    request = urllib.request.Request(URL, headers={"Range": byte_range, "Accept-Encoding": "identity"})
    with urllib.request.urlopen(request, timeout=20) as response:
        check(response.status == 206 and response.headers.get("Content-Range") ==
              f"bytes {start}-{end}/{ARCHIVE_SIZE}",
              "Server did not return the pinned range. No full-archive download was attempted.")
        chunk = io.BytesIO(response.read(end - start + 2))
    check(chunk.getbuffer().nbytes == end - start + 1, "Incomplete or oversized ZIP range")
    signature, _, flags, method, _, _, _, compressed, plain, name_size, extra_size = struct.unpack(
        "<4s5H3I2H", chunk.read(30)
    )
    check(signature == b"PK\x03\x04" and flags == 0 and method == 8 and plain == size,
          "Unexpected ZIP member header")
    check(chunk.read(name_size) == member.encode("ascii"), "Unexpected ZIP member name")
    chunk.seek(extra_size, io.SEEK_CUR)
    record = chunk.read()
    check(len(record) == compressed, "Unexpected ZIP member length")
    decoder = zlib.decompressobj(-15)
    data = decoder.decompress(record, size + 1)
    check(decoder.eof and not decoder.unused_data, "Invalid ZIP member compression")
    return verify(recipe, data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recipe", choices=MEMBERS)
    parser.add_argument("directory", type=Path, help="cache directory outside the pipeline and checkout")
    args = parser.parse_args()
    name = Path(MEMBERS[args.recipe][0]).name
    destination = args.directory / name
    try:
        if destination.exists():
            load(args.recipe, args.directory)
        else:
            data = fetch(args.recipe)
            args.directory.mkdir(parents=True, exist_ok=True)
            with destination.open("xb") as output:
                output.write(data)
        print(f"Verified {destination}")
    except (OSError, ValueError, struct.error, zlib.error) as error:
        sys.exit(f"GrassClover download failed: {error}. Check the source or use a verified local cache.")


if __name__ == "__main__":
    main()
