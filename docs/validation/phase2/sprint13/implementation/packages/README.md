# Rust package verification

Rust 1.90.0 on Windows x64 MSVC generated and verified **11/11** crates for local review. Cargo extracted and compiled each package against the staging registry. A second, source-free workspace compiled all targets from those same archives, including integration tests and the trusted example host. Both commands exited `0`. [Cargo output](archives.txt) · [Archive-only build](unpacked-tests.txt) · [Sizes and SHA-256](results.json)

The 12th member, `ontobase-python`, resolves to an empty publish allowlist; the verifier asserts that it is the sole excluded member. All 11 packaged manifests carry the Apache-2.0 SPDX expression, complete license, crate README, repository, description, keywords and categories. Archive member bytes are compared to the checkout, with Cargo-generated manifests, locks and VCS metadata handled separately. First-party registry dependencies resolve in topological order. Third-party package versions and checksums are checked against the product lock. [Individual package inventories](file-lists.txt)

The query-session and reasoner security suites now run in `ontobase-runtime`; tests sharing the independent six-plugin host run together in `ontobase-cli-sdk`. Comparison with the first-review commit covers 15 relocated files, 31 tests and 375 assertion macros. The comparison accounted for formatting and the two relocated fixture paths. [Relocations and example digest](test-relocations.json)

From a clean checkout with Rust 1.90.0 installed:

```shell
python release/package_check.py --output results/crates
```

The recorded run used the committed Rust sources at `1952a6ef282af802f2958d77f31407019adf0301` and added `--offline`, with the locked registry inputs already cached. This is a local crates.io-format packaging check; actual registry publication requires separate authorization.

A first invocation with full debug symbols used Cargo's default parallelism. The native package verifier completed, but concurrent MSVC test linking exhausted host memory (Cargo exit 101). The final run used two Cargo jobs and the release workflow settings `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`. Both invocations compile all targets. [Initial compiler output](unpacked-full-debug-initial.txt) · [Final source and archive digests](archive-revisions.txt)
