# Linux x86_64 release rehearsal

The Linux CLI and `cp310-abi3` wheel were built and installed from `1952a6ef282af802f2958d77f31407019adf0301` in the official PyPA `manylinux_2_28_x86_64` image pinned at `sha256:d325f4e0a9735c2dd2f37e20ebd5e3c062ad21de0f33cdb8b932d094662f0c05`. The image ran locally under containerd in a disposable, hardware-accelerated x86_64 guest. [Image and toolchain provenance](provenance.json) 路 [Container image record](container-images.txt) 路 [Compiler and interpreter versions](environment.txt)

The build used Rust 1.90.0 and the 421 crate archives verified against the Cargo lock. `auditwheel show` accepted the platform tag. `readelf -WV` found maximum `GLIBC_2.28` on both the CLI and the native extension. [Build](build.txt) 路 [Wheel platform audit](auditwheel.txt) 路 [CLI ELF versions](readelf-0.txt) 路 [Wheel ELF versions](readelf-1.txt) 路 [CLI linkage](elf-linkage-0.txt) 路 [Wheel linkage](elf-linkage-1.txt) 路 [Asset hashes](SHA256SUMS)

All five fresh CPython environments installed the same wheel. Each interpreter used its own symlinked environment for the native signatures and mypy consumer tests. [Interpreter selection controls](symlink-controls.txt) 路 [Strict metadata check](twine.txt) 路 [Rendered README](pypi-readme.txt) 路 [Forced source bytecode and three audit controls](bytecode-verify.txt)

| Installed interpreter | Native exports / signatures | Rejected signature drift | Expected mypy diagnostics | Exit |
| --- | ---: | ---: | ---: | ---: |
| [CPython 3.11.18](cp3.11.txt) | 3/3 路 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.12.16](cp3.12.txt) | 3/3 路 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.13.18](cp3.13.txt) | 3/3 路 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.14.10](cp3.14.txt) | 3/3 路 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.15.2](cp3.15.txt) | 3/3 路 9/9 | 3/3 | 5/5 | 0 |

The three empty-cache Quickstarts acquired the tested binaries and wheel from the local artifact directory. Each run used a fresh database, interpreter environment and package cache.

| Run | Elapsed seconds | Limit | Exit |
| --- | ---: | ---: | ---: |
| [1](quickstart-1.txt) | 10.921 | 300 | 0 |
| [2](quickstart-2.txt) | 9.576 | 300 | 0 |
| [3](quickstart-3.txt) | 9.997 | 300 | 0 |

The four offline examples passed against the built CLI and installed wheel, including stdio, loopback HTTP and the standard protocol adapter. GUI client sessions and online models require separate live runs. [Scenario evidence](examples.txt) 路 [Full platform transcript](platform-checks.txt) · [Final platform exit](result.txt)

The first Linux run of the previous revision `702c1ad` exposed a type-check harness error on symlinked venv launchers. Its failure and full cold release compilation are retained for review. [Original CPython 3.11 failure](cp3.11-venv-negative.txt) 路 [Cold build](cold-build-702c1ad.txt)
