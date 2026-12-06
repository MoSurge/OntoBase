# OntoBase embedded Python SDK

Build the local wheel from this directory with `maturin build --release --locked`.
Install the resulting wheel in a virtual environment. The extension contains the
Rust engine and opens the database in the Python process. The Windows x64 and
manylinux_2_28 x86_64 wheels support standard CPython 3.11 through 3.15. They
include PEP 561 type information for the synchronous API, the asynchronous API,
and the native extension.

```python
from ontobase import OntoBase

model = {
    "format_version": 1,
    "epoch": 1,
    "tbox": {"predicates": {"1": {"name": "type", "datatype": "node"},
                            "2": {"name": "links", "datatype": "node"}}},
    "rbox": {"transitive": [2]},
    "abox": {"type_predicate": 1},
    "cbox": {}, "anchors": [], "actions": [],
}
with OntoBase.open("demo.ontodb") as db:
    base = db.define_schema(model, expected_schema=0)
    commit = db.write([{
        "op": "insert", "fact_id": "0300010000000001",
        "subject": "0200010000000001", "predicate": "00000002",
        "object": {"node": "0200010000000002"}, "valid_start_ns": "0",
    }], expected_head=base)
    db.wait_entailed(commit)
    snapshot = db.snapshot(commit=commit, valid_at=0)
    print(snapshot.query("gql", "MATCH (a)-[e:links]->(b) RETURN b"))
```

Use `snapshot(..., valid_at=None)` for authorized history. A decision requires a
specific instant. The decision object holds the evidence used by `ground`,
`expand`, `simulate`, and `invoke`; `invoke` requires an idempotency key. Only a
trusted application that established an independent event may use the local
`db.independent_host_event()` operator capability in `decision(host_event=...)`. External evidence read afterward still
requires approval for automatic actions. The loopback HTTP and stdio servers bind
their caller at deployment and accept no trust override from a tool request.

```python
from ontobase import AsyncOntoBase

async def inspect(path, commit):
    async with AsyncOntoBase.open(path) as db:
        snap = await db.snapshot(commit=commit, valid_at=0)
        return await snap.query("gql", "MATCH (a)-[e:links]->(b) RETURN b")
```

Read failures raise `OntoBaseError` with `code` and `details`. A rejected SHACL write
raises `ShapeViolation` with structured `violations`. A durable source write whose
entailment failed returns `SourceCommitted` with the source epoch. Reopen and wait
for that epoch before retrying a dependent read. Closing the database drains
in-flight operations and releases the local storage handle.

The [installed-wheel test](https://github.com/MoSurge/OntoBase/blob/develop/crates/ontobase-python/tests/wheel_contract.py) exercises both APIs, a
registered Wasm action, a SHACL failure, evidence-based approval, simulation and
durable receipt replay. Run it from an installed wheel with `python -I`.

## Snapshot-bound extraction

Both synchronous and asynchronous snapshots expose `grammar(class_id, dialect)`
and `extract(class_id=..., passage=..., body_fact=..., document=..., query=...,
idempotency_key=...)`. Use a point snapshot for a write. Pass the original JSON
text in `document` to preserve duplicate-field diagnostics. With an asynchronous
snapshot, await both methods. If cancellation races with commit admission the
SDK returns the durable outcome. The [CLI extraction guide](https://github.com/MoSurge/OntoBase/blob/develop/crates/ontobase-cli-sdk/README.md#extracting-facts-from-a-passage)
describes the source witness and schema bindings.
