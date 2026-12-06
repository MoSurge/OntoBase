"""Probe two actual local transports and their initialize-based stdio adapter."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _shared import WASM, display, ensure_assertions, scenario
from bridge import Http, NATIVE, encode, read_frame

HERE = Path(__file__).resolve().parent


@contextmanager
def pipe(argv, env=None):
    with subprocess.Popen(argv, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def exchange(req):
            proc.stdin.write(encode(req)+b"\n")
            proc.stdin.flush()
            if "id" in req:
                return read_frame(proc.stdout)
        try:
            yield exchange
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def native_call(send, method, params):
    meta = {"io.modelcontextprotocol/protocolVersion": NATIVE,
            "io.modelcontextprotocol/clientCapabilities": {}}
    return send({"jsonrpc":"2.0","id":1,"method":method,"params":{**params,"_meta":meta}})["result"]


def client_command(*flags):
    data = subprocess.check_output([sys.executable, str(HERE / "configure.py"), *flags], text=True)
    config = json.loads(data)["mcpServers"]["ontobase"]
    return [config["command"], *config["args"]]


def exercise(send, epoch):
    i = 0
    def call(method, params=None):
        nonlocal i
        i += 1
        reply = send({"jsonrpc":"2.0","id":i,"method":method,"params":params or {}})
        assert reply["id"] == i and "error" not in reply, reply
        return reply["result"]

    initialized = call("initialize", {"protocolVersion":"2025-11-25",
                         "clientInfo":{"name":"smoke","version":"1"},"capabilities":{}})
    assert initialized["protocolVersion"] == "2025-11-25" and initialized["serverInfo"]["name"] == "OntoBase"
    send({"jsonrpc":"2.0","method":"notifications/initialized"})
    tools = {item["name"] for item in call("tools/list")["tools"]}
    assert tools == {"onto_ground_entities","onto_expand_context","onto_simulate_hypothesis","onto_invoke_action"}
    template, = call("resources/templates/list")["resourceTemplates"]
    uri = template["uriTemplate"].format(branch_b64="bWFpbg",commit=epoch,valid_at_ns=10,
                                          class_id=scenario.RECORD,dialect="llguidance")
    grammar, = call("resources/read", {"uri":uri})["contents"]
    assert "%llguidance" in grammar["text"]
    def tool(name, **args):
        result = call("tools/call", {"name":name,"arguments":args})
        assert not result.get("isError"), result
        assert json.loads(result["content"][0]["text"]) == result["structuredContent"]
        return result["structuredContent"]
    hits = tool("onto_ground_entities",scope={"branch":"main","commit":str(epoch),"valid_at_ns":"10"},
                query={"text":"Archived"},top_k=4)
    assert hits["hits"][0]["entity"] == scenario.A
    ctx = {"context_id":hits["context_id"]}
    context = tool("onto_expand_context", **ctx, root=scenario.A,seeds=[{"id":scenario.A,"weight":1}],
                   budget_tokens=8192,include_proofs=True)
    assert 0 < context["tokens"] <= 8192 and scenario.PASSAGE in context["context_ndjson"]
    preview = tool("onto_simulate_hypothesis", **ctx,goal={"subject":scenario.A,"predicate":scenario.LINK},
                   delta=[{"op":"retract","triple":{"subject":scenario.A,"predicate":scenario.LINK,
                          "object":{"node":scenario.B}},"fact_id":scenario.identifier(3,10),"valid_start_ns":"0"}])
    assert preview["removed"]
    result = tool("onto_invoke_action",**ctx,action="review",focus=scenario.A,args={},idempotency_key="bridge")
    assert result == {"status":"hitl_approval_required"}
    return {"handshake":initialized["protocolVersion"], "tools":sorted(tools),"grammar":"llguidance",
            "tokens":context["tokens"], "action":result["status"]}


def run(cli, root):
    epoch, _ = scenario.prepare(root, WASM)
    args = [cli,"--db",str(root),"--tenant","7","serve"]
    accepted = {"io.ontobase/memory-v1","io.ontobase/archive-v1"}
    with pipe(args) as native:
        assert not accepted.intersection(native_call(native,"server/discover",{})["capabilities"]["experimental"])
    with pipe([*args,"--archives","--memory"]) as native:
        assert accepted <= native_call(native,"server/discover",{})["capabilities"]["experimental"].keys()
    with pipe(client_command("--cli",cli,"--db",str(root),"--tenant","7")) as send:
        stdio = exercise(send,epoch)
    env = {**os.environ,"ONTOBASE_MCP_TOKEN":secrets.token_urlsafe(32)}
    with subprocess.Popen([*args,"--listen","127.0.0.1:0","--archives","--memory"],
                          stderr=subprocess.PIPE,text=True,env=env) as serve:
        try:
            prefix = "OntoBase MCP listening on "
            address = serve.stderr.readline().strip()
            assert address.startswith(prefix), address
            url = f"http://{address[len(prefix):]}/mcp"
            try:
                native_call(Http(url,"wrong-token"),"server/discover",{})
            except ConnectionError as error:
                assert "401" in str(error)
            else:
                raise AssertionError("bad bearer accepted")
            assert accepted <= native_call(Http(url,env["ONTOBASE_MCP_TOKEN"]),"server/discover",{})["capabilities"]["experimental"].keys()
            with pipe(client_command("--url",url),env) as send:
                http = exercise(send,epoch)
        finally:
            serve.terminate()
            serve.wait(timeout=8)
    assert stdio == http
    return {"stdio":stdio,"loopback_http":http,"discovery_scoped":True,"bad_bearer":401,
            "rendered_client_configs_executed":2,
            "gui_clients":"unmeasured; stdio adapter exercised by real subprocess clients"}


if __name__ == "__main__":
    ensure_assertions()
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--offline",action="store_true")
    mode.add_argument("--seed-db",type=Path,help="create a persistent example database for a real client")
    parser.add_argument("--cli",default="ontobase")
    opts = parser.parse_args()
    if opts.seed_db:
        opts.seed_db.mkdir(parents=True,exist_ok=False)
        commit,_ = scenario.prepare(opts.seed_db,WASM)
        display({"tenant":7,"branch":"main","commit":commit,"valid_at_ns":"10","database":str(opts.seed_db.resolve())})
    else:
        with TemporaryDirectory() as tmp:
            display(run(opts.cli,Path(tmp)/"db"))
