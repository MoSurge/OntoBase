# OntoBase v0.2.0 release verification

The four candidate artifacts were built from `3bd22530d176e9f23faf9ff8b21b5032b28b3866` (Git tree `d338081c56adf163181422047f021ec4c45cc3fe`). Its parent is the reviewed Sprint 12 head `fbc18916a97410e63ed8acccc022670dea66965c`. At evidence collection, the remote `develop` head was `abd3da2c31f9e074b02440e621856ee33c423d7e`. The signed local version change updates 12 workspace package versions and their internal bounds. All 421 registry entries and the dependency policy match Sprint 12. Sprint 12 [Push CI #72](https://github.com/MoSurge/OntoBase/actions/runs/47527675915) passed both workspace jobs, MSRV and strict dependency checks. [Recorded jobs](sprint12-push-ci.json)

After Sprint 12 merged into `develop` at `dfcc41c19009ce566dfb48ef53345655e2e187fa`, the version commit was replayed as `888fc77778f2924d6c6a12d4c79cdacbca0d11b2`. Its complete Git tree matches the audited build tree above. All four local release files matched the original [SHA-256 checksums](../../../../release/v0.2/SHA256SUMS). The [asset manifest](../../../../release/v0.2/manifest.json) identifies the replayed commit.

## Build and installations

| Check | Windows x64 MSVC | Linux x86_64 glibc 2.28 |
| --- | --- | --- |
| Rust 1.90.0 workspace and strict cargo-deny | [Build](gates/msrv.txt) · [Audit](gates/deny.txt) | [Native build and audit](linux/native-msrv-deny.txt) |
| CLI and complete engine cp310-abi3 wheel | [CLI](windows/build-cli.txt) · [Wheel](windows/build-wheel.txt) · [Final packaging](windows/assets.txt) | [Native build](linux/native-release.txt) · [Final ELF symbols and linkage](linux/final-elf.txt) |
| Standard CPython 3.11 | [3.11.9](windows/cp3.11.txt) | [3.11.18](linux/cp3.11.txt) |
| Standard CPython 3.12 | [3.12.10](windows/cp3.12.txt) | [3.12.16](linux/cp3.12.txt) |
| Standard CPython 3.13 | [3.13.2](windows/cp3.13.txt) | [3.13.18](linux/cp3.13.txt) |
| Standard CPython 3.14 | [3.14.10](windows/cp3.14.txt) | [3.14.10](linux/cp3.14.txt) |
| Standard CPython 3.15 | [3.15.2](windows/cp3.15.txt) | [3.15.2](linux/cp3.15.txt) |

All ten installations ran outside the source checkout in separate environments with the final wheel. Each checked synchronous GIL release, async read cancellation, zero commits after cancellation before import admission, and return and replay of the original receipt after durable publication. Each also ran the Phase 1 archive and restore contracts. The Linux build and tests ran inside native x86_64 Linux guests with Debian glibc 2.28. The packaged CLI and wheel's native extension each require at most `GLIBC_2.28`. [Windows interpreters](windows/interpreters.json) · [Linux environment](linux/environment.json) · [Verified matrix](matrix.json)

All five local gates passed. The default workspace ran 310 tests, with 0 failures and 17 separately scheduled tests marked ignored. The check was repeated with Python absent from the Cargo process search path. The Rust 1.90.0 release workspace build also passed. [Gate outputs](gates/README.md)

## Timed Quickstarts

| Platform | Run 1 | Run 2 | Run 3 |
| --- | ---: | ---: | ---: |
| Windows | [15.223 s](windows/quickstart-1.json) | [15.827 s](windows/quickstart-2.json) | [17.446 s](windows/quickstart-3.json) |
| Linux | [2.359 s](linux/quickstart-1.json) | [2.044 s](linux/quickstart-2.json) | [2.087 s](linux/quickstart-3.json) |

All six runs met the 300-second limit. Timers started before reading the CLI and wheel from a local artifact mirror. Each run created a fresh home, pip cache, virtual environment, install directory and database. The observations include artifact copies, SHA-256 verification, installation and the complete functional scenario. Public Internet transfer time falls outside these measurements.

Each run exercised schema and SHACL, authorized cyclic proof, PGQ/GQL, all four MCP tools, What-If, approval escalation and Wasm replay. The Phase 1 extension checked an extracted candidate, a media slot, three memory tiers and two transitions across twelve telemetry samples. The delivered lake had 22 files and the objects, stated facts and inferred facts tables had 5, 11 and 1 rows. After removing the source, bundle restoration preserved the two pinned commits, query results, memory, model slot and lake receipt. [Scenario and offline reproduction](../../../../quickstart/README.md) · [Independent Iceberg and Vortex reader results](../sprint12/implementation/README.md)

## Assets, licenses and measured scope

The four native assets are identified by exact byte length and SHA-256. Each wheel carries the project license, third-party notices, Rust standard library notices and its build SBOM. The source inventory covers 421 registry packages and 12 workspace members. All 421 source archives matched Cargo.lock and all 209 distinct notice texts matched their content hashes. [Manifest](../../../../release/v0.2/manifest.json) · [SHA256SUMS](../../../../release/v0.2/SHA256SUMS) · [Wheel RECORD audit](wheel-audit.json) · [Lockfile SBOM](../../../../release/v0.2/sbom.cdx.json) · [License reconciliation](../../../../release/v0.2/license-check.json)

The seven-panel benchmark index identifies the original product commit and the RC source and data checks separately. The offline QA evaluation covers retrieval and evidence. Generation requires a local GGUF. The standard warm writer implements the VTXF v1 subset described in ADR-020, without cascaded compression. [Measured benchmarks](benchmarks.md) · [Upgrade and recovery](../../../migration-v0.2.md) · [Changes since v0.1](../../../../CHANGELOG.md)
