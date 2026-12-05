"""In-process SDK. The native runtime owns snapshots, authorization and effects."""
import asyncio
from contextlib import contextmanager
import json
import threading

from . import _native


class OntoBaseError(Exception):
    def __init__(self, details):
        self.details = details
        self.code = details["code"]
        super().__init__(details.get("message", self.code))


class ShapeViolation(OntoBaseError):
    @property
    def violations(self):
        return self.details["violations"]

def _native_error(error):
    try:
        details = json.loads(str(error))
    except ValueError:
        details = None
    if not isinstance(details, dict) or "code" not in details:
        details = {"code": "BackendError", "message": str(error)}
    return OntoBaseError(details)


class OntoBase:
    @classmethod
    def open(cls, path, *, tenant=1, branch="main", principal="operator", namespace="default"):
        try:
            return cls(_native.Database(path, tenant, branch, principal, namespace))
        except RuntimeError as error:
            raise _native_error(error) from error

    def __init__(self, native):
        self._native = native
        self._default = native.external_origin()
        self._condition = threading.Condition()
        self._running = set()
        self._closing = self._closed = False

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    @contextmanager
    def _admit(self, token):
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

    def close(self):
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

    def _execute(self, operation, arguments, origin=None, cancel=None):
        cancel = cancel or _native.Cancellation()
        with self._admit(cancel):
            try:
                message = json.dumps({"op": operation, **arguments}, allow_nan=False, separators=(",", ":"))
                result = json.loads(self._native.execute(message, origin or self._default, cancel))
            except (TypeError, ValueError) as error:
                raise OntoBaseError({"code": "InvalidInput", "message": str(error)}) from error
        if "error" in result:
            details = result["error"]
            cls = ShapeViolation if details["code"] == "SHACLViolation" else OntoBaseError
            raise cls(details)
        return result["result"]

    def define_schema(self, model, *, expected_schema=0):
        return self._execute("define_schema", dict(model=model, expected_schema=expected_schema))

    def install_module(self, wasm):
        """Register a trusted deployment module by digest; guest code has no host imports."""
        with self._admit(_native.Cancellation()):
            try:
                return self._native.install(wasm)
            except (RuntimeError, ValueError) as error:
                raise _native_error(error) from error

    def independent_host_event(self):
        """Attest a new operator event. Keep this capability in the trusted application."""
        with self._admit(_native.Cancellation()):
            try:
                return self._native.independent_host_event()
            except RuntimeError as error:
                raise _native_error(error) from error

    def write(self, changes, *, expected_head=None):
        return self._execute("write", dict(changes=changes, expected_head=expected_head))

    def wait_entailed(self, commit, *, timeout_ms=30_000):
        return self._execute("wait", dict(commit=commit, timeout_ms=timeout_ms))

    def snapshot(self, *, commit=None, valid_at=None):
        epoch = self._execute("snapshot", dict(commit=commit, valid_at=valid_at))
        return Snapshot(self, epoch, valid_at)


class Snapshot:
    def _archive_commit(self):
        if self.valid_at is not None:
            raise OntoBaseError({"code": "InvalidInput", "message": "archive operations require an all-history snapshot"})
        return self.commit

    def lake_files(self, directory):
        """Copy this published authorization domain's standard table files."""
        return self._db._execute("lake_files", {"commit": self._archive_commit(), "directory": str(directory)})

    def memory(self, operation):
        return self._db._execute("memory", dict(**self._scope(), operation=operation))

    def bind_stream(self, directory, config):
        return self._db._execute("bind_stream", dict(**self._scope(), directory=str(directory), config=config))

    def export_lake(self):
        return self._db._execute("archive", {"commit": self._archive_commit(), "operation": {"op": "export_lake"}})

    def inspect_lake(self):
        return self._db._execute("archive", {"commit": self._archive_commit(), "operation": {"op": "inspect_lake"}})

    def export_bundle(self, directory):
        return self._db._execute("export_bundle", {"commit": self._archive_commit(), "directory": str(directory)})

    def import_bundle(self, directory, *, key):
        return self._db._execute("import_bundle", {"commit": self._archive_commit(), "directory": str(directory), "key": key})

    def extract(self, *, class_id, passage, body_fact, document, query, idempotency_key, vector=None):
        """Submit raw candidate JSON so the host can reject duplicate object keys."""
        input_data = {"class": class_id, "passage": passage, "body_fact": body_fact,
                      "document": document, "query": query, "idempotency_key": idempotency_key, "vector": vector}
        return self._db._execute("extract", {**self._scope(), "input": input_data})

    def grammar(self, class_id, dialect="llguidance"):
        return self._db._execute("grammar", {**self._scope(), "class": class_id, "dialect": dialect})

    def __init__(self, db, commit, valid_at):
        self._db, self.commit, self.valid_at = db, commit, valid_at

    def _scope(self):
        return {"commit": self.commit, "valid_at": self.valid_at}

    def query(self, dialect, text, params=None):
        return self._db._execute("query", dict(**self._scope(), dialect=dialect, text=text, params=params or {}))

    def explain(self, subject, predicate, object, *, top_k=8):
        return self._db._execute("explain", dict(**self._scope(), subject=subject, predicate=predicate, object=object, top_k=top_k))

    def decision(self, *, host_event=None):
        """Bind a decision to external input or an independently issued host capability."""
        origin = self._db._default if host_event is None else host_event
        handle = self._db._execute("decision", self._scope(), origin)
        return Decision(self._db, origin, handle)


