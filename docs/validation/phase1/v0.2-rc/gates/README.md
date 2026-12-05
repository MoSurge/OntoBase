# Local Windows workspace gates

The commands ran against the 0.2.0 engine at `3bd22530d176e9f23faf9ff8b21b5032b28b3866`. The target was Windows x64 MSVC. The recorded tool versions and exact RustSec advisory database revision are in the [machine-readable results](results.json).

| Gate | Exit | Observed |
| --- | ---: | --- |
| [Format](fmt.txt) | 0 | Workspace matched rustfmt. |
| [Clippy](clippy.txt) | 0 | All targets, locked graph, warnings denied. |
| [cargo-deny](deny.txt) | 0 | Advisories, bans, licenses and sources passed with warnings denied. |
| [Default workspace tests](test-no-python.txt) | 0 | 310 passed, 0 failed, 17 ignored. |
| [Rust 1.90.0 workspace build](msrv.txt) | 0 | All workspace members compiled. |
| [Release workspace](release-workspace.txt) | 0 | Rust 1.90.0 optimized build completed. |

A separate run removed all Python interpreters and launchers from the Cargo subprocess search path, set `PYO3_NO_PYTHON=1`, and checked the default normal/build/dev dependency graph. It found zero PyO3 packages and passed the same 310 tests. The installed-wheel matrix enables the Python extension explicitly. [Isolated default run](default-features.txt)
