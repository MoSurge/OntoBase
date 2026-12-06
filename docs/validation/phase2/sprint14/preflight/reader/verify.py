"""Check the proposed wire fixture with RDFLib as a standalone reader."""
import hashlib
import importlib.util
import sys
from pathlib import Path

import rdflib
from rdflib import BNode, Graph, Literal, Namespace
from rdflib.compare import isomorphic
from rdflib.namespace import RDF, XSD


def reference():
    graph = Graph()
    ex = Namespace("urn:example:")
    ob = Namespace("urn:ontobase:rdf:v1:")
    row = BNode()
    value = Literal("0012.3400", datatype=XSD.decimal)
    graph.add((ex.gauge, ex.reading, value))
    for pred, obj in [
        (RDF.type, RDF.Statement), (RDF.subject, ex.gauge),
        (RDF.predicate, ex.reading), (RDF.object, value),
        (ob.validStart, Literal("1970-01-01T00:00:00.000000001Z", datatype=XSD.dateTime)),
        (ob.validEnd, Literal("1970-01-01T00:00:00.000000009Z", datatype=XSD.dateTime)),
        (ob.confidenceBits, Literal("14336", datatype=XSD.integer)),
        (ob.kind, ob.Stated), (ob.reportedTrust, ob.ExternalUntrusted),
        (ob.namespace, Literal("public")), (ob.source, ex.sensor),
        (ob.sourceCommit, Literal("42", datatype=XSD.integer)),
    ]:
        graph.add((row, pred, obj))
    return graph


def main():
    if rdflib.__version__ != "7.6.0":
        raise ValueError("install the pinned reader rdflib==7.6.0")
    if importlib.util.find_spec("ontobase") is not None:
        raise ValueError("this probe requires a reader environment without OntoBase")

    def block_network(event, args):
        if event.startswith("socket."):
            raise RuntimeError("offline reader attempted a socket operation")

    sys.addaudithook(block_network)
    # Compare RDF lexical forms, including nanoseconds, without Python datetime conversion.
    rdflib.NORMALIZE_LITERALS = False
    truth = reference()
    print(f"Python {sys.version.split()[0]}, RDFLib {rdflib.__version__}, offline, no OntoBase")
    root = Path(__file__).resolve().parent
    for name, syntax in [("measurement.nt", "nt"), ("measurement.ttl", "turtle"),
                         ("measurement.jsonld", "json-ld")]:
        data = (root / name).read_bytes()
        graph = Graph().parse(data=data, format=syntax, publicID="urn:example:document")
        if len(graph) != 13 or not isomorphic(truth, graph):
            raise ValueError(f"{name}: differs from the 13 reference triples")
        print(f"{name}: 13/13 triples, SHA-256 {hashlib.sha256(data).hexdigest()}")
    print("3/3 independent parses match the term-level reference graph")


if __name__ == "__main__":
    main()