class Decision:
    def __init__(self, db, origin, handle):
        self._db, self._origin, self._handle = db, origin, handle

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def close(self):
        if self._handle is not None:
            self._db._execute("close_decision", {"context_id": self._handle}, self._origin)
            self._handle = None

    def _args(self, name, args):
        if self._handle is None:
            raise OntoBaseError({"code": "Closed", "message": "decision is closed"})
        return {"name": name, "arguments": {**args, "context_id": self._handle}}

    def _call(self, name, args):
        return self._db._execute("tool", self._args(name, args), self._origin)

    def ground(self, query, *, top_k=10, concepts=None):
        return self._call("onto_ground_entities", dict(query=query, top_k=top_k, concepts=concepts or []))

    def expand(self, seeds, root, budget_tokens, *, include_proofs=False):
        return self._call("onto_expand_context", dict(seeds=seeds, root=root, budget_tokens=budget_tokens, include_proofs=include_proofs))

    def simulate(self, goal, delta):
        return self._call("onto_simulate_hypothesis", dict(goal=goal, delta=delta))

    def invoke(self, action, focus, args, idempotency_key, *, approval_ticket=False):
        request = dict(action=action, focus=focus, args=args, idempotency_key=idempotency_key)
        if approval_ticket:
            request["approval_ticket"] = True
        return self._call("onto_invoke_action", request)


async def _run(db, op, args, origin=None, *, write=False):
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
    def open(cls, path, **options):
        return cls(path, options)

    def __init__(self, path, options):
        self._path, self._options = path, options
        self._db = None
        self._lock = asyncio.Lock()
        self._closed = False

    def __await__(self):
        return self.__aenter__().__await__()

    async def __aenter__(self):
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

    async def __aexit__(self, *_):
        await self.close()

    async def close(self):
        async with self._lock:
            self._closed = True
            if self._db is not None:
                await asyncio.to_thread(self._db.close)

    async def define_schema(self, model, *, expected_schema=0):
        return await _run(self._db, "define_schema", dict(model=model, expected_schema=expected_schema), write=True)

    async def install_module(self, wasm):
        # Once filesystem installation starts, it completes atomically. Report the
        # digest even if the coroutine is cancelled while the worker publishes it.
        worker = asyncio.create_task(asyncio.to_thread(self._db.install_module, wasm))
        try:
            return await asyncio.shield(worker)
        except asyncio.CancelledError:
            return await asyncio.shield(worker)

    def independent_host_event(self):
        return self._db.independent_host_event()

    async def write(self, changes, *, expected_head=None):
        return await _run(self._db, "write", dict(changes=changes, expected_head=expected_head), write=True)

    async def wait_entailed(self, commit, *, timeout_ms=30_000):
        return await _run(self._db, "wait", dict(commit=commit, timeout_ms=timeout_ms))

    async def snapshot(self, *, commit=None, valid_at=None):
        epoch = await _run(self._db, "snapshot", dict(commit=commit, valid_at=valid_at))
        return AsyncSnapshot(self._db, epoch, valid_at)


class AsyncSnapshot(Snapshot):
    async def lake_files(self, directory):
        return await _run(self._db, "lake_files", {"commit": self._archive_commit(), "directory": str(directory)}, write=True)

    async def memory(self, operation):
        return await _run(self._db, "memory", dict(**self._scope(), operation=operation), write=True)

    async def bind_stream(self, directory, config):
        return await _run(self._db, "bind_stream", dict(**self._scope(), directory=str(directory), config=config), write=True)

    async def export_lake(self):
        return await _run(self._db, "archive", {"commit": self._archive_commit(), "operation": {"op": "export_lake"}}, write=True)

    async def inspect_lake(self):
        return await _run(self._db, "archive", {"commit": self._archive_commit(), "operation": {"op": "inspect_lake"}})

    async def export_bundle(self, directory):
        return await _run(self._db, "export_bundle", {"commit": self._archive_commit(), "directory": str(directory)}, write=True)

    async def import_bundle(self, directory, *, key):
        return await _run(self._db, "import_bundle", {"commit": self._archive_commit(), "directory": str(directory), "key": key}, write=True)

    async def extract(self, *, class_id, passage, body_fact, document, query, idempotency_key, vector=None):
        input_data = {"class": class_id, "passage": passage, "body_fact": body_fact,
                      "document": document, "query": query, "idempotency_key": idempotency_key, "vector": vector}
        return await _run(self._db, "extract", {**self._scope(), "input": input_data}, write=True)

    async def grammar(self, class_id, dialect="llguidance"):
        return await _run(self._db, "grammar", {**self._scope(), "class": class_id, "dialect": dialect})

    async def query(self, dialect, text, params=None):
        return await _run(self._db, "query", dict(**self._scope(), dialect=dialect, text=text, params=params or {}))

    async def explain(self, subject, predicate, object, *, top_k=8):
        return await _run(self._db, "explain", dict(**self._scope(), subject=subject, predicate=predicate, object=object, top_k=top_k))

    async def decision(self, *, host_event=None):
        origin = self._db._default if host_event is None else host_event
        handle = await _run(self._db, "decision", self._scope(), origin)
        return AsyncDecision(self._db, origin, handle)


class AsyncDecision(Decision):
    async def __aenter__(self):
        return self

    async def __aexit__(self, *_):
        await self.close()

    async def close(self):
        if self._handle is not None:
            await _run(self._db, "close_decision", {"context_id": self._handle}, self._origin)
            self._handle = None

    async def _call(self, name, args):
        return await _run(self._db, "tool", self._args(name, args), self._origin, write=name=="onto_invoke_action")
