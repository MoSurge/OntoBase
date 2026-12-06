# OntoBase Agent examples

Use standard CPython 3.11–3.15 on Windows x64 or Linux x86_64 (glibc 2.28+). Run the commands from the repository root. Install the wheel matching your platform and put the same version of the `ontobase` CLI on PATH. A local wheel installs with `python -m pip install <wheel-file>`; following PyPI publication the command is `python -m pip install ontobase`. [Release assets](https://github.com/MoSurge/OntoBase/releases/latest) · [中文](README.zh-CN.md)

## Five-minute start

```shell
python examples/agent-loop-adapter/run.py --offline
python examples/mcp-client-configs/run.py --offline --cli ontobase
```

The first command executes an async tool loop against the installed database engine. The second launches an actual MCP server on stdio and on authenticated loopback HTTP. Each command uses a fresh temporary database and needs no model, API key or third-party Python SDK. Checkouts supply the small ontology and Wasm fixtures.

## Connect Claude Desktop or Cursor

Create a sample database in a new directory and note the tenant (7), source commit and valid time returned by the command:

```shell
python examples/mcp-client-configs/run.py --seed-db demo-db
python examples/mcp-client-configs/configure.py --db demo-db --tenant 7
```

Merge the printed `mcpServers.ontobase` entry into your Claude Desktop configuration or Cursor `.cursor/mcp.json`, then restart/reload the client. It starts the adapter over stdio and the native CLI as a subprocess. Ask the client to search for “Archived” with `onto_ground_entities` at the printed commit and valid time. Pass the returned `context_id` to `onto_expand_context` and `onto_invoke_action` to retain the same authorization and provenance. Only one local server should own the database directory at a time.

For an existing loopback HTTP server, provide the same `ONTOBASE_MCP_TOKEN` in the server's and local client's process environments. Start the server in a terminal and generate the alternative config in another:

```shell
ontobase --db demo-db --tenant 7 serve --listen 127.0.0.1:8467 --memory --archives
python examples/mcp-client-configs/configure.py --url http://127.0.0.1:8467/mcp
```

The generator resolves absolute paths on the current computer and emits no credentials. Hand-editable samples are available for [Claude Desktop](mcp-client-configs/claude-desktop.json) and [Cursor](mcp-client-configs/cursor.json).

| Client or boundary | Supported interface | Verification |
| --- | --- | --- |
| Local initialize-based stdio client → bridge → native stdio / HTTP | Initialize, initialized notification, ping, list/call tools and list/templates/read resources. The adapter negotiates the legacy client version and constructs native per-request metadata and HTTP headers. It converts the single-message SSE tool result into a stdio response, including text and structured content. | Both transports run the 2025-11-25 handshake, all four tools and grammar retrieval. Native discovery checks scoped extensions, and incorrect Bearer auth returns 401. |
| Claude Desktop / Cursor GUI | Use the local stdio adapter for either upstream. For Claude's cloud-hosted remote connectors, a localhost address refers to a different host. | Configuration templates supplied. GUI sessions require separate validation on the chosen client version. |
| Native OntoBase clients | Native `2026-07-28` and `server/discover`; memory/archive extensions are discovered on the server-bound tenant. | Offline probes exercise scoped discovery. The initialize adapter exposes the standard tools/resource subset. |

The adapter serves one request at a time. It supports no subscriptions, batching, sampling or mid-request cancellation. Supported legacy versions are listed in [bridge.py](mcp-client-configs/bridge.py). [MCP lifecycle](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle) · [Claude connector guidance](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp) · [Cursor MCP](https://cursor.com/docs/context/mcp)

## Constrained extraction and independent review

Build the example reviewer once with Rust 1.90.0. The native build can take longer than the five-minute installed-wheel start.

```shell
cargo +1.90.0 build --locked --release -p ontobase-cli-sdk --example review_host
python examples/constrained-extraction-agent/run.py --offline --host target/release/examples/review_host
```

Use `review_host.exe` on Windows and the corresponding Cargo target directory if overridden. The example defines TBox/SHACL, exports the native LLGuidance Lark grammar and submits raw candidate JSON. Seven invalid cases leave the source head unchanged after reopen. A valid relationship retains external provenance; a canonical identity merges only with authorized type evidence. Two stores with differing hidden identity keys produce identical public extraction receipts. A separate similarity-only candidate remains pending until the trusted Rust host reviews the identity decision. The host then obtains and approves an action ticket in-process. The fixture checks the live KBox guest and commit counters, the branch head, denial of a foreign issuer, and idempotent replay.

```shell
python examples/constrained-extraction-agent/run.py --endpoint http://127.0.0.1:8080/v1 --model local --host target/release/examples/review_host
```

Real mode uses a llama.cpp/OpenAI-compatible chat endpoint with the `grammar` request field and a build that supports native LLGuidance. A randomized literal probe must succeed before the exported grammar is used. Supply `ONTOBASE_MODEL_KEY` if your endpoint requires one. Model output still goes through the same host validation. The two prompts on the local reviewer's terminal are independent decisions. Only the offline temporary fixture supplies scripted officer decisions. Keep this executable and its capability outside the model's tool registry. Online inference requires a configured server. [LLGuidance integration](https://github.com/ggml-org/llama.cpp/blob/master/docs/llguidance.md)

## Maintenance memory and telemetry

```shell
python examples/bitemporal-memory-telemetry/run.py --offline
python examples/bitemporal-memory-telemetry/run.py --serve --cli ontobase
```

The sample consolidates a maintenance episode into semantic and procedural records, compares their weights one day later, and declares the procedural predicate immortal. Hysteresis filters 156 deterministic observations into one enter and one recover. A 60 ns gap following two high samples requires explicit host restart and leaves the cursor and source epoch unchanged. A different namespace cannot recall the immortal row. Six authorized bitemporal point reads cover the open and closed half-open interval. The program exports three Iceberg tables plus a self-contained bundle, removes the source, reopens an imported instance and checks historical results. `--serve` exposes that recovered example on native MCP stdio, keeping the process and its temporary database alive for the connected agent. Diagnostics go to stderr.

## Async framework loop

```shell
python examples/agent-loop-adapter/run.py --offline
python -m pip install "openai-agents==0.26.2"
python examples/agent-loop-adapter/run.py --model MODEL_NAME
```

For real mode install the optional SDK in a separate environment with the OntoBase wheel, configure its model credentials and substitute an available model name. The example registers three narrow async tools using the Agents SDK's `function_tool` and `Runner.run`. Only the host selects the database scope and holds the decision handle. Both modes use the same tool functions. The offline controller checks taint escalation, independent operator replay, GIL release, cancellation of a pending read and both durable cancellation boundaries. The real provider call requires credentials. [Agents SDK runner](https://openai.github.io/openai-agents-python/ref/run/)

## Run the four offline contracts

```shell
python examples/run.py --offline --cli ontobase --host target/release/examples/review_host --output results/examples.json
```

The report records each subprocess exit, assertions, runtime, platform binary hashes and the installed native extension hash. Neither model credentials nor network downloads enter the offline path.

## RDF exchange and SPARQL

Install the matching wheel and run the following command with the candidate CLI. It checks three serializations, historical reads, caller scopes and an empty-database round trip. [RDF example](rdf-sparql/README.md)

~~~shell
python examples/rdf-sparql/run.py --cli PATH_TO_ONTOBASE
~~~
