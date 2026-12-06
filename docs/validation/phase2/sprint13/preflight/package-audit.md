# Cargo package preflight

On Windows x64 MSVC, Cargo 1.90.0 listed the contents of all 12 workspace packages at `8df9d590f2d1e1b9170ee179339b8642404cc002`. Only `ontobase-id` also passed the standalone registry packaging and extracted-source build. Each command used an isolated `CARGO_TARGET_DIR`, the existing product lock and the default feature set. The probe only read the public registry index. [File lists](package-list.txt) · [Build output](package-verify.txt) · [Per-package results](package-results.json)

| Member (`ontobase-` prefix) | Listed files | List exit | Package exit | First unresolved package |
| --- | ---: | ---: | ---: | --- |
| cli-sdk | 47 | 0 | 101 | ontobase-id |
| id | 12 | 0 | 0 | — |
| kbox | 13 | 0 | 101 | ontobase-id |
| memory | 9 | 0 | 101 | ontobase-id |
| metamodel | 14 | 0 | 101 | ontobase-id |
| python | 14 | 0 | 101 | ontobase-cli-sdk |
| query | 28 | 0 | 101 | ontobase-id |
| reasoner | 50 | 0 | 101 | ontobase-id |
| runtime | 32 | 0 | 101 | ontobase-id |
| segment | 43 | 0 | 101 | ontobase-id |
| storage-local | 63 | 0 | 101 | ontobase-id |
| traits | 20 | 0 | 101 | ontobase-id |

## Metadata and archive contents

The baseline has 12/12 SPDX license declarations, 10/12 descriptions, 9/12 repository URLs, 2/12 resolved README files, 0/12 keyword lists and 0/12 category lists. CLI and Python contribute the two README files and lack descriptions and repository URLs in their *Cargo* manifests. The ID crate also lacks a repository URL. None of the file lists includes a license text. All 48 internal dependency declarations, including dev and optional edges, have a version requirement. All members currently use Cargo's default publishing policy. The Python member needs an explicit `publish = false` to enforce the agreed wheel-only distribution. [Effective metadata from Cargo](package-metadata.json)

The baseline also contains archive-external references in tests. Runtime embeds a sibling crate's `echo.wasm`. CLI includes a sibling's ontology fixture and two Rust modules. Storage-local's W3 regression opens Vortex fixtures in the repository documentation, while metamodel and runtime reference Sprint 9 validation scripts. The implementation review should check these paths against unpacked archives and keep the corresponding workspace test coverage. [Runtime include](https://github.com/MoSurge/OntoBase/blob/8df9d590f2d1e1b9170ee179339b8642404cc002/crates/ontobase-runtime/tests/week14.rs) · [CLI modules](../../../../../crates/ontobase-cli-sdk/tests/mcp_contract.rs) · [CLI fixture](../../../../../crates/ontobase-cli-sdk/tests/mcp_contract/extracted_sources.rs) · [W3 fixtures](../../../../../crates/ontobase-storage-local/src/warm/tests.rs)

## First-publication ordering

Cargo 1.90's multi-member packaging command can stage unpublished workspace peers. On the unmodified baseline, a packaging-only run created seven archives before it attempted `ontobase-runtime` and could not resolve `ontobase-query`. Runtime depends on query in production. Query and reasoner each use runtime in integration tests. [Baseline workspace probe](package-workspace-probe.txt)

In a disposable copy of the tracked crate sources and manifests, removing the two dev-dependency declarations from query and reasoner to runtime and their two corresponding lockfile edges allowed the same command to assemble all 11 intended archives, exit `0`. This experiment used `--no-verify`. Those two test consumers still require a home with access to the builder, and full compilation and archive-content checks are implementation gates. One option is to move the affected composition scenarios to the existing upper-layer integration suite while preserving their assertions. [Cycle isolation experiment](package-cycle-probe.txt)

## Reproduction

From the baseline checkout, set `CARGO_TARGET_DIR` to a fresh directory. Run the first two commands for each package name in the table (including the `ontobase-` prefix). The final command reproduces the workspace ordering probe with the locked third-party dependencies in Cargo's local cache. [Cargo package reference](https://doc.rust-lang.org/cargo/commands/cargo-package.html)

```text
cargo +1.90.0 package --locked --list -p <package>
cargo +1.90.0 package --locked -p <package>
cargo +1.90.0 metadata --locked --offline --no-deps --format-version 1
cargo +1.90.0 package --locked --workspace --exclude ontobase-python --offline --no-verify
```
