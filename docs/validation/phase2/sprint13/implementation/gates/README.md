# Workspace gates

Tested source `1952a6ef282af802f2958d77f31407019adf0301`.

| Gate | Command | Exit | Elapsed |
| --- | --- | ---: | ---: |
| [fmt](fmt.txt) | `cargo fmt --all -- --check` | 0 | 4.108 s |
| [clippy](clippy.txt) | `cargo clippy --locked --workspace --all-targets -- -D warnings` | 0 | 14.061 s |
| [deny](deny.txt) | `cargo deny check --deny warnings` | 0 | 12.023 s |
| [test-no-python](test-no-python.txt) | `cargo test --locked --workspace` | 0 | 215.855 s |
| [msrv](msrv.txt) | `cargo +1.90.0 build --locked --workspace` | 0 | 21.365 s |

The default workspace test run reported 310 passed, 0 failed and 17 ignored. Python executables were absent from Cargo's PATH and PYO3_NO_PYTHON was set. The ignored cases remain visible in the raw transcript.

All 421 registry lock entries match the approved baseline byte-for-byte. The normal/build dependency declarations and deny.toml are identical. All 215 production source/build-script files were compared. The Rust changes add zero unsafe blocks, unwrap calls or expect calls to production paths. [Source and dependency comparison](dependency-scope.json)
