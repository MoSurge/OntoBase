# ontobase-runtime

Application composition and guarded action dispatch for OntoBase. Assemble the six engine plugins with `OntoBaseBuilder` and execute scoped reasoning, extraction and action operations.

## Hosts with custom text analyzers

Register every sealed profile and epoch in an `ontobase_segment::text::TextAnalyzerRegistry`.
Pass the registry to `builder.build_with_text_analyzers(Arc::new(registry))`.
Both source authorization paths, extraction, grounding and memory recall share
this registry. For a separate search or security wrapper, pass
`host.text_analyzers().clone()` to `SnapshotSearch::open_with_analyzers` or
`extraction::source_security_with_analyzers`.

Grounding uses the analyzer of the visible sealed rows for each predicate and
model, including when scoring hot rows alongside them. A hot-only slot uses
`default@0`. Missing registrations fail at open. Grounding rejects a slot
with conflicting visible profiles or epochs. The original `build()` supports
default segments only. Custom segments still require a registry-aware writer
for sealing and compaction.

This crate is part of [OntoBase](https://github.com/MoSurge/OntoBase) and is distributed under the [Apache License 2.0](LICENSE).
