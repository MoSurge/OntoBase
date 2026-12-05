# Upgrading and restoring OntoBase 0.2

[简体中文](migration-v0.2.zh-CN.md)

1. Retain a consistent, tested backup under the old engine before upgrading. Record the tenant, branch, source commit and schema. Retain the original executable and every file referenced by the snapshot.
2. Open a copy with the 0.2 engine. Compare a pinned historical query and an authorized proof with their old results. The reader accepts existing OSEG v1 graph and vector segments in place. Publishing extended media for the first time advances the local format marker in the same transaction. An older engine rejects that database on open. To return to 0.1, restore the pre-upgrade backup and its original files.
3. For analytical delivery, wait for inference at the source commit, export a lake snapshot under the intended reader's authority, and record all three Iceberg snapshot IDs. Read the table metadata at those IDs. A directory can contain valid Parquet files outside a published snapshot. Static file copies retain the authority of their export time. Protect them separately when online permissions change.
4. For branch recovery, use the backup authority to export a full bundle into a new directory. Restore to an empty branch of the same tenant. Use one idempotency key across retries, including after a lost reply. Validate the old commit, current head, proofs and archive roots after reopening the destination with the source unavailable.

```sh
ontobase --db source export-lake --commit "$E"
ontobase --db source lake-files --commit "$E" lake-copy
ontobase --db source export-bundle --commit "$E" backup
ontobase --db restored import-bundle --commit 0 --key restore-01 backup
```

Set `E` to the source commit in the shell. The bundle binds its contents and dependencies to a BLAKE3-256 root. A missing or corrupt required object prevents publication. The target host reissues write leases and approval capabilities. Raw telemetry acknowledged by an external bypass stays with that external system. Retain its replay data and configuration separately.

The warm writer uses the VTXF v1 standard encoding subset documented in ADR-020. Cascaded compression is outside this profile. Custom plugins can return structured `Unsupported` for optional archive capabilities. [Storage format](adr/ADR-018-Multimodal-MUVERA-and-MRL-Segments.md) · [Archive and bundle contract](adr/ADR-020-Vortex-Iceberg-Lake-and-Bundle-Export.md) · [Recovery tests](validation/phase1/sprint12/implementation/README.md)
