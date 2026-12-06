"""Check the public SPARQL client against a handwritten binding, rank and proof oracle."""
import argparse
import hashlib
import importlib.metadata
import json
import platform
import tempfile
import zipfile
from pathlib import Path

from ontobase import OntoBase, _native

BASE = "https://example.test/rdf/"
XSD = "http://www.w3.org/2001/XMLSchema#"
PREFIX = f"BASE <{BASE}> PREFIX v: <props/> PREFIX xsd: <{XSD}> "
TENANT = 7


def ident(kind, ordinal):
    return f"{(kind << 56) | (TENANT << 40) | ordinal:016x}"


def make_fixture(db):
    nodes = {name: ident(1, index) for index, name in enumerate("abcdz", 1)}
    properties = {1: ("type", "node"), 2: ("edge", "node"), 3: ("rank", "int64")}
    db.define_schema({
        "format_version": 1, "epoch": 1,
        "tbox": {"classes": {str(int(key, 16)): BASE + name for name, key in nodes.items()},
                 "predicates": {str(i): {"name": f"{BASE}props/{name}", "datatype": datatype}
                                for i, (name, datatype) in properties.items()}},
        "rbox": {}, "cbox": {"shapes": []}, "abox": {"type_predicate": 1},
        "anchors": [], "actions": [],
    })
    data = [(1, "a", "b"), (2, "a", "c"), (3, "b", "d"), (4, "c", "d"),
            (5, "d", "d"), (6, "a", "z"), (7, "a", 5), (8, "b", 5), (9, "c", 9)]
    batch = []
    for n, subject, value in data:
        edge = isinstance(value, str)
        batch.append({"op": "insert", "fact_id": ident(3, n), "subject": nodes[subject],
                      "predicate": f"{2 if edge else 3:08x}",
                      "object": {"node": nodes[value]} if edge else {"i64": str(value)},
                      "valid_start_ns": "2", "valid_end_ns": "8"})
    hidden = batch.pop(5)
    db.write(batch)
    return hidden


def iri(name):
    return {"iri": BASE + name}


def integer(n):
    return {"literal": {"datatype": XSD + "integer", "lexical": str(n)}}


def solution(bindings, *leaves):
    return bindings, tuple(sorted(leaves))


def cases():
    ranked = "?s v:rank ?r"
    pattern = "?s v:edge ?m . ?m v:edge <d> . FILTER (?s = <a>)"
    reordered = "?m v:edge <d> . ?s v:edge ?m . FILTER (?s = <a>)"
    same = solution({"s": iri("d")}, 5)
    trajectories = [solution({"m": iri("b")}, 1, 3), solution({"m": iri("c")}, 2, 4)]
    return [
        ("base-relative-prefix-and-term", "SELECT ?x WHERE { <a> v:edge ?x } ORDER BY ?x",
         [solution({"x": iri("b")}, 1), solution({"x": iri("c")}, 2)]),
        ("hidden-top-row-cannot-suppress-visible-limit",
         "SELECT ?x WHERE { <a> v:edge ?x } ORDER BY DESC(?x) LIMIT 1",
         [solution({"x": iri("c")}, 2)]),
        ("second-key-desc", f"SELECT ?s ?r WHERE {{ {ranked} }} ORDER BY ?r DESC(?s)",
         [solution({"s": iri("b"), "r": integer(5)}, 8),
          solution({"s": iri("a"), "r": integer(5)}, 7),
          solution({"s": iri("c"), "r": integer(9)}, 9)]),
        ("offset-on-identical-first-key",
         f"SELECT ?s WHERE {{ {ranked} }} ORDER BY ?r DESC(?s) LIMIT 1 OFFSET 1",
         [solution({"s": iri("a")}, 7)]),
        ("distinct-after-projection", f"SELECT DISTINCT ?r WHERE {{ {ranked} }} ORDER BY ?r",
         [solution({"r": integer(5)}, 7, 8), solution({"r": integer(9)}, 9)]),
        ("repeated-bgp-variable-and-unbound-projection",
         "SELECT ?s ?never WHERE { ?s v:edge ?s }", [same]),
        ("union-retains-two-equal-bindings",
         "SELECT ?s WHERE { { ?s v:edge ?s } UNION { ?s v:edge ?s } }", [same, same]),
        ("disjunction-with-unbound-filter-error",
         f"SELECT ?s WHERE {{ {ranked} FILTER (?missing > 0 || "
         "(BOUND(?r) && !ISBLANK(?s) && ISIRI(?s) && ISLITERAL(?r) && ISNUMERIC(?r) && "
         "DATATYPE(?r) = xsd:integer && ?r >= 5 && ?r < 9 && "
         "REGEX(STR(?s), '/A$', 'i'))) }", [solution({"s": iri("a")}, 7)]),
        ("filter-type-error-drops-row",
         f"SELECT ?s WHERE {{ {ranked} FILTER (?r <= 'str' && !BOUND(?absent)) }}", []),
        ("bgp-forward-join", f"SELECT ?m WHERE {{ {pattern} }} ORDER BY ?m", trajectories),
        ("bgp-reordered", f"SELECT ?m WHERE {{ {reordered} }} ORDER BY ?m", trajectories),
        ("sequence-preserves-multiplicity", "SELECT ?o WHERE { <a> v:edge/v:edge ?o }",
         [solution({"o": iri("d")}, 1, 3), solution({"o": iri("d")}, 2, 4)]),
        ("repeat-deduplicates-endpoints", "SELECT ?o WHERE { <a> v:edge{2,2} ?o }",
         [solution({"o": iri("d")}, 1, 2, 3, 4)]),
        ("inverse-edge", "SELECT ?s WHERE { <c> ^v:edge ?s }", [solution({"s": iri("a")}, 2)]),
    ]


