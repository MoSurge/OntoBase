# Production Rust source delta

Run from the checkout root with an offline Rust 1.90.0 dependency cache.

```console
python docs/validation/phase2/sprint14/product/gates/source_audit.py
```

The audit reads `8dc0cbf` from Git and compares it with the local source files. It resolves the library, binary and build-script module trees from Cargo metadata, including the Python extension. It parses authored Rust with the locked versions of `syn` and `proc-macro2` in a separate temporary package. Comments and literals produce no matches. Inline test-only items, test-only modules and integration targets have their own totals. Authored macro inputs are included. The file fingerprint covers the relative names and LF-normalized contents of every `*.rs` file under `crates/`.

The baseline has 18 authored `unsafe` tokens in the SIMD and mmap modules and 20 calls to the existing PGQ/GQL parser's fallible `Parser::expect(..) -> Result<()>` method. Baseline production `.unwrap()` calls total zero. The scanner records any newly introduced method spelling as a finding, even when a custom method is unrelated to panic. Moving a match from test-only to production also counts as a production addition. A nonempty production delta exits 1. The JSON records the actual exit code, lists baseline paths and reports the production and test deltas separately. [Source and result](source-audit.json) · [Parser method](../../../../../../crates/ontobase-cli-sdk/src/language/parser.rs)
