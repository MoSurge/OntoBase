# U1–U7 · v0.2.0 consumer and database upgrade panel

The source producer is the release CLI and complete engine wheel from the four
SHA-256-verified assets listed in `release/v0.2/manifest.json`. The trusted
adapter covers private policy tags, compaction, forks, managed-slot inspection
and trusted approval operations missing from the old public Python API. The
same adapter is built twice against the peeled release tag
`74bec2106c424a88a1480461eda89e91329d3431` and the candidate.

The producer runs in a fresh venv outside the checkout with isolated Python,
using local release files. The complete closed store, immutable files and two
portable bundles have a SHA-256 inventory. To compare raw database copies,
the harness mounts each at the original absolute path. Iceberg v3 manifests
refer to that location. U6 instead installs only the two verified bundles in
a new directory, reopens the restored stores and exercises the same workload.
The v0.2 action catalog pins a guest module digest. Where execution needs
module bytes, the restoring host supplies the frozen module from the old tag.

## Reproduce

From the repository root, use an empty work directory with sufficient disk
space for a Cargo debug build. The local Rust 1.90.0 registry cache and tag
`v0.2.0` must be present. The example below uses POSIX shell variable syntax.
On Windows use PowerShell variables, the Windows wheel and the `.exe` names.

```sh
panel=docs/validation/phase2/sprint14/product/upgrade
work=target/s14-product/upgrade-local
build=target/s14-product/build
logs=$panel/linux
python "$panel/consumer.py" --work "$work/consumer" --target-dir "$build" --logs "$logs/u7"
frozen=$work/consumer/frozen-74bec21
for version in old candidate; do
    python "$panel/build_host.py" --version "$version" --frozen "$frozen" \
        --target-dir "$build" --work "$work/hosts" --logs "$logs"
done
python "$panel/run.py" prepare --host "$work/hosts/old/upgrade-fixture-host" \
    --frozen "$frozen" --work "$work/databases" --logs "$logs"
python "$panel/run.py" candidate --host "$work/hosts/candidate/upgrade-fixture-host" \
    --frozen "$frozen" --work "$work/databases" --logs "$logs" \
    --cli "$candidate_cli" --wheel "$candidate_wheel"
```

Each platform stores its own source epochs, checksums, old/new observations,
subprocess exit codes and U7 compilation logs. A portable publication root
authenticates the three tables and original warm files. After validating the
native Iceberg URIs, the panel compares portable files across recovery paths.
The source-epoch query must return identical closure and proofs when reread
after a later withdrawal. The current entailed watermark may advance.

| Group | Measured observation |
| --- | --- |
| U1 | Both dialects across three source epochs, three valid-time choices, two principals, fork and second tenant controls, authorized CSR before/after compaction, text and vector slot hits |
| U2 | Half-open cyclic proof cuts, independent public/private scores, proof leaves, equivalence and conflicts, a private strong-root withdrawal on separate old/new copies |
| U3 | Three-tier recall before/after consolidation, distinct managed-slot intervals and IDs, telemetry checkpoints and replay |
| U4 | Publication root, aligned snapshots and rows, verified portable file digests, actual Parquet Variant values, policy-filtered output and hidden canary |
| U5 | Original action receipt, conflicting args, tainted gated action, public and trusted post-restart ticket decisions and stable source head |
| U6 | Restored observations with only bundles installed, subsequent retraction and historical queries, stale CAS, missing/corrupt child objects and idempotent retry |
| U7 | Frozen six-plugin and interchangeable-stack consumer tests on both APIs, candidate-only default denials and legacy write/action call counts |

## Windows evidence

The closed v0.2 database inventory and both CLI/wheel pairs are independently
hashed. The old producer records every source epoch, branch and bundle receipt.
[Release asset hashes](windows/release-inputs.json) · [source database files](windows/source-files.json) · [source epochs](windows/source-epochs.json)

The final Windows run used the CLI and wheel built from `2b9e748`. It opened
the 272-file v0.2 store with the registered action module present, then
restored the data and action bundles in fresh stores. The run records both
candidate SHA-256 values and separate difference counts for each path.
[Candidate inventory and results](windows/old-candidate.json)

The panel compares 16 direct observables and 14 portable observables after
empty-instance recovery. The operations include 18 same-snapshot PGQ/GQL
comparisons, 8 authorization/time cells for a sealed graph and its L0 control,
4 cuts through a cycle, 3 memory tiers, 18 telemetry samples and 13 decoded
Parquet Variant fact values. The old engine reports a fenced stale import,
a missing-object error and a damaged-object error without advancing a fresh
destination head. [Old observations](windows/prepare-read.json) · [old recovered](windows/prepare-restored.json) · [candidate observations](windows/candidate-read.json) · [candidate recovered](windows/candidate-restored.json) · [counts, hashes and differences](windows/old-candidate.json)

The first Windows debug CLI process terminated during synchronous Cranelift
compilation while reopening the old action catalog. Holding the registered
Wasm file aside in a disposable copy isolated the failing operation. Recovery
now reads, authenticates and compiles registered modules on a blocking worker.
The fixture keeps the module in place. The digest rejection and successful
reload are also checked in Tokio and a standalone executor.
[First failure](windows/first-debug-stack-overflow.txt) · [reload checks](windows/wasm-module-reload.txt) · [complete candidate run](windows/candidate.txt)

U7 uses the original plugin and integration test source. Each dependency tree
runs 6 composition tests and 15 interchangeable-stack tests. Two additional
tests exercise default capability denials and explicit `AuthorizedDomain` on
the native and RDF query sessions. Two historical load tests remain ignored
in each run. [Source checksums](windows/u7/frozen-files.json) · [old/old](windows/u7/old-old.txt) · [old/candidate](windows/u7/old-candidate.txt) · [optional capability checks](windows/u7/default-unsupported.txt)
