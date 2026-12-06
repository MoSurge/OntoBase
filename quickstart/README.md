# OntoBase in five minutes

[中文](README.zh-CN.md)

Start with the matching source checkout, standard CPython 3.11–3.15 with pip 22.3 or later, and the two artifacts for your platform from the matching v0.3 candidate manifest. Use the x64 Windows build or the x86_64 Linux build on glibc 2.28 or later. The CLI and wheel contain the engine. The example runs locally without a Rust toolchain or model weights.

Keep the original filenames, put the CLI and wheel in the same directory, and run from the repository root.

```shell
python quickstart/verify.py --artifacts ./dist/v0.3 --manifest release/v0.3/manifest.json --output quickstart-result.json
```

`--artifacts` also accepts an HTTPS mirror containing the files. The timer starts before copying or downloading them. The verifier checks the size and SHA-256 of each artifact, creates an empty home, cache, database and virtual environment, installs the wheel offline, and checks both installed versions. It reports elapsed time, the artifact and license digests, and the results below. Each run must finish in 300 seconds.

1. Create records and a time-bounded cycle. A second title fails SHACL without advancing the commit. PGQ and GQL return identical authorized graph rows. Inspect an inferred proof at two business times.
2. Start the standalone CLI over MCP stdio. Ground an entity, expand its PPR/PCST context within the token limit, and simulate an edge retraction. Evidence from an external passage requires approval when it reaches the action gate. A separate operator decision invokes the example Wasm module. Replaying its key across a restart returns the original receipt and preserves the historical rows.
3. Extract an identity from a passage and replay the extraction. Query a named vector slot with its typed evidence. Consolidate an episode into semantic and procedural memory. Feed twelve telemetry readings through the hysteresis bridge and observe one entry and one recovery.
4. Publish an authorized lake and deliver its three Iceberg v3 tables into a temporary directory. Check explicit snapshot IDs, row lineage, both Avro manifest envelopes, and the Parquet and Puffin envelopes. Export a self-contained bundle, remove the source database, raw telemetry and delivered files, then import into an empty instance. Reopen and compare two historical bounded-path queries, the model slot, the three memory tiers and the lake receipt. Replaying the last telemetry reading remains idempotent.

The [graph and MCP example](scenario.py) and [Phase 1 example](phase1.py) use disposable databases. See the [RC validation records](../docs/validation/phase1/v0.2-rc/) for platform timings. Independent table-reader and Vortex interoperability results are available in the [Sprint 12 evidence](../docs/validation/phase1/sprint12/).
