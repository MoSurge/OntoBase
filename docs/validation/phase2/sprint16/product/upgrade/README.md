# Windows upgrade controls

The driver reuses the [Sprint 14 workload](../../../sprint14/product/upgrade/)
and [Sprint 15 frozen consumers](../../../sprint15/preflight/contracts/).
It redirects scratch space, build caches and logs. The workload, the frozen
consumer sources and the expected outputs stay unchanged.

The final Windows run used candidate `e0f6b2b04c5c2104a8d99e70be4a9acfd90ee611`.
The consumer, U7 and [trusted fixture host](host-candidate.txt) were rebuilt
with Rust 1.90.0 after the version change. The old input and positive control
were retained from the v0.2.0 run using `74bec2106c424a88a1480461eda89e91329d3431`.
Both [CLI](../cli-build.txt) and [wheel](../wheel-build.txt) release builds
exited 0 before the [fresh candidate installation](candidate.txt).
The file hashes below match the [comparison receipt](old-candidate.json).

| Windows x64 artifact | SHA-256 |
| --- | --- |
| `ontobase.exe` | `6919b18ec045340590666ac1e9a40ee85d9e18f37b9d716ce7fddaab1a18438e` |
| `ontobase-0.4.0-cp310-abi3-win_amd64.whl` | `8cff4e2aaa480189fd262428e5d8684d7be470a380adc71582304a6f38d79fa4` |

* [U1–U6](old-candidate.json) compare a database produced by the released
  v0.2.0 CLI, Python wheel and fixture host against the current consumer.
  A second mount receives only the two bundles. The original database, WAL,
  spool and registered modules are absent from this mount. The 16 read
  observables and 14 detached observables have separate JSON transcripts.
  The [input ledger](release-inputs.json) checks all four original artifact
  sizes and hashes. Only the Windows pair executes here.
* U7 compiles the same 12 source files from `74bec21` against the [released
  libraries](u7-old-old.log) and the [current libraries](u7-old-candidate.log).
  Count six composition tests and fifteen replacement tests per stack. Two
  stress tests retain their upstream ignored status. Additional current-only
  negotiation tests include six repeated composition cases which do not
  increase this denominator.
* The [independent consumer](consumer.json) verifies ten trait objects,
  eleven wire vectors and the authorization receipts. Its positive
  `String` deserialization check must compile. Each of `ApprovalAuthority`,
  `TrustedApproval` and `WriteLease` must produce exactly one E0277 diagnostic.
  The [archive pin negative](../lake/deserialize.log) is a separate control.

## Reproduction

Run from the checkout with the original artifacts under `dist/v0.2`, Rust
1.90.0, a populated Cargo cache and CPython 3.11+ with pip. The tests compile
the Rust consumers in the test profile. The two production binaries supplied
to the read step are identified by their SHA-256 digests. The revision printed
in a consumer transcript denotes the Git HEAD at probe time. In a local
working-tree run, the candidate libraries come from the actual checkout.

```powershell
$u = 'docs/validation/phase2/sprint16/product/upgrade/run.py'
$env:CARGO_TARGET_DIR = "$PWD\target\s16-build"
$env:CARGO_NET_OFFLINE = 'true'
$env:PYO3_NO_PYTHON = '1'
python -B $u contracts
python -B $u current
python -B $u old
python -B $u read --cli <candidate.exe> --wheel <candidate.whl>
python -B $u verify
```

The first four commands regenerate transcripts in this directory. The
`verify` command checks the archived comparisons without building or installing.
