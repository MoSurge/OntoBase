"""Outside-tree oracle. RDFLib is the sole RDF implementation in this interpreter."""
from collections import Counter
from hashlib import sha256
import importlib.util
import json
from pathlib import Path
import platform
import subprocess
import sys

import rdflib as r
from rdflib.compare import isomorphic

assert r.__version__ == "7.6.0" and sys.version_info[:2] == (3, 13)
assert importlib.util.find_spec("ontobase") is None
r.NORMALIZE_LITERALS = False
binary, scratch, preflight = map(Path, sys.argv[1:])
out = scratch / "reader-results"
out.mkdir(exist_ok=True)


def offline(event, args):
    if event in {"socket.connect", "socket.getaddrinfo", "socket.sendto"}:
        raise RuntimeError("external network forbidden")


sys.addaudithook(offline)
X, R, O = r.XSD, r.RDF, r.Namespace("urn:ontobase:rdf:v1:")
S, P, U, L = r.URIRef("urn:s"), r.URIRef("urn:p"), r.URIRef, r.Literal


def literal(s, dt):
    return L(s, datatype=dt, normalize=False)


def typed(dt, *items):
    return [(S, P, literal(s, dt)) for s in items]


def reified(id_, start, end=None, bits="15360", source="urn:source:a", policy="urn:policy:a"):
    node, obj = U("urn:assertion:" + id_), U("urn:object")
    graph = [(S, P, obj), (node, R.type, R.Statement), (node, R.subject, S), (node, R.predicate, P), (node, R.object, obj), (node, O.validStart, literal(start, X.dateTime)), (node, O.confidenceBits, literal(bits, X.integer)), (node, O.kind, O.Stated), (node, O.reportedTrust, O.ExternalUntrusted), (node, O.namespace, L("public")), (node, O.sourceCommit, literal("7", X.integer)), (node, O.source, U(source)), (node, O.policyRef, U(policy))]
    if end:
        graph.append((node, O.validEnd, literal(end, X.dateTime)))
    return graph


def inputs():
    t0, t1, t2 = ("1970-01-01T00:00:00Z", "1970-01-01T00:00:01Z", "1970-01-01T00:00:02Z")
    return [
        [(U("urn:实体"), U("urn:谓词"), U("urn:東京"))],
        [(r.BNode("same"), P, S), (r.BNode("different"), P, r.BNode("same"))],
        [(S, P, L(v)) for v in ("a", "a long string!", 'quote"\n雪\\')],
        typed(X.integer, "-9223372036854775808", "9223372036854775807", "01", "1"),
        typed(X.double, "1.0E0", "4.9406564584124654E-324", "-0.0", "+0.0", "-INF", "INF", "NaN"),
        typed(X.boolean, "false", "0", "true", "1"),
        typed(X.decimal, "99999999999999999999999999999999999999", "0.123456789012345678", "0.00000000000000000000000000000000000001"),
        typed(X.dateTime, "1969-12-31T23:59:59.999999999Z", "1970-01-01T01:00:00.000000001+01:00", "1677-09-21T00:12:43.145224192Z", "2262-04-11T23:47:16.854775807Z"),
        reified("1", t0, t1) + reified("2", t2),
        reified("1", t0) + reified("2", t0, bits="14337", source="urn:source:b", policy="urn:policy:b"),
        reified("1", t0) + [(U("urn:business:statement"), R.type, R.Statement), (U("urn:business:statement"), R.subject, U("urn:claim"))],
        [],
    ]


formats = {"nt":"nt", "ttl":"turtle", "jsonld":"json-ld"}
records = []


def compare(want, got):
    # Check the actual RDF terms too: equal Python numeric values can have different lexical forms.
    def literals(g):
        return Counter((str(o.datatype or X.string), str(o)) for s,p,o in g if isinstance(o, L))
    assert len(want) == len(got) and isomorphic(want, got), (len(want), len(got), list(want - got)[:10], list(got - want)[:10])
    assert literals(want) == literals(got)


def run(label, source, base, graph, fmt, expected=None):
    folder = out / label
    status = subprocess.run([str(binary), fmt, str(source), base, str(folder)], capture_output=True, text=True)
    assert status.returncode == 0, (label, status.stderr)
    for ext, reader in formats.items():
        raw = (folder / ("out." + ext)).read_bytes()
        got = r.Graph().parse(data=raw, format=reader, publicID=base)
        compare(graph, got)
        if expected is not None:
            compare(expected, got)
        records.append({"case":label,"format":ext,"triples":len(got),"sha256":sha256(raw).hexdigest(),"product":status.stdout.strip(),"differences":0})


for i, rows in enumerate(inputs(), 1):
    g = r.Graph()
    for row in rows:
        g.add(row)
    source = out / f"input-{i}.nt"
    source.write_text(g.serialize(format="nt"), encoding="utf8")
    run(f"manual-{i:02}", source, "urn:example:base", g, "nt")

for case in json.loads((preflight / "w3c-corpus.json").read_text(encoding="utf8"))["cases"]:
    path = scratch / "upstream" / Path(case["input"]["path"]).name
    base = case["input"]["raw_url"]
    fmt = {"jsonld":"json-ld","json-ld":"json-ld","nt":"nt","turtle":"turtle"}[case["format"]]
    g = r.Graph().parse(data=path.read_bytes(), format=fmt, publicID=base)
    assert len(g) == case["expected_triples"]
    expected = None
    if spec := case.get("upstream_expected"):
        dataset = r.Dataset()
        dataset.parse(data=(scratch / "upstream" / Path(spec["path"]).name).read_bytes(), format="nquads")
        expected = dataset.default_graph
        assert len(dataset) == len(expected)
    run("w3c-" + path.stem, path, base, g, fmt, expected)

print(json.dumps({"python":platform.python_version(),"reader":r.__version__,"manual_cases":12,"manual_format_reads":36,"w3c_inputs":6,"w3c_results":2,"ontobase_importable":False,"network":"denied","records":records,"exit_code":0}, ensure_ascii=False, indent=2))
