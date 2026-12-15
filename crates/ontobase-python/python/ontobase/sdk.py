"""In-process SDK. The native runtime owns snapshots, authorization and effects."""
from __future__ import annotations

import asyncio
from collections.abc import Coroutine, Generator, Iterator, Sequence
from contextlib import contextmanager
import json
from os import PathLike
import threading
from typing import Any, Generic, Literal, Self, TypedDict, TypeVar, Unpack, cast

from . import _native


# Property values, diagnostics and tool payloads depend on the caller's ontology.
_JsonObject = dict[str, Any]
_Path = str | PathLike[str]
ConsistencyView = Literal["global", "authorized_domain"]
_WireBytes = bytes | bytearray | list[int]
_Result = TypeVar("_Result")
_Explanation = TypeVar("_Explanation")
_Closed = TypeVar("_Closed")
_Decision = TypeVar("_Decision")


# These tags mirror the return types of binding::Request in the native engine.
_Payload = TypeVar("_Payload")


class _Operation(str, Generic[_Payload]):
    pass


_WRITE = _Operation[int]("write")
_DEFINE_SCHEMA = _Operation[int]("define_schema")
_SNAPSHOT = _Operation[int]("snapshot")
_WAIT = _Operation[int]("wait")
_LAKE_FILES = _Operation[_JsonObject]("lake_files")
_MEMORY = _Operation[_JsonObject]("memory")
_BIND_STREAM = _Operation[_JsonObject]("bind_stream")
_ARCHIVE = _Operation[_JsonObject]("archive")
_EXPORT_BUNDLE = _Operation[_JsonObject]("export_bundle")
_IMPORT_BUNDLE = _Operation[_JsonObject]("import_bundle")
_EXTRACT = _Operation[_JsonObject]("extract")
_GRAMMAR = _Operation[_JsonObject]("grammar")
_QUERY = _Operation[_JsonObject]("query")
_QUERY_VIEW = _Operation[_JsonObject]("query_view")
_IMPORT_RDF = _Operation[_JsonObject]("import_rdf")
_EXPORT_RDF = _Operation[_JsonObject]("export_rdf")
_SPARQL = _Operation[_JsonObject]("sparql")
_EXPLAIN = _Operation[_JsonObject | None]("explain")
_TOOL = _Operation[_JsonObject]("tool")
_DECISION = _Operation[str]("decision")
_CLOSE_DECISION = _Operation[None]("close_decision")


class _OpenOptions(TypedDict, total=False):
    tenant: int
    branch: str
    principal: str
    namespace: str


class OntoBaseError(Exception):
    def __init__(self, details: _JsonObject) -> None:
        self.details = details
        self.code: str = details["code"]
        super().__init__(details.get("message", self.code))


class ShapeViolation(OntoBaseError):
    @property
    def violations(self) -> list[_JsonObject]:
        return cast(list[_JsonObject], self.details["violations"])


def _native_error(error: Exception) -> OntoBaseError:
    try:
        details = json.loads(str(error))
    except ValueError:
        details = None
    if not isinstance(details, dict) or "code" not in details:
        details = {"code": "BackendError", "message": str(error)}
    return OntoBaseError(details)


