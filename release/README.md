# v0.1 release candidate

The [inventory](v0.1/manifest.json) names the four review artifacts and the
engine revision. A wheel and CLI on the same platform open the same database.
The packaging version is `0.1.0`; the candidate is kept local for review.

| Platform | CLI | Python wheel tag |
| --- | --- | --- |
| Windows x64 | `ontobase-x86_64-pc-windows-msvc.exe` | `cp310-abi3-win_amd64` |
| Linux x86_64, glibc 2.28+ | `ontobase-x86_64-unknown-linux-gnu` | `cp310-abi3-manylinux_2_28_x86_64` |

Place prebuilt artifacts in `dist/v0.1/` under their inventory names. The
[Quickstart verifier](../quickstart/README.md) checks the exact bytes against
the checked-in manifest. To inspect hashes independently, run
`sha256sum -c SHA256SUMS` in the artifact directory, or use
`Get-FileHash -Algorithm SHA256` in PowerShell and compare each value with
[SHA256SUMS](v0.1/SHA256SUMS).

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
python release/wheel_notices.py WHEEL --output dist/v0.1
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
python release/inventory.py --artifacts dist/v0.1 --engine-revision 001578a --output dist/v0.1
```

Distribute [LICENSE](../LICENSE), [third-party notices](v0.1/THIRD-PARTY-NOTICES.txt)
and the [Rust standard library notices](v0.1/RUST-STDLIB-NOTICES.html) with
the artifacts. `release/notices.py --help` describes how to regenerate the
notices from the lockfile, Cargo registry sources, Rust toolchain and Linux
linker distribution. Dataset attribution travels with the [benchmark suite](../benches/README.md).
