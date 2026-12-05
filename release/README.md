# v0.2 release candidate

The [inventory](v0.2/manifest.json) names the four review artifacts and the
engine revision. A wheel and CLI on the same platform open the same database.
The packaging version is `0.2.0`; the candidate is kept local for review.

| Platform | CLI | Python wheel tag |
| --- | --- | --- |
| Windows x64 | `ontobase-x86_64-pc-windows-msvc.exe` | `cp310-abi3-win_amd64` |
| Linux x86_64, glibc 2.28+ | `ontobase-x86_64-unknown-linux-gnu` | `cp310-abi3-manylinux_2_28_x86_64` |

Place prebuilt artifacts in `dist/v0.2/` under their inventory names. The
[Quickstart verifier](../quickstart/README.md) checks the exact bytes against
the checked-in manifest. To inspect all four hashes independently, copy the checked-in
`release/v0.2/SHA256SUMS` into the directory containing the four assets, then run
`sha256sum -c SHA256SUMS` in the artifact directory, or use
`Get-FileHash -Algorithm SHA256` in PowerShell and compare each value with
[SHA256SUMS](v0.2/SHA256SUMS).

For a source build, use `cargo +1.90.0 build --locked --release --workspace`
and copy the `ontobase` executable from Cargo's release directory. In
`crates/ontobase-python/`, run `maturin build --release --locked` with
maturin 1.16.0. Build the Linux distribution in a matching glibc 2.28
environment or use a compatible cross-linker and explicitly request
`--target x86_64-unknown-linux-gnu --compatibility manylinux_2_28 --auditwheel check`.
For each wheel produced by maturin, run the following packaging step before
generating the inventory. Supply the path to the original wheel on your
platform in place of `WHEEL`:

```shell
python release/wheel_notices.py WHEEL --output dist/v0.2
```

The packager verifies the input RECORD, adds the project license, third-party
notices and Rust library notices under `.dist-info/licenses/`, advertises them
in core metadata, and rebuilds RECORD. Both Python wheels carry the licenses
when installed separately. The native library, Python modules and SBOM retain
their original bytes.
Compiler, paths and linker inputs can affect binary hashes. Local builds can generate
their own manifest and pass it to `quickstart/verify.py --manifest ...`.

Maintainers can regenerate the inventory after placing all four artifacts in
one directory. Use Python 3.11+ and pass the exact compiled engine revision:

```shell
python release/inventory.py --artifacts dist/v0.2 --engine-revision ENGINE_COMMIT --output dist/v0.2
```

Distribute [LICENSE](../LICENSE), [third-party notices](v0.2/THIRD-PARTY-NOTICES.txt)
and the [Rust standard library notices](v0.2/RUST-STDLIB-NOTICES.html) with
the artifacts. `release/notices.py --help` describes how to regenerate the
notices from the lockfile, Cargo registry sources, Rust toolchain and optional cross-linker distribution. Dataset attribution travels with the [benchmark suite](../benches/README.md).

The [CycloneDX inventory](v0.2/sbom.cdx.json) covers the complete locked source graph. [License reconciliation](v0.2/license-check.json) records the source checksums and notice coverage. The [review evidence](../docs/validation/phase1/v0.2-rc/README.md) identifies the native toolchains and test environments. Historical assets retain their [v0.1 inventory](v0.1/manifest.json).
