"""Run with a candidate wheel installed. Use a distinct 3.13 RDFLib venv as oracle."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
from ontobase import OntoBase

X = "http://www.w3.org/2001/XMLSchema#"
R = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
O = "urn:ontobase:rdf:v1:"
A, P = "<urn:test:a>", "<urn:test:p>"
FIRST = "1677-09-21T00:12:43.145224192Z"
ZERO = "1970-01-01T00:00:00Z"
def u(s):
    return "<" + s + ">"
def l(s,datatype="string"):
    return json.dumps(s,ensure_ascii=False) + ("" if datatype=="string" else "^^" + u(X+datatype))
def typed(dt,items):
    return [(A,P,l(s,dt)) for s in items]
def rows():
    return [
        [(u("urn:节点"),P,u("urn:東京"))],
        [("_:left",P,u("urn:one")),("_:right",P,u("urn:two"))],
        typed("string",["x","a long string with Unicode 尾","quote \" newline\n"]),
        typed("integer",["-9223372036854775808","9223372036854775807","01","1"]),
        typed("double",["1.0E0","4.9406564584124654E-324","-0.0","+0.0","-INF","INF","NaN"]),
        typed("boolean",["true","false","1","0"]),
        [(A,u(f"urn:test:d{scale}"),l(s,"decimal")) for scale,s in [(0,"9"*38),(18,"0.123456789012345678"),(38,"0."+"0"*37+"1")]],
        typed("dateTime",[FIRST,"1969-12-31T23:59:59.999999999Z","1970-01-01T01:00:00.000000001+01:00","2262-04-11T23:47:16.854775807Z"]),
        [(A,P,u("urn:b"))]*2,
        [(A,P,u("urn:b"))]*2,
        [(u("urn:ordinary"),u(R+"type"),u(R+"Statement")),(u("urn:ordinary"),u(R+"subject"),A),(A,P,u("urn:b"))],
        []
    ]


def graph(case,rows):
    lines = []
    for i,(s,p,o) in enumerate(rows):
        a = f"_:claim{i}"
        fields = [(R+"type",u(R+"Statement")),(R+"subject",s),(R+"predicate",p),(R+"object",o),(O+"kind",u(O+"Stated")),(O+"reportedTrust",u(O+"ExternalUntrusted")),(O+"sourceCommit",l("7","integer")),(O+"namespace",l("default")),(O+"confidenceBits",l("14337" if case==10 and i==1 else "15360","integer")),(O+"source",u(f"urn:stream:{i}"))]
        start = "1970-01-01T00:00:03Z" if case==9 and i==1 else ZERO
        fields.append((O+"validStart",l(start,"dateTime")))
        if case==9 and i==0:
            fields.append((O+"validEnd",l("1970-01-01T00:00:02Z","dateTime")))
        lines.append((s,p,o))
        lines.extend((a,u(name),value) for name,value in fields)
    return "\n".join(f"{s} {p} {o} ." for s,p,o in lines)+"\n"


def schema(case):
    types={3:"utf8",4:"int64",5:"float64",6:"bool",8:"timestamp_ns"}
    props={"1":{"name":R+"type","datatype":"node"}, "2":{"name":"urn:test:p","datatype":types.get(case,"node")}, "3":{"name":R+"subject","datatype":"node"}}
    for i,scale in enumerate([0,18,38],4):
        props[str(i)]={"name":f"urn:test:d{scale}","datatype":{"decimal128":{"scale":scale}}}
    return {"format_version":1,"epoch":1,"tbox":{"classes":{str((1<<56)|(1<<40)|1):R+"Statement"},"predicates":props},"rbox":{},"cbox":{"shapes":[]},"abox":{"type_predicate":1},"anchors":[],"actions":[]}


def load_db(path,case,fmt,data):
    with OntoBase.open(path) as db:
        db.define_schema(schema(case))
        receipt=db.snapshot().import_rdf(data,format=fmt,key="source")
        db.wait_entailed(int(receipt["commit"]))
        return int(receipt["commit"])


def main():
    parser=argparse.ArgumentParser(__doc__)
    parser.add_argument("--reader-python",required=True,type=Path)
    parser.add_argument("--output",required=True,type=Path)
    args=parser.parse_args()
    args.output.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory() as wd:
        for case,base in enumerate(rows(),1):
            folder=args.output/f"case-{case:02}"
            folder.mkdir(exist_ok=True)
            truth=graph(case,base)
            (folder/"truth.nt").write_text(truth,encoding="utf8")
            source=Path(wd)/f"s{case}"
            epoch=load_db(source,case,"nt",truth.encode())
            with OntoBase.open(source) as db:
                view=db.snapshot(commit=epoch)
                for fmt in ["nt","ttl","jsonld"]:
                    export=view.export_rdf(format=fmt)["document"]
                    (folder/f"source.{fmt}").write_bytes(export.encode())
                    dst=Path(wd)/f"t{case}{fmt}"
                    e=load_db(dst,case,fmt,export.encode())
                    with OntoBase.open(dst) as reopened:
                        again=reopened.snapshot(commit=e).export_rdf(format=fmt)["document"]
                        (folder/f"reopened.{fmt}").write_bytes(again.encode())
            print(f"case={case} source={epoch} three independent destinations committed, closed and reopened",flush=True)
        # Repeated statements are a set within one document; order alone cannot change the projection.
        sample=graph(4,typed("integer",["01","1"])).splitlines()
        variants=["\n".join(sample),"\n".join(reversed(sample+sample))]
        canonical=[]
        for i,doc in enumerate(variants):
            path=Path(wd)/f"permutation{i}"
            epoch=load_db(path,4,"nt",doc.encode())
            with OntoBase.open(path) as reopened:
                canonical.append(reopened.snapshot(commit=epoch).export_rdf(format="nt")["document"])
        assert canonical[0]==canonical[1]
        print("duplicate and permuted inputs produced byte-identical visible graphs after restart",flush=True)
        subprocess.run([args.reader_python.absolute(),"-I","-B",Path(__file__).with_name("db_oracle.py").resolve(),args.output.resolve()],cwd=wd,check=True)


if __name__=="__main__":
    main()
