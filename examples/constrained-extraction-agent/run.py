"""Extract a grounded Paper and ask two separate trusted host questions."""
import argparse
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit

from ontobase import OntoBase, OntoBaseError

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from _shared import ROOT, display, ensure_assertions, phase1

PERSON = phase1.ident(2,7)
KNOWN = phase1.ident(2,90)
SOURCE = "Maintenance paper MANUAL-42, Sensors revised. Its peer identifier is "+PERSON
MODULE = ROOT/"crates/ontobase-kbox/tests/fixtures/echo.wasm"


def completion(endpoint, model, instruction, grammar):
    url = urlsplit(endpoint)
    if url.username or url.password or url.query or url.fragment:
        raise ValueError("provide a plain server base URL")
    if url.scheme == "http":
        if url.hostname != "localhost" and not ipaddress.ip_address(url.hostname).is_loopback:
            raise ValueError("use HTTPS or local HTTP")
        transport = http.client.HTTPConnection
    elif url.scheme == "https":
        transport = http.client.HTTPSConnection
    else:
        raise ValueError("expected HTTPS or loopback HTTP")
    body = {"model":model,"messages":[{"role":"user","content":instruction}],
            "temperature":0,"max_tokens":512,"grammar":grammar}
    headers = {"Content-Type":"application/json"}
    if key := os.environ.get("ONTOBASE_MODEL_KEY"):
        headers["Authorization"] = "Bearer "+key
    conn = transport(url.hostname,url.port,timeout=60)
    try:
        conn.request("POST",url.path.rstrip("/")+"/chat/completions",
                     body=json.dumps(body).encode(),headers=headers)
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(f"model endpoint rejected request (HTTP {response.status})")
        raw = response.read(1_048_577)
        if len(raw)>1_048_576:
            raise ValueError("model response budget exceeded")
        return json.loads(raw)["choices"][0]["message"]["content"]
    finally:
        conn.close()


def setup(db):
    schema = phase1.catalog()
    schema["actions"] = [{"name":"review","risk":"auto_commit","input_class":int(phase1.PAPER,16),
                          "preconditions":[],"module_digest":list(bytes.fromhex(db.install_module(MODULE.read_bytes())))}]
    epoch = db.define_schema(schema)
    changes = [phase1.fact(1,phase1.PASSAGE,1,{"node":phase1.PASSAGE_CLASS}),
               phase1.fact(2,phase1.PASSAGE,4,{"text":SOURCE},external=True,
                           field={"kind":"text","model_id":1,"body":SOURCE}),
               phase1.fact(3,PERSON,1,{"node":phase1.ident(1,3)}),
               phase1.fact(4,KNOWN,1,{"node":phase1.PAPER}),phase1.fact(5,KNOWN,2,{"text":"another"}),
               phase1.fact(6,KNOWN,5,{"text":"astronomy"},field={"kind":"text","model_id":1,"body":"astronomy"})]
    epoch = db.write(changes,expected_head=epoch)
    assert db.wait_entailed(epoch) == epoch
    return epoch


def extract(view, document, key, query=""):
    return view.extract(class_id=phase1.PAPER,passage=phase1.PASSAGE,body_fact=phase1.BODY_FACT,
                        document=document,query=query,idempotency_key=key)


def hidden_identity_control(path):
    outcomes = []
    hidden = phase1.ident(2, 987)
    for i, identity in enumerate(("matching", "distinct")):
        with OntoBase.open(path / str(i), tenant=7) as db:
            epoch = setup(db)
            protected = {"policy_tags": ["private"]}
            changes = [phase1.fact(90, hidden, 1, {"node": phase1.PAPER}, **protected),
                       phase1.fact(91, hidden, 2, {"text": identity}, **protected)]
            epoch = db.write(changes, expected_head=epoch)
            view = db.snapshot(commit=epoch, valid_at=10)
            result = extract(view, '{"identity":["matching"]}', "hidden-control")
            assert result["disposition"] == "created" and result["subject"] != hidden
            assert hidden not in json.dumps(result)
            outcomes.append(result)
    assert outcomes[0] == outcomes[1]


