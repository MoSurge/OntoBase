# ontobase-segment

Immutable OSEG graph encoding and snapshot-pinned adjacency. Read and write content-addressed graph segments with adjacency, vector and text sections.

## Versioned text analyzers

Create a `text::TextAnalyzerRegistry` and register an `AnalyzerSpec` with a
factory that returns a fresh Tantivy `TextAnalyzer`. Bind each profile and
epoch to one deterministic pipeline, including its dictionary. Increment the
epoch when the pipeline changes.

Pass the spec and `registry.get(&spec)?` to `search_fields::seal_with_analyzer`
or `search_fields_v2::seal_with_analyzer`. Supply the registry to
`SnapshotSearch::open_with_analyzers` and the spec to `text_with_analyzer`.
An unknown profile or epoch fails at open. Reindex visible documents in a
field together before changing its epoch. A query rejects mixed epochs even
when the mismatched documents contain none of the query terms.

All text indexes use blocks `0x180..=0x182`. Field-bearing segments always
store text authorization witnesses at `0x183`. Only custom indexes set bit
`0x20` and store `TA01` metadata at `0x184`. Readers reject either one
without the other. Older readers reject the new bit. Custom analyzers require a
registry-aware sealer and reader throughout the life of a segment, including
compaction.

This crate is part of [OntoBase](https://github.com/MoSurge/OntoBase) and is distributed under the [Apache License 2.0](LICENSE).
