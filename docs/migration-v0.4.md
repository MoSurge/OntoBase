# Upgrading to OntoBase 0.4.0

This document covers the local review build. The [0.3 migration guide](migration-v0.3.md) still applies, including the first persistent RDF assertion and the older reader's format fence.

## Before replacing a reader

1. Stop writers. Save the CLI and wheel versions, branch, tenant, commit, schema and authorization policies. Export a full bundle with a backup-authorized host. Keep the previous binaries, the bundle and its checksums off the database volume.
2. Import into an empty instance. Compare historical and current queries with both public and privileged accounts. Check inferred results, provenance, the lake publication and action receipts. Keep the source available until this comparison passes.
3. Replace compatible crates together. Confirm the Python package and native module agree with the installed distribution using the check below. Use a fresh process to avoid keeping a previous native library loaded.

```python
from importlib.metadata import version
import ontobase
from ontobase import _native

assert ontobase.__version__ == _native.__version__ == version("ontobase") == "0.4.0"
```

This version keeps OSEG rev 3 and the existing storage formats. Process-local leases, cached answers and proposed changes are never recovery inputs. Roll back by restoring the pre-upgrade backup on a clean instance with its original reader. Reconcile subsequent writes separately. Never overwrite a live directory or rely on an older binary to accept newer RDF state.

## Choosing a read policy

The default `global` view retains global conflict quarantine. Use `authorized_domain` for conflict decisions from authorized roots alone. These two views can yield different answers when a hidden statement conflicts with a public one.

* Caching starts **off**. The built-in Python binding offers `db.enable_view_cache()` for its fixed identity. Rust hosts can register up to eight independent slots, each with a 32 MiB quota and up to four entries. A live lease still consumes its quota after eviction. Temporary query work uses the request budget.
* A trusted host must supply a complete nonempty policy domain and advance its monotonic generation **before** permission changes. Revoke the registration, update policy, then register a fresh slot. Never reuse a generation. Leave caching off for plugins without that contract. Missing capability, missing identity or excess retained size bypasses reuse. Authorization failures still propagate. The optional query pin defaults to no reuse. Existing builder fields and method defaults stay intact.
* The point-in-time SPARQL index retains the entire visible graph. Governed global graphs with functional or disjoint constraints bypass this cache. Historical slices still get their own indexes. A cold request can cost substantially more than a hit. The bounded API still defaults to ten seconds. Rust callers can set a positive `SparqlExecutionOptions.timeout` up to sixty seconds. The shortest applicable host or reasoner limit wins.

## Retrieval, vectors and archives

* The existing PPR and PCST APIs retain their defaults. With `RetrievalPlanV2`, supply only paths matched against the question and caller-visible schema. An empty goal set uses the previous selection. The default depth is four, the hard limit eight. Keep the entire path and its witnesses together when packing, and recheck the final text with the model tokenizer. `Feasible` does not certify optimality.
* Dense and MRL searches can request `DenseSearchOptions::HighRecall` or `Exact`. Both need enough scores for all visible versions. High recall reranks a bounded shortlist and can miss results. Exact needs raw-read capacity for every eligible vector. The default filtered ANN route remains available without changing a segment.
* `pin_lake_archive` accepts a host-issued revocation clock and a lifetime of at most 60 seconds. Keep the private handle in process. Every probe checks current rights and the same snapshot. Confirm a positive Bloom hint against that snapshot. Reacquire after expiry or a change in authorization. One-off reads may cost less with the existing scan.

[Design and limits](adr/ADR-024-Authorized-View-Caching-and-Retrieval-Optimization.md) · [Local measurements](validation/phase2/sprint16/product/README.md)