class OntoBase:
    @classmethod
    def open(
        cls,
        path: _Path,
        *,
        tenant: int = 1,
        branch: str = "main",
        principal: str = "operator",
        namespace: str = "default",
    ) -> Self:
        try:
            return cls(_native.Database(path, tenant, branch, principal, namespace))
        except RuntimeError as error:
            raise _native_error(error) from error

    def __init__(self, native: _native.Database) -> None:
        self._native = native
        self._default = native.external_origin()
        self._condition = threading.Condition()
        self._running: set[_native.Cancellation] = set()
        self._closing = self._closed = False

    def enable_view_cache(self) -> None:
        """Opt in for the embedded namespace policy. Reopen to start uncached."""
        with self._admit(_native.Cancellation()):
            self._native.enable_view_cache()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    @contextmanager
    def _admit(self, token: _native.Cancellation) -> Iterator[None]:
        with self._condition:
            if self._closing:
                raise OntoBaseError({"code": "Closed", "message": "OntoBase is closed"})
            self._running.add(token)
        try:
            yield
        finally:
            with self._condition:
                self._running.discard(token)
                self._condition.notify_all()

    def close(self) -> None:
        with self._condition:
            if self._closing:
                self._condition.wait_for(lambda: self._closed)
                return
            self._closing = True
            for token in self._running:
                token.cancel()
            self._condition.wait_for(lambda: not self._running)
        try:
            self._native.close()
        finally:
            with self._condition:
                self._closed = True
                self._condition.notify_all()

    def _execute(
        self,
        operation: _Operation[_Payload],
        arguments: _JsonObject,
        origin: _native.Origin | None = None,
        cancel: _native.Cancellation | None = None,
    ) -> _Payload:
        cancel = cancel or _native.Cancellation()
        with self._admit(cancel):
            try:
                args = {"op": operation, **arguments}
                if operation in (_IMPORT_RDF, _EXPORT_RDF, _SPARQL, _QUERY_VIEW):
                    commit, valid_at = args.pop("commit"), args.pop("valid_at")
                    document = args.pop("document", b"")
                    message = json.dumps(args, allow_nan=False, separators=(",", ":"))
                    result = json.loads(self._native.w3c(commit, valid_at, message, document, cancel))
                else:
                    message = json.dumps(args, allow_nan=False, separators=(",", ":"))
                    result = json.loads(self._native.execute(message, origin or self._default, cancel))
            except (TypeError, ValueError) as error:
                raise OntoBaseError({"code": "InvalidInput", "message": str(error)}) from error
        if "error" in result:
            details = result["error"]
            cls = ShapeViolation if details["code"] == "SHACLViolation" else OntoBaseError
            raise cls(details)
        return cast(_Payload, result["result"])

    def define_schema(self, model: _JsonObject, *, expected_schema: int = 0) -> int:
        return self._execute(_DEFINE_SCHEMA, dict(model=model, expected_schema=expected_schema))

    def install_module(self, wasm: _WireBytes) -> str:
        """Register a trusted deployment module by digest; guest code has no host imports."""
        with self._admit(_native.Cancellation()):
            try:
                return self._native.install(wasm)
            except (RuntimeError, ValueError) as error:
                raise _native_error(error) from error

    def independent_host_event(self) -> _native.Origin:
        """Attest a new operator event. Keep this capability in the trusted application."""
        with self._admit(_native.Cancellation()):
            try:
                return self._native.independent_host_event()
            except RuntimeError as error:
                raise _native_error(error) from error

    def write(self, changes: Sequence[_JsonObject], *, expected_head: int | None = None) -> int:
        return self._execute(_WRITE, dict(changes=changes, expected_head=expected_head))

    def wait_entailed(self, commit: int, *, timeout_ms: int = 30_000) -> int:
        return self._execute(_WAIT, dict(commit=commit, timeout_ms=timeout_ms))

    def snapshot(
        self,
        *,
        commit: int | None = None,
        valid_at: int | None = None,
    ) -> Snapshot[_JsonObject, _JsonObject | None, Decision[_JsonObject, None]]:
        epoch = self._execute(_SNAPSHOT, dict(commit=commit, valid_at=valid_at))
        return Snapshot(self, epoch, valid_at)


