"""Expose OntoBase tools/resources to initialize-based MCP stdio clients."""
import argparse
import contextlib
import http.client
import ipaddress
import json
import os
import subprocess
import sys
from urllib.parse import urlsplit

NATIVE = "2026-07-28"
VERSIONS = ("2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05")
LIMIT = 8 << 20
METHODS = {"tools/list", "tools/call", "resources/list", "resources/templates/list", "resources/read"}


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode("utf-8")


def read_frame(stream):
    data = stream.readline(LIMIT + 1)
    if len(data) > LIMIT:
        raise ValueError("message exceeds frame budget")
    return json.loads(data) if data else None


class Http:
    def __init__(self, url, token):
        addr = urlsplit(url)
        if (addr.scheme != "http" or addr.path != "/mcp" or addr.query or addr.fragment or
                addr.username is not None or addr.password is not None or
                not ipaddress.ip_address(addr.hostname).is_loopback):
            raise ValueError("expected http://<numeric loopback>:PORT/mcp")
        if not token:
            raise ValueError("set ONTOBASE_MCP_TOKEN in the bridge environment")
        self.host, self.port, self.token = addr.hostname, addr.port, token

    def __call__(self, request):
        headers = {"Authorization": "Bearer " + self.token, "Content-Type": "application/json",
                   "Accept": "application/json, text/event-stream",
                   "Mcp-Protocol-Version": NATIVE, "Mcp-Method": request["method"]}
        if request["method"] == "tools/call":
            headers["Mcp-Name"] = request["params"]["name"]
        with contextlib.closing(http.client.HTTPConnection(self.host, self.port, timeout=30)) as client:
            client.request("POST", "/mcp", body=encode(request), headers=headers)
            response = client.getresponse()
            if response.status != 200:
                raise ConnectionError(f"OntoBase returned HTTP {response.status}")
            body = response.read(LIMIT + 1)
            if len(body) > LIMIT:
                raise ValueError("upstream reply exceeds frame budget")
            if response.headers.get_content_type() == "text/event-stream":
                # Native action calls deliver exactly one complete message event.
                events = body.decode("utf-8").replace("\r\n", "\n").strip().split("\n\n")
                if len(events) != 1 or "event: message" not in events[0].splitlines():
                    raise ValueError("expected one message event")
                body = "\n".join(s[5:].lstrip(" ") for s in events[0].splitlines()
                                 if s.startswith("data:"))
            return json.loads(body)


@contextlib.contextmanager
def transport(options):
    if options.url:
        yield Http(options.url, os.environ.get("ONTOBASE_MCP_TOKEN"))
        return
    command = [options.cli, "--db", options.db, "--tenant", str(options.tenant), "serve"]
    for enabled, flag in [(options.memory, "--memory"), (options.archives, "--archives")]:
        if enabled:
            command.append(flag)
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def call(request):
            proc.stdin.write(encode(request) + b"\n")
            proc.stdin.flush()
            return read_frame(proc.stdout)
        try:
            yield call
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


class Adapter:
    def __init__(self, call):
        self.call = call
        self.initialized = False

    def request(self, request):
        if not isinstance(request, dict) or request.get("jsonrpc") != "2.0":
            return failure(None, -32600, "expected JSON-RPC 2.0 request")
        method, ident = request.get("method"), request.get("id")
        if "id" not in request:
            return None
        params = request.get("params", {})
        if not isinstance(params, dict):
            return failure(ident, -32602, "expected object params")
        if method == "ping":
            return {"jsonrpc": "2.0", "id": ident, "result": {}}
        if method == "initialize":
            if self.initialized or not isinstance(params.get("protocolVersion"), str):
                return failure(ident, -32602, "invalid initialize")
            selected = params["protocolVersion"] if params["protocolVersion"] in VERSIONS else VERSIONS[0]
            wire, args = "server/discover", {}
        elif not self.initialized:
            return failure(ident, -32002, "initialize first")
        elif method in METHODS:
            # Routing metadata is always produced by this adapter.
            wire, args = method, {k: v for k, v in params.items() if k != "_meta"}
        else:
            return failure(ident, -32601, "unsupported adapter method")
        args["_meta"] = {"io.modelcontextprotocol/protocolVersion": NATIVE,
                         "io.modelcontextprotocol/clientInfo": {"name": "ontobase-example", "version": "1"},
                         "io.modelcontextprotocol/clientCapabilities": {}}
        response = self.call({"jsonrpc": "2.0", "id": ident, "method": wire, "params": args})
        if not isinstance(response, dict) or response.get("id") != ident or response.get("jsonrpc") != "2.0":
            raise ValueError("invalid upstream response")
        if "error" in response:
            return response
        result = response["result"]
        if method == "initialize":
            if NATIVE not in result["supportedVersions"]:
                raise ValueError("unsupported OntoBase server version")
            self.initialized = True
            result = {"protocolVersion": selected, "serverInfo": result["_meta"]["io.modelcontextprotocol/serverInfo"],
                      "capabilities": {k:v for k,v in result["capabilities"].items() if k in ("resources","tools")},
                      "instructions": "Use the same context_id for related tools. Approval is handled by the host."}
        else:
            result = {k:v for k,v in result.items() if k not in ("resultType", "_meta")}
            if method == "tools/call" and "structuredContent" in result and not result.get("content"):
                result["content"] = [{"type":"text","text":json.dumps(result["structuredContent"],ensure_ascii=False)}]
        return {"jsonrpc": "2.0", "id": ident, "result": result}


def failure(ident, code, message):
    return {"jsonrpc": "2.0", "id": ident, "error": {"code": code, "message": message}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    dest = parser.add_mutually_exclusive_group(required=True)
    dest.add_argument("--db", help="start a local OntoBase stdio server")
    dest.add_argument("--url", help="existing loopback Streamable HTTP endpoint")
    parser.add_argument("--cli", default="ontobase")
    parser.add_argument("--tenant", type=int, default=1)
    parser.add_argument("--memory", action="store_true")
    parser.add_argument("--archives", action="store_true")
    options = parser.parse_args()
    with transport(options) as call:
        adapter = Adapter(call)
        while True:
            request = None
            try:
                request = read_frame(sys.stdin.buffer)
                if request is None:
                    break
                result = adapter.request(request)
            except (ValueError, KeyError, OSError, TypeError, http.client.HTTPException):
                result = failure(request.get("id") if isinstance(request, dict) else None,
                                 -32603, "invalid message or upstream unavailable")
            if result is not None:
                sys.stdout.buffer.write(encode(result) + b"\n")
                sys.stdout.buffer.flush()


if __name__ == "__main__":
    main()
