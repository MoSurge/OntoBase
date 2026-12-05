# Sprint 12 dependency probes

Both candidates started from the complete workspace and lock at `fe1e0f496b57f104d22a3e0941501552ede03901`. The extra workspace member exists only in each disposable copy. The unmodified policy checks all workspace features and treats warnings as errors. [Exact feature selection](combined.toml) · [Cargo registry survey](windows/registry-survey.txt) · [Pinned crate metadata](windows/pinned-index.json)

The same two locks were exercised on native x86_64 Linux with glibc 2.28. The columnar control produced the same file bytes on both operating systems. The combined native Linux build requires a C++ toolchain, and both operating systems rejected the full dependency set under the original policy. [Linux build, ELF imports and audit](linux/README.md) · [Independent format readers](standards-support.md)

## Windows x64 MSVC

| Candidate | Workspace registry packages | Rust 1.90.0 build of probe | Basic disk I/O | Strict cargo-deny |
| --- | ---: | --- | --- | --- |
| Unmodified baseline | 414 | Outside this probe | Outside this probe | Exit 1, nine Wasmtime 36.0.23 advisories |
| Vortex 0.69.0 + Iceberg 0.8.0 + columnar candidate | 660 (+246, 0 removed) | Exit 0, 142.784 s | Vortex file and Iceberg v3 table round trips halted at dependency gate | Exit 7, 37 duplicate crate families, three license rejections, two additional advisories |
| Parquet / parquet-variant / Arrow 58.4.2 | 421 (+7, 0 removed) | Exit 0, 46.891 s | Wrote, closed, reopened, decoded and compared three rows | Exit 3, one additional duplicate crate family; licenses and sources pass |

The full candidate built `ring 0.17.14` and `zstd-sys 2.2.0+zstd.1.6.0` with the native toolchain. Its lock also contains bindgen/clang-sys. Their presence in the lock does not establish that Windows executed them. The Windows build contains no OpenSSL build step. [Full build transcript](windows/combined-build.txt) · [Windows target tree](windows/combined-tree.txt) · [Lock delta](windows/combined-delta.json)

The full candidate's license failures were `enum-iterator 2.3.0` and `enum-iterator-derive 1.5.0` (0BSD through Vortex), and `webpki-roots 1.0.12` (CDLA-Permissive-2.0 through Iceberg). `quick-xml 0.38.4` added RUSTSEC-2026-0194 and RUSTSEC-2026-0195. Iceberg 0.8.0 requires Arrow/Parquet 57.x alongside the workspace's 58.x, and its schema type declarations have no Variant case. Its crate includes Puffin. Later Iceberg-rs releases with an Arrow 58 requirement start at Rust 1.94. [Full strict audit](windows/combined-deny.txt) · [Schema inspection](windows/iceberg-type-surface.txt) · [Upstream type source](https://docs.rs/crate/iceberg/0.8.0/source/src/spec/datatypes.rs)

The Parquet-only probe wrote an unshredded Parquet logical VARIANT with field ID 10, reopened the file and checked a string, a signed i64 and a Variant null. The main binary imports the MSVC runtime and Windows system DLLs. The subset introduces `thrift 0.23.0 → ordered-float 3.9.2` into a project already using `ordered-float 5.5.1`. Both candidates therefore stop at the original policy. [Fixture source](parquet_io.rs) · [Round trip](windows/columnar-io.txt) · [Build](windows/columnar-build.txt) · [Imports and file digest](windows/environment.txt) · [Target tree](windows/columnar-tree.txt) · [Delta](windows/columnar-delta.json) · [Subset audit](windows/columnar-deny.txt) · [Baseline audit](windows/baseline-deny.txt)

## Reproduce against the original lock

Use Python 3.12+, Git, the Rust 1.90.0 host toolchain and cargo-deny. Run from the repository root. The destination must be new. Set `mode` to either `combined` or `columnar`. The archived lock preserves the dependency solution, while cargo-deny normally fetches the current RustSec database. The database revision used in this review is in the environment log.

```powershell
$p = "docs/validation/phase1/sprint12/preflight"
$mode = "columnar"
$dest = "target/s12-repeat/$mode"
python "$p/materialize.py" $mode $dest
Copy-Item "$p/windows/$mode.lock" "$dest/Cargo.lock"
Push-Location $dest
cargo +1.90.0 build --locked -p s12-lake-probe
cargo deny check --deny warnings
Pop-Location
```

The separate Parquet format-control run uses `cargo +1.90.0 run --locked -p s12-lake-probe -- s12.parquet` inside the columnar probe. The three-row file is 527 bytes. Use `lock_delta.py <baseline-lock> <candidate-lock>` to regenerate the package delta. [Combined lock](windows/combined.lock) · [Columnar lock](windows/columnar.lock)