def witnesses(row):
    assert row["trust"] == "user_direct", row
    assert all(w["kind"] == "stated" for w in row["witnesses"]), row
    return tuple(w["fact_id"] for w in row["witnesses"])


def verify(db, epoch):
    checked = 0
    for at, span in [(None, ("2", "8")), (3, ("3", "4"))]:
        snap = db.snapshot(commit=epoch, valid_at=at)
        for label, query, truth in cases():
            result = snap.sparql(PREFIX + query)
            actual = []
            for i, row in enumerate(result["rows"]):
                assert (row["rank"], row["valid_start_ns"], row["valid_end_ns"]) == (i, *span), row
                actual.append((row["bindings"], witnesses(row)))
            expected = [(bindings, tuple(ident(3, n) for n in proof)) for bindings, proof in truth]
            # Tied unprojected intermediates in the two-hop sequence have no requested order.
            if label == "sequence-preserves-multiplicity":
                actual.sort(key=lambda r: r[1])
            assert actual == expected, (label, at, expected, actual)
            print(json.dumps({"case": label, "at": at, "rows": actual, "interval": span}))
            checked += 1
        for label, q, ids in [
            ("ask-visible-reordered", "ASK { ?m v:edge <d> . <a> v:edge ?m }", [1, 2, 3, 4]),
            ("ask-visible-forward", "ASK { <a> v:edge ?m . ?m v:edge <d> }", [1, 2, 3, 4]),
            ("ask-hidden", "ASK { <a> v:edge <z> }", []),
        ]:
            answer = snap.sparql(PREFIX + q)
            assert answer["value"] is bool(ids)
            intervals = [{"valid_start_ns": span[0], "valid_end_ns": span[1]}] if ids else []
            assert answer["intervals"] == intervals
            assert [witnesses(r) for r in answer["evidence"]] == (
                [tuple(ident(3, n) for n in ids)] if ids else []
            )
            print(json.dumps({"case": label, "at": at, "result": answer}))
            checked += 1
    return checked


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wheel", type=Path, required=True, help="installed candidate wheel")
    args = parser.parse_args()
    with zipfile.ZipFile(args.wheel) as wheel:
        binaries = [n for n in wheel.namelist() if n.endswith((".pyd", ".so")) and "_native" in n]
        assert len(binaries) == 1
        assert wheel.read(binaries[0]) == Path(_native.__file__).read_bytes()
    print(f"platform={platform.platform()} python={platform.python_version()} "
          f"ontobase={importlib.metadata.version('ontobase')} "
          f"wheel_sha256={hashlib.sha256(args.wheel.read_bytes()).hexdigest()}")
    with tempfile.TemporaryDirectory() as path:
        with OntoBase.open(path, tenant=TENANT) as db:
            hidden = make_fixture(db)
        with OntoBase.open(path, tenant=TENANT, namespace="staff") as staff:
            epoch = staff.write([hidden])
            staff.wait_entailed(epoch)
        with OntoBase.open(path, tenant=TENANT, principal="reader") as reader:
            checked = verify(reader, epoch)
        with OntoBase.open(path, tenant=TENANT, namespace="staff") as staff:
            answer = staff.snapshot(commit=epoch, valid_at=3).sparql(
                PREFIX + "ASK { <a> v:edge <z> }")
            assert answer["value"] and witnesses(answer["evidence"][0]) == (ident(3, 6),)
    assert checked == 34
    print(f"point_and_history={checked}/34 privileged_positive=1/1 differences=0")


if __name__ == "__main__":
    main()
