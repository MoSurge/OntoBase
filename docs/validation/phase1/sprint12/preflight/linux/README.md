# Native Linux dependency probe

The isolated x86_64 guest ran Debian glibc 2.28, GCC 8.3.0 and native Rust/Cargo 1.90.0. Both trials started from the same workspace, probe source, pinned locks and original policy as Windows. The guest had four vCPUs, 6 GiB RAM, no network and no shared filesystem. All Rust crates came from the locked Cargo registry cache. [Input fingerprints](inputs.json)

| Candidate | Native Rust 1.90 build | Basic I/O and linkage | Strict audit |
|---|---|---|---|
| Parquet / Variant / Arrow 58.4.2 | Exit 0, 38.04 s | Three variant values, field ID 10 and logical type VARIANT(1) verified after close/reopen. Output exactly matched the 527-byte Windows file. | Exit 3. Duplicate and advisory checks failed. Licenses and sources passed. |
| Vortex 0.69.0 + Iceberg 0.8.0 + same columnar pins | Exit 101 on the C-only builder. Vortex IO needs a C++ compiler even with the selected minimal features. | Stopped at the build script. Linux linkage, Vortex file I/O and Iceberg v3 table I/O for this combination are unverified. | Exit 7. Advisories, duplicates and licenses failed. Sources passed. |

The combined path is `vortex-io → custom-labels 0.4.6`. The latter invokes `cc` to locate `c++` and depends on `bindgen 0.72.1 → clang-sys 1.9.1` at build time. Iceberg pulls `zstd-sys` through Avro, Parquet and Zstandard. The graph includes `ring` and rustls. The selected Linux probe graph contains no `openssl-sys` package. Consequently the full candidate cannot be described as C/C++-free. The first missing compiler prevents any conclusion about further clang requirements or glibc symbol versions of a linked full binary. [Linux target tree](combined-tree.txt) · [Native dependency paths](native-paths.txt)

The columnar probe executable is ELF64 with interpreter `/lib64/ld-linux-x86-64.so.2`. GNU readelf reports a highest required version of `GLIBC_2.28`. Its direct dynamic dependencies are libc, libm, libpthread, libgcc_s, libdl and the ELF loader. The independent DuckDB 1.4.4 CLI requires up to `GLIBC_2.25` and loads libstdc++ as a test tool. Static linkage and packaging for other distributions have separate acceptance criteria. [Native commands, readelf, ldd and compiler output](native-build.txt)

DuckDB independently decoded the Apache shredded fixture into the two strings comedy and drama. For the shared Rust writer fixture, DuckDB exposed the values as JSON string lake, integer −42 and null. Its JSON projection alone cannot establish the distinction between a Parquet null column and a valid Variant containing null. The Rust test verifies the required physical group, logical annotation and scalar Variant null directly. The first diagnostic compared JSON text (including its quotes) to a raw string and failed. The final control uses typed JSON extraction for all three rows and exited 0. [Independent reader results](standard-reader.txt) · [SQL oracle](check-reader.sql) · [Shared fixture](../fixtures/rust-variant.parquet)

The strict audits used cargo-deny 0.22.2 and RustSec commit `7720381ba9643c278c87f0a39c94c5e129d1522d`. The unpacked bootstrap image originally reset Git metadata timestamps to the Unix epoch, which triggered the stale-repository safeguard. Restoring the database with its original fetch timestamp allowed the genuine advisories, package and license checks to run. The policy SHA-256 in both guests was `3a7d08ba2ec5f195b7ecdbd0ccd63548d9e1d9b994341ec18c1d80b411192085`. [Initial freshness diagnostic](first-offline-audit.txt) · [Completed strict audits](strict-deny.txt)

## Reproduction

Use the common materializer on a native x86_64 glibc 2.28 builder and copy the corresponding reviewed lock. Run the following inside each probe workspace with Rust 1.90.0, cargo-deny 0.22.2, and the prepopulated registry and current advisory DB. Reproducing the recorded advisory IDs requires the indexed DB revision. A newer advisory DB can change counts.

```sh
rustc +1.90.0 -vV
getconf GNU_LIBC_VERSION
cargo +1.90.0 build --offline --locked -p s12-lake-probe
cargo +1.90.0 deny --offline --locked check --deny warnings
```

On the columnar candidate, run the binary with an output file and compare its output to the indexed fixture. Use the two fixture paths in the SQL oracle inside a disposable directory namespace. The raw guest log also includes a shutdown trace after the completed measurements. [Pinned upstream fixture and binary URLs](inputs.json)

```sh
cargo +1.90.0 run --offline --locked -p s12-lake-probe -- linux.parquet
sha256sum linux.parquet
readelf -Wd target/debug/s12-lake-probe
readelf -WV target/debug/s12-lake-probe
ldd target/debug/s12-lake-probe
duckdb -batch -bail -csv -header ':memory:' < check-reader.sql
```
