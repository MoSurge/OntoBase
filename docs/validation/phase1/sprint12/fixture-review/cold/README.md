# Two append-only Iceberg v3 snapshots

This fixture builds in a disposable copy of the complete workspace at `abd3da2`. Its dependencies are Parquet 58.4.2 with the Arrow feature, parquet-variant 58.4.2 and the existing serde_json dependency. The reviewed fixture lock adds seven registry packages. The Rust executable writes the table, closes each file and verifies both snapshots. A second process opens the saved files and repeats verification. The independent reader is the acceptance oracle for table interoperability. [Workspace materializer](../materialize.py) · [Exact fixture lock](probe.lock) · [Windows Rust 1.90.0 build](windows-build.txt) · [Windows reopen](windows-readback.txt)

| Requested snapshot | Rows in entity order, each shown as (entity, Variant, inherited row ID, last updated sequence number) |
| --- | --- |
| 101 | (11, string “lake”, 0, 1), (12, i64 −42, 1, 1) |
| 202 | Both preceding rows plus (21, Variant null, 2, 2), (22, boolean true, 3, 2) |

The v3 table schema gives field 1 the type `long` and field 10 the type `variant`. The Parquet data files carry Variant metadata and value as required binary children of the annotated group. The two Iceberg metadata generations allocate next-row-id 2 and 4. Each append creates a data file, an Avro OCF leaf manifest and a manifest list. The second list preserves the first manifest's row ID and sequence number and adds the new manifest. Both data files omit the physical lineage columns. The table reader must inherit the first row ID and sequence number through the manifest list and assign IDs by row position. An extra valid Parquet file under `data/` contains entity 777. Neither manifest lists it. [Iceberg row lineage and manifests](https://iceberg.apache.org/spec/) · [Parquet Variant](https://github.com/apache/parquet-format/blob/master/VariantEncoding.md)

Snapshot 202 registers a standard Puffin statistics file. Its custom blob has type `org.ontobase.fixture.marker.v1`, input field 10, snapshot 202, sequence number 2 and the 20-byte payload `ontobase-variant-202`. It carries no data required for row reconstruction. The fixture checks the metadata entry, framing, footer size, offsets and payload after reopening. The independent reader additionally compares explicit snapshot results when this custom statistic is present and when it is ignored. [Puffin specification](https://iceberg.apache.org/puffin-spec/) · [Second metadata generation](fixture/metadata/v2.metadata.json)

## Repeat the fixture

Run from the repository root with Python 3.12+ and Rust 1.90.0. Use a new workspace destination and an empty table location.

```shell
python docs/validation/phase1/sprint12/fixture-review/materialize.py cold target/s12-repeat/cold-workspace
cargo +1.90.0 build --locked --manifest-path target/s12-repeat/cold-workspace/Cargo.toml -p s12-lake-probe
cargo +1.90.0 run --locked --manifest-path target/s12-repeat/cold-workspace/Cargo.toml -p s12-lake-probe -- target/s12-repeat/table
cargo +1.90.0 run --locked --manifest-path target/s12-repeat/cold-workspace/Cargo.toml -p s12-lake-probe -- --verify target/s12-repeat/table
```

The default writer embeds the table's actual absolute file URI so a standard Iceberg reader can follow every link. To reproduce the **checked-in byte fixture** at any local destination, pass `file:///ontobase-fixture/objects` as the final writer argument. This is its frozen logical table URI. The Rust verifier maps it back to the supplied directory. An external engine must see that logical location or use a freshly generated table at a native URI. The two sets of file hashes record these distinct URI inputs. [Portable fixture hashes](fixture.sha256) · [Native Windows table hashes](windows-input.sha256)

The writer covers only this unpartitioned append fixture with four fixed values, one OCF block per file and the null Avro codec. Mutable catalog publication, distributed transactions, histories with deletes, general Avro decoding and the three production semantic tables remain separate implementation work.