# Sync calls return decoded values and async calls return coroutines. Keep the
# existing subclass relationship while exposing the correct types to callers.
class Snapshot(Generic[_Result, _Explanation, _Decision]):
    def import_rdf(self, document: bytes, *, format: str, key: str, base: str | None = None) -> _Result:
        """Import one bounded, UTF-8 RDF document at this source commit."""
        return self._object(_IMPORT_RDF, {**self._scope(), "document": document, "format": format, "base": base, "key": key})

    def export_rdf(self, *, format: str, inferred: bool = False, consistency_view: ConsistencyView = "global") -> _Result:
        """Return the authorized UTF-8 document and its format."""
        return self._object(_EXPORT_RDF, {**self._scope(), "format": format, "inferred": inferred, "consistency_view": consistency_view})

    def sparql(self, source: str, *, consistency_view: ConsistencyView = "global") -> _Result:
        return self._object(_SPARQL, {**self._scope(), "source": source, "consistency_view": consistency_view})

    def _object(self, op: _Operation[_JsonObject], arguments: _JsonObject) -> _Result:
        return cast(_Result, self._db._execute(op, arguments))

    def _archive_commit(self) -> int:
        if self.valid_at is not None:
            raise OntoBaseError({"code": "InvalidInput", "message": "archive operations require an all-history snapshot"})
        return self.commit

    def lake_files(self, directory: _Path) -> _Result:
        """Copy this published authorization domain's standard table files."""
        return self._object(_LAKE_FILES, {"commit": self._archive_commit(), "directory": str(directory)})

    def memory(self, operation: _JsonObject) -> _Result:
        return self._object(_MEMORY, dict(**self._scope(), operation=operation))

    def bind_stream(self, directory: _Path, config: _JsonObject) -> _Result:
        return self._object(_BIND_STREAM, dict(**self._scope(), directory=str(directory), config=config))

    def export_lake(self) -> _Result:
        return self._object(_ARCHIVE, {"commit": self._archive_commit(), "operation": {"op": "export_lake"}})

    def inspect_lake(self) -> _Result:
        return self._object(_ARCHIVE, {"commit": self._archive_commit(), "operation": {"op": "inspect_lake"}})

    def export_bundle(self, directory: _Path) -> _Result:
        return self._object(_EXPORT_BUNDLE, {"commit": self._archive_commit(), "directory": str(directory)})

    def import_bundle(self, directory: _Path, *, key: str) -> _Result:
        return self._object(_IMPORT_BUNDLE, {"commit": self._archive_commit(), "directory": str(directory), "key": key})

    def extract(
        self,
        *,
        class_id: str,
        passage: str,
        body_fact: str,
        document: str,
        query: str,
        idempotency_key: str,
        vector: Sequence[float] | None = None,
    ) -> _Result:
        """Submit raw candidate JSON so the host can reject duplicate object keys."""
        input_data = {"class": class_id, "passage": passage, "body_fact": body_fact,
                      "document": document, "query": query, "idempotency_key": idempotency_key, "vector": vector}
        return self._object(_EXTRACT, {**self._scope(), "input": input_data})

    def grammar(self, class_id: str, dialect: str = "llguidance") -> _Result:
        return self._object(_GRAMMAR, {**self._scope(), "class": class_id, "dialect": dialect})

    def __init__(self, db: OntoBase, commit: int, valid_at: int | None) -> None:
        self._db, self.commit, self.valid_at = db, commit, valid_at

    def _scope(self) -> dict[str, int | None]:
        return {"commit": self.commit, "valid_at": self.valid_at}

    def query(self, dialect: str, text: str, params: _JsonObject | None = None, *, consistency_view: ConsistencyView = "global") -> _Result:
        args = dict(**self._scope(), dialect=dialect, text=text, params=params or {})
        if consistency_view == "global":
            return self._object(_QUERY, args)
        return self._object(_QUERY_VIEW, {**args, "consistency_view": consistency_view})

    def explain(self, subject: str, predicate: str, object: _JsonObject, *, top_k: int = 8) -> _Explanation:
        args = dict(**self._scope(), subject=subject, predicate=predicate, object=object, top_k=top_k)
        return cast(_Explanation, self._db._execute(_EXPLAIN, args))

    def decision(self, *, host_event: _native.Origin | None = None) -> _Decision:
        """Bind a decision to external input or an independently issued host capability."""
        origin = self._db._default if host_event is None else host_event
        handle = self._db._execute(_DECISION, self._scope(), origin)
        return cast(_Decision, Decision[_JsonObject, None](self._db, origin, handle))


class Decision(Generic[_Result, _Closed]):
    def __init__(self, db: OntoBase, origin: _native.Origin, handle: str) -> None:
        self._db, self._origin = db, origin
        self._handle: str | None = handle

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def close(self) -> _Closed:
        if self._handle is not None:
            self._db._execute(_CLOSE_DECISION, {"context_id": self._handle}, self._origin)
            self._handle = None
        return cast(_Closed, None)

    def _args(self, name: str, args: _JsonObject) -> _JsonObject:
        if self._handle is None:
            raise OntoBaseError({"code": "Closed", "message": "decision is closed"})
        return {"name": name, "arguments": {**args, "context_id": self._handle}}

    def _call(self, name: str, args: _JsonObject) -> _Result:
        return cast(_Result, self._db._execute(_TOOL, self._args(name, args), self._origin))

    def ground(
        self,
        query: _JsonObject,
        *,
        top_k: int = 10,
        concepts: Sequence[str] | None = None,
    ) -> _Result:
        return self._call("onto_ground_entities", dict(query=query, top_k=top_k, concepts=concepts or []))

    def expand(
        self,
        seeds: Sequence[_JsonObject],
        root: str,
        budget_tokens: int,
        *,
        include_proofs: bool = False,
    ) -> _Result:
        return self._call("onto_expand_context", dict(seeds=seeds, root=root, budget_tokens=budget_tokens, include_proofs=include_proofs))

    def simulate(self, goal: _JsonObject, delta: Sequence[_JsonObject]) -> _Result:
        return self._call("onto_simulate_hypothesis", dict(goal=goal, delta=delta))

    def invoke(
        self,
        action: str,
        focus: str,
        args: _JsonObject,
        idempotency_key: str,
        *,
        approval_ticket: bool = False,
    ) -> _Result:
        request: _JsonObject = dict(action=action, focus=focus, args=args, idempotency_key=idempotency_key)
        if approval_ticket:
            request["approval_ticket"] = True
        return self._call("onto_invoke_action", request)


