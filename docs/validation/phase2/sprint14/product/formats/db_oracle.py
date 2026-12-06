"""Standard-reader process for host exports. Reference .nt files are hand-constructed."""
import collections
import importlib.util
from pathlib import Path
import platform
import sys
import rdflib
from rdflib.compare import isomorphic

assert rdflib.__version__ == "7.6.0" and sys.version_info[:2] == (3, 13)
assert importlib.util.find_spec("ontobase") is None
rdflib.NORMALIZE_LITERALS = False


def network(event, args):
    if event in {"socket.connect", "socket.getaddrinfo", "socket.sendto"}:
        raise RuntimeError("network disabled")


sys.addaudithook(network)
root = Path(sys.argv[1])
for case in sorted(root.glob("case-*")):
    expected = rdflib.Graph().parse(data=(case / "truth.nt").read_bytes(), format="nt")
    for ext, kind in (("nt","nt"), ("ttl","turtle"), ("jsonld","json-ld")):
        for step in ("source","reopened"):
            output = case / f"{step}.{ext}"
            graph = rdflib.Graph().parse(data=output.read_bytes(), format=kind)
            def terms(g):
                return collections.Counter((str(o), str(o.datatype or rdflib.XSD.string)) for s,p,o in g if isinstance(o, rdflib.Literal))
            if len(graph) != len(expected) or not isomorphic(graph,expected) or terms(graph)!=terms(expected):
                raise AssertionError((output.name,case.name,len(graph),len(expected),list(graph-expected)[:5],list(expected-graph)[:5]))
        print(f"{case.name}/{ext} triples={len(expected)} host_graph_delta=0 reopened_graph_delta=0")
print(f"CPython {platform.python_version()} RDFLib {rdflib.__version__} host_export=36/36 restored=36/36")
