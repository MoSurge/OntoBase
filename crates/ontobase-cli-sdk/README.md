# OntoBase CLI and MCP server

`ontobase` opens a local database and its six plugins. Use an existing database
with a registered ontology. The [Python SDK](https://github.com/MoSurge/OntoBase/tree/main/crates/ontobase-python) can
create one and publish its first source commit.

```shell
ontobase --db demo.ontodb query --dialect gql --valid-at-ns 0 "MATCH (a)-[e:links]->(b) RETURN b"
ontobase --db demo.ontodb serve
ontobase --db demo.ontodb serve --listen 127.0.0.1:8765
```

The first server command uses newline-delimited JSON-RPC on stdio. The HTTP
command requires a deployment-provided `ONTOBASE_MCP_TOKEN` of at least 24
bytes. Serve one principal, namespace, tenant and branch per process. HTTP
clients send a bearer token to `POST /mcp` and accept JSON and event streams.
The protocol version is `2026-07-28`. The [transport contract tests](tests/mcp_contract.rs)
include requests for both transports and [tools.json](src/mcp/tools.json)
contains the input and output schemas for all four tools.

### SPARQL and RDF on an existing host

For a host assembled with `OntoBaseBuilder`, call
`ontobase_cli_sdk::interop::sparql_on_host(&host, ctx, source).await`.
The default uses the global governance view. Use
`sparql_on_host_with_options` to select a view, reasoning budget and deadline,
or `export_rdf_on_host_with_view` to serialize the authorized graph.
The context pins the branch and commit. The host's security evaluator must
authorize RDF scope, including on a cache hit. Enabling a projection cache
on the host lets eligible point-in-time queries reuse the same index.

### Extracting facts from a Passage

Publish an ontology with an `extraction` mapping for its identity, source,
witness, pending and conflict predicates. Pin the source commit and business
instant. The class, Passage and body FactId use the same 16-digit hexadecimal
identifiers as the query API. The grammar response contains the dialect,
schema epoch, BLAKE3 digest and grammar text.

```shell
ontobase --db demo.ontodb grammar --commit 2 --valid-at-ns 0 --class 0100070000000001 --format llguidance
ontobase --db demo.ontodb extract --commit 2 --valid-at-ns 0 candidate.json
```

The extraction envelope names `class`, `passage`, `body_fact`, `query`,
`idempotency_key`, an optional dense `vector`, and `document`. Pass the
original candidate JSON as the string in `document` so the host can detect
duplicate keys. The Passage body must be visible at the pinned instant.
MCP clients can discover the grammar URI through `resources/templates/list`
and submit the same envelope as `input` to `ontobase/extract` with their
existing `context_id`. An action request can set `approval_ticket` to
`true` for a structured, host-bound pending ticket.
See the [schema and real candidate fixtures](../ontobase-runtime/tests/chk08/)
and the [authorization contract](../../docs/adr/ADR-017-Plugin-Evolution-and-Extraction-Gate.md).

Ground entities at a fixed business instant and keep the returned `context_id`
for context expansion, simulation and action invocation. The server accumulates
evidence trust on this handle. Network callers have external provenance; an
automatic action involving such input requires approval. The action catalog
declares the input type and byte order for each field. Always supply the same
idempotency key when retrying the same operation.

For historical queries omit `--valid-at-ns`. Use `--commit` to pin a source
epoch and `--params` for a JSON object of parameter bindings. Supported graph
patterns, error spans and authorization rules are documented in
[ADR-016](../../docs/adr/ADR-016-Protocol-and-Embedded-SDK.md).

## Grounding with multiple vector models

A point-in-time `onto_ground_entities` request can select up to eight catalog
slots in `query.slots`. Each slot names the 4-byte predicate in hexadecimal,
the model name from the pinned schema, and its modality. For example, this
`query` object searches a two-token embedding and a 64-bit fingerprint in
two slots registered under the same predicate and model name.

```json
{
  "slots": [
    {"predicate":"00000004","model_id":"paired","modality":"multi_vector","tokens":[[1,0],[0,1]]},
    {"predicate":"00000004","model_id":"paired","modality":"binary","bytes_base64":"AAAAAAAAAAM="}
  ]
}
```

Use `"modality":"dense"` and `"values":[...]` for a dense or Matryoshka
slot. The host selects the metric and prefix length from the catalog.
Fingerprint bytes are base64-encoded big-endian u64 words. Bit zero is the
least significant bit of the first word. Unused high bits of the final word
must be zero. Each ranking votes once per entity. The returned context binds
the authorized evidence used in ranking and carries its trust into actions.