async def _run(
    db: OntoBase,
    op: _Operation[_Payload],
    args: _JsonObject,
    origin: _native.Origin | None = None,
    *,
    write: bool = False,
) -> _Payload:
    token = _native.Cancellation()
    worker = asyncio.create_task(asyncio.to_thread(db._execute, op, args, origin, token))
    try:
        return await asyncio.shield(worker)
    except asyncio.CancelledError:
        token.cancel()
        try:
            result = await asyncio.shield(worker)
        except OntoBaseError as error:
            if error.code != "Cancelled":
                raise
            raise asyncio.CancelledError() from error
        if write:
            # An admitted commit may win the race. Deliver its durable result.
            return result
        raise


class AsyncOntoBase:
    @classmethod
    def open(cls, path: _Path, **options: Unpack[_OpenOptions]) -> Self:
        return cls(path, options)

    def __init__(self, path: _Path, options: _OpenOptions) -> None:
        self._path, self._options = path, options
        self._db: OntoBase | None = None
        self._lock = asyncio.Lock()
        self._closed = False

    def __await__(self) -> Generator[Any, None, Self]:
        return self.__aenter__().__await__()

    async def __aenter__(self) -> Self:
        async with self._lock:
            if self._closed:
                raise OntoBaseError({"code": "Closed"})
            if self._db is None:
                opening = asyncio.create_task(asyncio.to_thread(OntoBase.open, self._path, **self._options))
                try:
                    self._db = await asyncio.shield(opening)
                except asyncio.CancelledError:
                    db = await opening
                    await asyncio.to_thread(db.close)
                    raise
            return self

    async def __aexit__(self, *_: object) -> None:
        await self.close()

    async def close(self) -> None:
        async with self._lock:
            self._closed = True
            if self._db is not None:
                await asyncio.to_thread(self._db.close)

    @property
    def _opened(self) -> OntoBase:
        if self._db is None:
            raise OntoBaseError({"code": "Closed", "message": "await the database before use"})
        return self._db

    async def define_schema(self, model: _JsonObject, *, expected_schema: int = 0) -> int:
        return await _run(self._opened, _DEFINE_SCHEMA, dict(model=model, expected_schema=expected_schema), write=True)

    async def install_module(self, wasm: _WireBytes) -> str:
        # Once filesystem installation starts, it completes atomically. Report the
        # digest even if the coroutine is cancelled while the worker publishes it.
        worker = asyncio.create_task(asyncio.to_thread(self._opened.install_module, wasm))
        try:
            return await asyncio.shield(worker)
        except asyncio.CancelledError:
            return await asyncio.shield(worker)

    def independent_host_event(self) -> _native.Origin:
        return self._opened.independent_host_event()

    async def write(self, changes: Sequence[_JsonObject], *, expected_head: int | None = None) -> int:
        return await _run(self._opened, _WRITE, dict(changes=changes, expected_head=expected_head), write=True)

    async def wait_entailed(self, commit: int, *, timeout_ms: int = 30_000) -> int:
        return await _run(self._opened, _WAIT, dict(commit=commit, timeout_ms=timeout_ms))

    async def snapshot(self, *, commit: int | None = None, valid_at: int | None = None) -> AsyncSnapshot:
        epoch = await _run(self._opened, _SNAPSHOT, dict(commit=commit, valid_at=valid_at))
        return AsyncSnapshot(self._opened, epoch, valid_at)


