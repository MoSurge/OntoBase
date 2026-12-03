# Official LLGuidance interoperability

The metamodel supplies native Lark grammar bytes to the official LLGuidance 1.9.1
consumer. The test vocabulary contains all 256 byte tokens and a separate EOS
token. It requires zero compiler warnings, checks masks at every position of
16 documents, and compares full-document acceptance for 1,274 signed integer
and timestamp examples against Python's arbitrary-precision integer bounds.
The output records the hashes of the two grammars. [Release log](llguidance-release.txt).

The canonical generation order is increasing property name. The host also accepts
unordered raw JSON, rejecting duplicate decoded property names and duplicate
canonical scalar values. The candidate cannot supply catalog-managed type,
equality, review or provenance predicates. A token-valid reference still needs a
transactional class, source-version and authorization check. [Native grammar format](https://github.com/guidance-ai/llguidance/blob/v1.9.1/docs/syntax.md).

Install the pinned test consumer in an isolated Python environment, set
`ONTOBASE_LLG_PYTHON` to the absolute path of its interpreter, and run from the
repository root:

```text
python -m pip install --only-binary=:all: --no-deps llguidance==1.9.1
cargo +1.90.0 test --locked --release -p ontobase-metamodel --test ontology -- --include-ignored --nocapture
```

The 1,000-case storage gate uses the same official consumer and the raw Rust
grammar for its Paper fixture. Unknown classes stop at grammar selection.
For selected classes, the matcher tests the complete UTF-8 document followed by
EOS. The persistence gate separately exercises direct candidate submission for
every case, including those already masked during generation.
