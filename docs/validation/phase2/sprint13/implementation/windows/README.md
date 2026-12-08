# Windows x64 MSVC · installed distribution

Rust 1.90.0 and maturin 1.16.0 built the native CLI, trusted example host and full-engine stable-ABI wheel from `1952a6ef282af802f2958d77f31407019adf0301`. The platform build and checks use the same Python entry points as the release workflow. The wheel has 12 verified RECORD members, including `ontobase/py.typed`, `ontobase/_native.pyi`, three license notices and a CycloneDX build SBOM with 429 components. [Platform build](build-platform.txt) · [Platform checks](platform-checks.txt) · [Inventory](manifest.json) · [SHA-256](SHA256SUMS) · [RECORD audit](wheel-audit.json)

The build began with two real bytecode files present under the package source. The final wheel contained zero cache files. The final archive audit rejected all three RECORD-consistent contaminated fixtures and the earlier wheel built from `104a193`, which carried two cache files. [Source cache before build](bytecode-prepare.txt) · [Final wheel and negative controls](bytecode-exclusion.txt) · [Earlier wheel rejection](bytecode-previous-negative.txt)

Every cell installed the same wheel in a fresh virtual environment outside the source checkout. Every cell exercised GIL release, both sides of the durable cancellation boundary, query, reasoning, action, lake and restored bundle behavior. The signature test compares the installed native class exports, constructors and methods against the installed stub, then deliberately renames a parameter, a method and a class and checks that all three changes fail. The opaque Origin also rejects both direct construction probes. Each mypy run verified the selected interpreter's environment prefix before checking the positive consumer and the five expected negative diagnostics. A separate control supplied a different environment prefix and observed rejection. Windows used ordinary virtual environment launchers. The Linux matrix requires a symbolic link at the launcher path. [CPython inputs](python-downloads.json) · [Strict SDK source check](sdk-types.txt) · [Wrong environment control](typing-prefix-negative.txt)

| Interpreter and raw log | Class exports | Constructors / methods | Signature drift rejected | Expected static diagnostics | Exit |
| --- | ---: | ---: | ---: | ---: | ---: |
| [CPython 3.11.9](cp3.11.txt) | 3/3 | 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.12.10](cp3.12.txt) | 3/3 | 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.13.2](cp3.13.txt) | 3/3 | 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.14.10](cp3.14.txt) | 3/3 | 9/9 | 3/3 | 5/5 | 0 |
| [CPython 3.15.2](cp3.15.txt) | 3/3 | 9/9 | 3/3 | 5/5 | 0 |

Three cold Quickstarts used the locally assembled final bytes. Each run had a fresh home, package cache, environment and database. Elapsed times including acquisition and recovery were [15.826 s](quickstart-1.json), [15.129 s](quickstart-2.json), [14.066 s](quickstart-3.json). All three exited 0.

Twine 7.0.0 accepted the final wheel with `--strict`. The PyPA Markdown renderer produced one heading and two code blocks from its embedded README. Both README links and the five project URLs have absolute HTTPS destinations. [Twine strict check](twine.txt) · [Markdown rendering](pypi-readme.txt)

The four offline examples ran from an external consumer environment with the final CLI, installed wheel and trusted review host. The MCP case covers the stdio adapter, loopback HTTP, initialization, tool listing and tool calls. GUI clients and remote LLM providers require separate live runs. [Installed wheel](example-install.txt) · [Examples and assertion counts](examples.txt)

The initial standalone [CLI build](build-cli.txt) and [wheel build](build-wheel.txt) record the local toolchain warm-up before the fixed source revision.