class AsyncSnapshot(Snapshot[
    Coroutine[Any, Any, _JsonObject],
    Coroutine[Any, Any, _JsonObject | None],
    Coroutine[Any, Any, "AsyncDecision"],
]):
    async def import_rdf(self, document: bytes, *, format: str, key: str, base: str | None = None) -> _JsonObject:
        return await _run(self._db, _IMPORT_RDF, {**self._scope(), "document": document, "format": format, "base": base, "key": key}, write=True)

    async def export_rdf(self, *, format: str, inferred: bool = False, consistency_view: ConsistencyView = "global") -> _JsonObject:
        return await _run(self._db, _EXPORT_RDF, {**self._scope(), "format": format, "inferred": inferred, "consistency_view": consistency_view})

    async def sparql(self, source: str, *, consistency_view: ConsistencyView = "global") -> _JsonObject:
        return await _run(self._db, _SPARQL, {**self._scope(), "source": source, "consistency_view": consistency_view})

    async def lake_files(self, directory: _Path) -> _JsonObject:
        return await _run(self._db, _LAKE_FILES, {"commit": self._archive_commit(), "directory": str(directory)}, write=True)

    async def memory(self, operation: _JsonObject) -> _JsonObject:
        return await _run(self._db, _MEMORY, dict(**self._scope(), operation=operation), write=True)

    async def bind_stream(self, directory: _Path, config: _JsonObject) -> _JsonObject:
        return await _run(self._db, _BIND_STREAM, dict(**self._scope(), directory=str(directory), config=config), write=True)

    async def export_lake(self) -> _JsonObject:
        return await _run(self._db, _ARCHIVE, {"commit": self._archive_commit(), "operation": {"op": "export_lake"}}, write=True)

    async def inspect_lake(self) -> _JsonObject:
        return await _run(self._db, _ARCHIVE, {"commit": self._archive_commit(), "operation": {"op": "inspect_lake"}})

    async def export_bundle(self, directory: _Path) -> _JsonObject:
        return await _run(self._db, _EXPORT_BUNDLE, {"commit": self._archive_commit(), "directory": str(directory)}, write=True)

    async def import_bundle(self, directory: _Path, *, key: str) -> _JsonObject:
        return await _run(self._db, _IMPORT_BUNDLE, {"commit": self._archive_commit(), "directory": str(directory), "key": key}, write=True)

    async def extract(
        self,
        *,
        class_id: str,
        passage: str,
        body_fact: str,
        document: str,
        query: str,
        idempotency_key: str,
        vector: Sequence[float] | None = None,
    ) -> _JsonObject:
        input_data = {"class": class_id, "passage": passage, "body_fact": body_fact,
                      "document": document, "query": query, "idempotency_key": idempotency_key, "vector": vector}
        return await _run(self._db, _EXTRACT, {**self._scope(), "input": input_data}, write=True)

    async def grammar(self, class_id: str, dialect: str = "llguidance") -> _JsonObject:
        return await _run(self._db, _GRAMMAR, {**self._scope(), "class": class_id, "dialect": dialect})

    async def query(self, dialect: str, text: str, params: _JsonObject | None = None, *, consistency_view: ConsistencyView = "global") -> _JsonObject:
        args = dict(**self._scope(), dialect=dialect, text=text, params=params or {})
        if consistency_view == "global":
            return await _run(self._db, _QUERY, args)
        return await _run(self._db, _QUERY_VIEW, {**args, "consistency_view": consistency_view})

    async def explain(
        self,
        subject: str,
        predicate: str,
        object: _JsonObject,
        *,
        top_k: int = 8,
    ) -> _JsonObject | None:
        return await _run(self._db, _EXPLAIN, dict(**self._scope(), subject=subject, predicate=predicate, object=object, top_k=top_k))

    async def decision(self, *, host_event: _native.Origin | None = None) -> AsyncDecision:
        origin = self._db._default if host_event is None else host_event
        handle = await _run(self._db, _DECISION, self._scope(), origin)
        return AsyncDecision(self._db, origin, handle)


class AsyncDecision(Decision[Coroutine[Any, Any, _JsonObject], Coroutine[Any, Any, None]]):
    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.close()

    async def close(self) -> None:
        if self._handle is not None:
            await _run(self._db, _CLOSE_DECISION, {"context_id": self._handle}, self._origin)
            self._handle = None

    async def _call(self, name: str, args: _JsonObject) -> _JsonObject:
        return await _run(self._db, _TOOL, self._args(name, args), self._origin, write=name=="onto_invoke_action")