def run(path, opts):
    with OntoBase.open(path,tenant=7) as db:
        epoch = setup(db)
        view = db.snapshot(commit=epoch,valid_at=10)
        grammar = view.grammar(phase1.PAPER,"llguidance")["grammar"]
        assert grammar.startswith("%llguidance")
        if opts.offline:
            document = json.dumps({"identity":["MANUAL-42"],"peer":[PERSON],"title":["Sensors revised"]})
        else:
            sentinel = secrets.token_hex(8)
            probe = "%llguidance {}\nstart: "+json.dumps(sentinel)
            if completion(opts.endpoint,opts.model,"Always reply with the word orange.",probe) != sentinel:
                raise RuntimeError("endpoint did not honor the LLGuidance probe")
            document = completion(opts.endpoint,opts.model,"Extract identity, peer and title as arrays from: "+SOURCE,grammar)
        bad = ['{"identity":["bad"],"hallucinated":[7]}','{"identity":["a","b"]}',
               '{"identity":["bad"],"rank":["not an integer"]}','{"identity":["a"],"identity":["b"]}',
               '{"identity":["bad"],"rank":[9223372036854775808]}',
               '{"identity":["bad"],"title":["repeated","repeated"]}',
               json.dumps({"identity":["bad"],"peer":[KNOWN]})]
        for i,candidate in enumerate(bad):
            try:
                extract(view,candidate,f"bad-{i}")
            except OntoBaseError as error:
                assert error.code in {"InvalidInput","SHACLViolation","PermissionDenied"},error.details
            else:
                raise AssertionError(f"invalid candidate {i} was persisted")
    with OntoBase.open(path,tenant=7) as db:
        assert db.snapshot().commit == epoch
        view = db.snapshot(commit=epoch,valid_at=10)
        first = extract(view,document,"paper-1")
        assert first["disposition"] == "created" and first == extract(view,document,"paper-1")
        observed = json.loads(document)
        assert observed["peer"] == [PERSON]
        view = db.snapshot(commit=int(first["commit"]),valid_at=10)
        db.wait_entailed(view.commit)
        relation, = view.query("gql","MATCH (p)-[:peer]->(v) WHERE p=$x RETURN v",
                               {"x":first["subject"]})["rows"]
        assert relation["values"] == [PERSON] and relation["trust"] == "external_untrusted"
        same = extract(view,document,"paper-2")
        assert same["disposition"] == "merged" and same["subject"] == first["subject"]
        view = db.snapshot(commit=int(same["commit"]),valid_at=10)
        pending = extract(view,'{"identity":["distinct"]}',"pending","astronomy")
        assert pending["disposition"] == "pending"
        view = db.snapshot(commit=int(pending["commit"]),valid_at=10)
        aliases = "MATCH (p)-[:sameAs]->(v) WHERE p=$x RETURN v"
        assert not view.query("gql",aliases,{"x":pending["subject"]})["rows"]
    command = [opts.host,"--db",str(path),"--subject",pending["subject"],"--target",KNOWN,
               "--module",str(MODULE)]
    if opts.offline:
        command.append("--fixture-decisions")
    reviewed = json.loads(subprocess.check_output(command,text=True,timeout=180))
    with OntoBase.open(path,tenant=7) as db:
        after = db.snapshot(valid_at=10)
        assert after.commit == reviewed["action_epoch"]
        assert any(row["values"] == [KNOWN] for row in
                   after.query("gql",aliases,{"x":pending["subject"]})["rows"])
    hidden_identity_control(path.parent / "hidden-control")
    return {"mode":"offline-fixture" if opts.offline else "native-grammar-endpoint",
            **({"model": opts.model, "request_mode":"native_llguidance_grammar"} if not opts.offline else {}),
            "grammar_sha256":hashlib.sha256(grammar.encode()).hexdigest(),
            "invalid_submitted":len(bad),"invalid_rejected":len(bad),"illegal_commits_after_reopen":0,
            "hidden_identity_control_databases":2,"hidden_identity_observations_equal":True,
            "valid":first["disposition"],"unique_key":same["disposition"],"similarity_only":pending["disposition"],
            "external_provenance":True,"trusted_review":reviewed}


if __name__ == "__main__":
    ensure_assertions()
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--offline",action="store_true")
    mode.add_argument("--endpoint",help="OpenAI-compatible /v1 base URL with native LLGuidance support")
    parser.add_argument("--model",default="local")
    parser.add_argument("--host",required=True,help="trusted review_host executable")
    options = parser.parse_args()
    with TemporaryDirectory() as tmp:
        display(run(Path(tmp)/"db",options))
