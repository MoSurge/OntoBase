"""Offline ANN panel. Uses the existing, frozen Sprint 10 ONNX environment."""
import argparse
import collections
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[6]
sys.path.insert(0, str(ROOT / "benches/sprint10"))
import inputs


def read_only(path, url, sha=None):
    actual = inputs.digest(path)
    if sha:
        assert actual == sha, path
    return actual


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2, sort_keys=True) + "\n", encoding="utf8")


def blind(source, scratch):
    inputs.acquire = read_only
    docs, old, _, texts = inputs.squad(source / "corpus")
    dev = json.loads((source / "corpus/dev-v1.1.json").read_bytes())
    doc_keys, seen = set(docs), set(texts)
    external = {}
    for article in dev["data"]:
        for para in article["paragraphs"]:
            if hashlib.sha256(para["context"].encode()).hexdigest() in doc_keys:
                for qa in para["qas"]:
                    if qa["id"] not in old and qa["question"] not in seen:
                        external[qa["id"]] = qa["question"]
    def priority(q):
        return hashlib.sha256(("sprint16-ann-blind/42/" + q).encode()).digest()
    keys = []
    for q in sorted(external, key=priority):
        if external[q] not in seen:
            keys.append(q)
            seen.add(external[q])
        if len(keys) == 128:
            break
    assert len(keys) == 128 and set(keys).isdisjoint(old)
    inputs.encode("nomic", source, scratch, [("query", [external[k] for k in keys])], 1, 16)
    return keys


def panel(exe, source, scratch, output, name, cap):
    env = dict(os.environ, S16_SPLIT=name, S16_CAP=str(cap),
               S16_REAL=str(source / "real"), S16_BLIND=str(scratch / "mrl-query.f32"))
    args = [str(exe), "full_visibility_ann", "--exact", "--ignored", "--nocapture"]
    with (output / (name + ".txt")).open("w", encoding="utf8") as f:
        run = subprocess.run(args, env=env, stdout=f, stderr=subprocess.STDOUT)
        f.write(f"\nexit={run.returncode}\n")
    run.check_returncode()
    cases = collections.defaultdict(list)
    for row in (output / (name + ".txt")).read_text(encoding="utf8").splitlines():
        if row.startswith("sample "):
            _, arm, q, c, ns, hits, scored, raw, centers, links, _ = row.split(maxsplit=10)
            cases[arm, int(c)].append(tuple(map(int, (q, ns, hits, scored, raw, centers, links))))
    expected = list(range(32)) if name == "calibrate" else list(
        range(32, 160) if name == "regression" else range(160, 288))
    limits = [32, 64, 128] if name == "calibrate" else [0, cap, 10000]
    assert set(cases) == {(a, c) for a in ("C1", "B3") for c in limits}
    rows = {}
    for (arm, c), data in sorted(cases.items()):
        assert [r[0] for r in data] == expected
        samples = sorted(r[1] for r in data)
        hits = sum(r[2] for r in data)
        rows[f"{arm}-{c}"] = {
            "samples": len(data), "matched": hits, "denominator": len(data) * 10,
            "recall": hits / (len(data) * 10),
            "p50_p95_ms": [samples[math.ceil(p*len(data))-1]/1e6 for p in (.5, .95)],
            "scored": sum(r[3] for r in data), "reranked": sum(r[4] for r in data),
            "routing": sum(r[5] for r in data), "links": sum(r[6] for r in data),
        }
        if c == 10000:
            assert hits == len(data) * 10
    return rows


def run():
    p = argparse.ArgumentParser()
    p.add_argument("--exe", type=Path, required=True)
    p.add_argument("--assets", type=Path, default=ROOT.parent/"Archive/OntoBase-paper-assets/sprint10")
    p.add_argument("--scratch", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    source, scratch, output = [v.resolve() for v in (a.assets, a.scratch, a.output)]
    for d in (scratch, output):
        assert d.is_relative_to((ROOT/"target/s16-ann").resolve())
        d.mkdir(exist_ok=False, parents=True)
    real = source / "real"
    summary = {"seed": 42, "warmup_per_arm": 20,
               "model": inputs.MODELS["nomic"], "exe_sha":inputs.digest(a.exe),
               "documents_sha":inputs.digest(real/"mrl-doc.f32"),
               "queries_sha":inputs.digest(real/"mrl-query.f32")}
    expected = json.loads((ROOT/"docs/validation/phase2/sprint16/preflight/ann/replay.json").read_bytes())["inputs_sha256"]
    for suffix, field in [("doc", "documents_sha"), ("query", "queries_sha")]:
        assert expected[f"OntoBase-paper-assets/sprint10/real/mrl-{suffix}.f32"] == summary[field]
    calibration = panel(a.exe, source, scratch, output, "calibrate", 0)
    summary["calibration"] = calibration
    # Predeclared rule: smallest cap recovering every calibration item in both arms.
    cap = next(c for c in [32, 64, 128] if all(calibration[f"{a}-{c}"]["matched"] == 320 for a in ("C1", "B3")))
    summary["cap"] = cap
    save(output/"summary.json", summary)
    print("calibration locked", cap, flush=True)
    summary["blind_query_ids"] = blind(source, scratch)
    summary["blind_sha"] = inputs.digest(scratch/"mrl-query.f32")
    for name in ("regression", "blind"):
        data = panel(a.exe, source, scratch, output, name, cap)
        summary[name] = data
        print(name, data, flush=True)
        save(output/"summary.json", summary)
        for arm in ("C1", "B3"):
            assert data[f"{arm}-{cap}"]["recall"] >= .99
            assert data[f"{arm}-10000"]["matched"] == 1280
    assert summary["regression"]["C1-0"]["matched"] == 1236
    assert summary["regression"]["B3-0"]["matched"] == 1255


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("assertions must be enabled")
    run()
