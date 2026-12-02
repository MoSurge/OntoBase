# OntoBase CLI and MCP server

`ontobase` opens a local database and its six plugins. Use an existing database
with a registered ontology. The [Python SDK](../ontobase-python/README.md) can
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
