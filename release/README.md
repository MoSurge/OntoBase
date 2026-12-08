# OntoBase v0.3.0 candidate assets

The [inventory](v0.3/manifest.json) names the four release artifacts and the
engine revision. A wheel and CLI on the same platform open the same database.

| Platform | CLI | Python wheel tag |
| --- | --- | --- |
| Windows x64 | `ontobase-x86_64-pc-windows-msvc.exe` | `cp310-abi3-win_amd64` |
| Linux x86_64, glibc 2.28+ | `ontobase-x86_64-unknown-linux-gnu` | `cp310-abi3-manylinux_2_28_x86_64` |

Place prebuilt artifacts in `dist/v0.3/` under their inventory names. The
[Quickstart verifier](../quickstart/README.md) checks the exact bytes against
the checked-in manifest. To inspect all four hashes independently, copy the checked-in
`release/v0.3/SHA256SUMS` into the directory containing the four assets, then run
`sha256sum -c SHA256SUMS` in the artifact directory, or use
`Get-FileHash -Algorithm SHA256` in PowerShell and compare each value with
[SHA256SUMS](v0.3/SHA256SUMS).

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
python release/wheel_notices.py WHEEL --output dist/v0.3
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
python release/inventory.py --artifacts dist/v0.3 --engine-revision ENGINE_COMMIT --output dist/v0.3
```

Distribute [LICENSE](../LICENSE), [third-party notices](v0.3/THIRD-PARTY-NOTICES.txt)
and the [Rust standard library notices](v0.3/RUST-STDLIB-NOTICES.html) with
the artifacts. `release/notices.py --help` describes how to regenerate the
notices from the lockfile, Cargo registry sources, Rust toolchain and optional cross-linker distribution. Dataset attribution travels with the [benchmark suite](../benches/README.md).

The [CycloneDX inventory](v0.3/sbom.cdx.json) covers the complete locked source graph. [License reconciliation](v0.3/license-check.json) records the source checksums and notice coverage. The [Sprint 15 review evidence](../docs/validation/phase2/sprint15/product/README.md) identifies the native toolchains and test environments. Historical assets retain the [v0.2 inventory](v0.2/manifest.json) and [v0.1 inventory](v0.1/manifest.json).

## Release automation

A manual run of [the release workflow](../.github/workflows/release.yml) builds and tests candidate files on Windows x64 MSVC and in the official x86_64 manylinux_2_28 image. Set `dry_run=true`. Its output is a workflow artifact containing two CLIs, two full-engine typed wheels, the manifest, SHA256SUMS, two notices and a CycloneDX SBOM. The checksum file covers the four installable assets. A separate digest binds the exact bytes of all nine files across the publishing jobs.

For the first rehearsal, the default branch must already have an independently reviewed, read-only `workflow_dispatch` entry at the same path. Once that entry and the feature-branch push have been approved, choose the feature branch in the Actions UI and run the dry run. Inspect both build logs, all ten Python installations, the six cold Quickstarts, the four agent examples and the RDF/SPARQL example and the Cargo package report before opening the feature PR. [Decision and review sequence](../docs/adr/ADR-021-Release-Automation-and-SDK-Packaging.md)

For a stable release, maintainers create a tag of the form `vMAJOR.MINOR.PATCH` on a commit contained in protected `main`. The tag, workspace and Python versions and dated CHANGELOG section must agree. Keep both GitHub Environments, `testpypi` and `pypi`, restricted to release tags with required reviewers. Register a Trusted Publisher for the corresponding account and index, binding this repository, the `release.yml` filename and the exact environment. The repository variable `ONTOBASE_PYPI_TARGET` selects one of those two names and defaults to `testpypi`. First validate on TestPyPI. Select the production environment for a separately approved stable release. The release jobs require no saved package-index token. Crates.io readiness is verified by packaging and compiling all eleven archives locally. [PyPI Trusted Publishing](https://docs.pypi.org/trusted-publishers/) · [Cargo package verification](package_check.py)

All platforms test the final wheel after notice insertion and RECORD regeneration. To repeat the source-tree independent matrix for a particular interpreter, use a tooling venv with `release/tool-requirements.txt` installed and supply the candidate paths:

```shell
python quickstart/wheel_matrix.py --python PYTHON --minor 3.13 --version VERSION --cli CLI --wheel WHEEL --typing --w3c --output cell.txt
python release/package_check.py --output target/package-review
```

Each validated tag publishes a GitHub Release and passes the same verified wheels to its protected package-index job. On retry the publishers verify the tag and compare filename and SHA-256 before transferring missing files. A conflicting digest stops publication. Keep the original run artifacts for recovery. The [Agent examples](../examples/README.md) include offline consumer checks and optional client/model connections.
