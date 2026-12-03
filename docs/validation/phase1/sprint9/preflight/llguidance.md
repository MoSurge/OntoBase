# LLGuidance consumer preflight

The proposed wire format is UTF-8 LLGuidance Lark with the `%llguidance {}` header and a `start` rule. This probe exercises the official LLGuidance 1.9.1 consumer against the [v0.1 invoice extraction fixture](../../../../../crates/ontobase-metamodel/tests/fixtures/invoice.schema.json). It runs in a separate Python environment with a 256-byte vocabulary and EOS. All cases check the next-token mask, including EOS for a completed document. The validation tool is MIT-licensed. The product uses its existing Rust grammar exporter and carries no additional runtime package. [Upstream Lark syntax](https://github.com/guidance-ai/llguidance/blob/v1.9.1/docs/syntax.md) · [Matcher API](https://github.com/guidance-ai/llguidance/blob/v1.9.1/python/llguidance/_lib.pyi) · [License](https://github.com/guidance-ai/llguidance/blob/v1.9.1/LICENSE) · [Wheel provenance](https://pypi.org/project/llguidance/1.9.1/)

| Observed consumer behavior | Consequence for the Sprint 9 contract |
| --- | --- |
| The unmodified schema fails compilation on `uniqueItems`. After removing this keyword at the two known array fields, the consumer accepts `[1,1]`. | Preserve the original array through validation. Reject duplicate values before interning, normalization to sets, or generating fact mutations. |
| The projected fixture compiles without warnings. Unknown properties, invalid item types, cardinality errors, out-of-range values and premature EOS are masked. | Share object-local shape constraints across formats. Graph paths, class membership and persisted SHACL constraints require host validation under the write snapshot. |
| The consumer masks a reversed property order that is permitted by JSON Schema. | Document canonical property order for constrained generation. |
| A standalone full-range signed integer JSON constraint fails compilation. Native Lark digit rules for two narrow intervals at the i64 limits accept both endpoints and mask adjacent overflow. | Use the existing exact decimal range decomposition with LLGuidance syntax for `Int64` and `TimestampNs`. Review checkpoint 2 must cover the entire domain in the product exporter. |

The [Windows log](llguidance-windows.txt) records two expected compilation diagnostics and 14 token-mask cases. This run covers the consumer and fixture. The 1,000-sample persistence gate requires the integrated extractor, resolver and transactional validation in checkpoint 2.

## Reproduce

Run under Python 3.11+ from the repository root. On Windows the virtual environment interpreter is `target/llg-probe/Scripts/python.exe`. On Linux use `target/llg-probe/bin/python` for the last two commands.

```shell
python -m venv target/llg-probe
target/llg-probe/Scripts/python.exe -m pip --isolated install --only-binary=:all: --no-deps llguidance==1.9.1
target/llg-probe/Scripts/python.exe -I docs/validation/phase1/sprint9/preflight/llguidance_probe.py
```

To fingerprint a downloaded wheel as in the recorded run, pass its path to the probe with `--wheel`.
