# Source provenance and licensing

Aaron Mathew contributed the original onedp source, regression tests, usage
guides, and onedp skill. See the [project notice](NOTICE). The dbt and
OpenLineage test fixtures use synthetic data. Schema URLs identify the formats
those fixtures represent. See the [GrassClover data terms and citation](examples/grassclover/DATA.md)
for the public biomass example.

onedp uses the [Apache License, Version 2.0](LICENSE). Third-party components
retain their own licenses and notices.

## Locked dependencies

[The dependency inventory](notices/dependencies.md) records all registry
packages in the lockfile, including packages for other targets. It describes
license declarations in the locked crate metadata. It does not choose terms
from dual-license expressions. Cargo resolves the crates.io source and
checksum for each version from `Cargo.lock`. Cargo downloads registry
dependencies separately.

The `parquet` and `arrow-bit-utils` packages carry the same [Apache Arrow
NOTICE](notices/Apache-Arrow.txt) and [Apache license
text](notices/Apache-Arrow-LICENSE.txt). The NOTICE includes compact-thrift
attribution. The bundled SQLite build in `libsqlite3-sys 0.30.1` compiles the
SQLite 3.46.0 amalgamation, whose header records its source revision and
public-domain dedication. SQLCipher in the upstream crate is outside the
enabled feature set. The `unicode-ident` license expression includes
Unicode-3.0 terms. `rustix` and `linux-raw-sys` have separate copyright files.
The target-specific `r-efi` package has an AUTHORS file and declares three
alternative licenses. Keep upstream notice and license files intact.

Before distributing binaries, review the exact dependency graph for each
target, any bundled C code, and all applicable license and attribution files
for that graph.

The vision graph example and reliability tests generate original synthetic
fixtures locally under the project Apache-2.0 license.
