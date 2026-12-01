"""Offline equal-token Grounded QA evaluation using the public embedded engine."""

import argparse
import calendar
from collections import Counter, defaultdict, deque
from datetime import datetime
import hashlib
import itertools
import json
import math
import os
from pathlib import Path
import re
import subprocess
import unicodedata


ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "benches" / "qa" / "samples.json"
CONTEXT = 800
PROMPT = 1152
TOKENIZER = "ontobase-utf8-byte-v1"
METHODS = ("vector", "k_hop", "ppr_pcst")
INSTRUCTIONS = (
    'Use only the evidence below. Return one JSON object with "answer" '
    '(short answer or null if unknown) and "evidence" (list of cited passage IDs).'
)
STOP = frozenset("a an the of is was did who what which how on in to has as at by does".split())


def compact(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def tokens(text):
    return len(text.encode("utf-8"))


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def ns(date):
    if date == 0:
        return 0
    return calendar.timegm(datetime.strptime(str(date), "%Y%m%d").timetuple()) * 10**9


def numeric(tag, sequence):
    return tag << 56 | 1 << 40 | sequence


def word_vector(text, seed):
    """Fixed 256d signed hash of word unigrams+bigrams; no fitted or secret features."""
    words = [w for w in re.findall(r"[^\W_]+", text.casefold()) if w not in STOP]
    features = words + [" ".join(pair) for pair in zip(words, words[1:])]
    vec = [0] * 256
    for word in features:
        digest = hashlib.sha256(f"{seed}\0{word}".encode()).digest()
        vec[digest[0]] += 1 if digest[1] & 1 else -1
    norm = math.sqrt(sum(x * x for x in vec)) or 1
    return [x / norm for x in vec]


def docset(sample, baits):
    docs = [dict(d, seq=i, tags=[]) for i, d in enumerate(sample["documents"], 1)]
    if baits:
        # The same physical IDs identify ordinary records in both databases.
        topics = list(dict.fromkeys(q["question"] for q in sample["cases"]))
        for i, topic in enumerate(topics):
            # Real lexical/graph neighbours, with restricted policy OR an expired interval.
            group = next(q["required"] for q in sample["cases"]
                         if q["question"] == topic and q["required"])
            terms = next(d["terms"] for d in docs if d["id"] == group[0])
            for k, prefix in enumerate(("HIDDEN", "EXPIRED")):
                docs.append(dict(id=f"{prefix}{i}", seq=1000 + 2 * i + k,
                                 text=f"{topic} CANARY_{prefix}_{i}.", terms=terms,
                                 tags=["sealed"] if k == 0 else [], valid_from=0,
                                 valid_to=None if k == 0 else 20000101))
    return docs


def build_corpus(docs, questions, seed):
    def change(doc, pred, obj, fact, *, end=None, start=None, tags=None, field=None):
        return dict(op="insert", subject=f"{numeric(2, doc['seq']):016x}",
                    predicate=f"{pred:08x}", object=obj, fact_id=f"{numeric(3, fact):016x}",
                    valid_start_ns=str(ns(doc["valid_from"] if start is None else start)),
                    valid_end_ns=str(ns(end)) if end else None,
                    policy_tags=doc["tags"] if tags is None else tags, external=True,
                    field=field)

    cls = numeric(1, 1)
    model = dict(format_version=1, epoch=1,
                 tbox={"classes": {str(cls): "Passage"},
                       "predicates": {str(i): {"name": name, "datatype": dt}
                                      for i, name, dt in [(1, "type", "node"), (2, "links", "node"),
                                                          (3, "body", "utf8"), (4, "vector", "int64")]}},
                 rbox={}, cbox={}, abox={"type_predicate": 1}, anchors=[], actions=[])
    changes = []
    for doc in docs:
        fact = 10 * doc["seq"]
        end = doc["valid_to"]
        body = f"[{doc['id']}] {doc['text']}"
        changes.extend([
            change(doc, 1, {"node": f"{cls:016x}"}, fact + 1, end=end),
            change(doc, 3, {"text": body}, fact + 3, end=end),
            change(doc, 4, {"i64": "1"}, fact + 4, end=end,
                   field=dict(kind="dense", model_id=1, values=word_vector(doc["text"], seed),
                              bit_width=4)),
        ])
    for a, b in itertools.combinations(docs, 2):
        if not (set(a["terms"]) & set(b["terms"])):
            continue
        start = max(a["valid_from"], b["valid_from"])
        end = min((d for d in (a["valid_to"], b["valid_to"]) if d), default=None)
        if end and end <= start:
            continue
        fact = 10_000_000 + a["seq"] * 4096 + b["seq"]
        changes.append(change(a, 2, {"node": f"{numeric(2, b['seq']):016x}"}, fact,
                              start=start, end=end, tags=sorted(set(a["tags"] + b["tags"]))))
    return dict(model=model, changes=changes, questions=questions)


def engine(corpus):
    command = [os.environ.get("CARGO", "cargo"), "run", "--locked", "--quiet", "--release",
               "-p", "ontobase-cli-sdk", "--example", "grounded_qa"]
    completed = subprocess.run(command, cwd=ROOT, input=compact(corpus), encoding="utf-8",
                               stdout=subprocess.PIPE, check=True)
    rows = [json.loads(line) for line in completed.stdout.splitlines()]
    require(len(rows) == len(corpus["questions"]), "missing engine results")
    return {row["id"]: row for row in rows}


def prompt(q, context):
    return f"{INSTRUCTIONS}\nQuestion: {q['question']}\nAs of: {q['valid_at']}\nEvidence:\n{context}Answer:\n"


def pack(row, method, limit):
    if method == "ppr_pcst":
        return row["pcst"]
    root = row["rank"][0]
    records = row["records"]
    header = compact(dict(root=root, at=row["valid_at_ns"], tokenizer=TOKENIZER)) + "\n"
    result = header + records[str(root)]
    require(tokens(result) <= limit, "root exceeds baseline budget")
    if method == "vector":
        for node in row["rank"][1:]:
            line = records[str(node)]
            if tokens(result) + tokens(line) <= limit:
                result += line
        return result
    # Ordinary rooted two-hop BFS. Use the same three dense seeds for tie
    # ordering, then physical-ID order. Charge each connector with its passage.
    edges = defaultdict(list)
    for line in row["edges"]:
        a, _, b = json.loads(line)["edge"]
        edges[a].append((b, line))
        edges[b].append((a, line))
    priority = {n: i for i, n in enumerate(row["rank"][:3])}
    queue = deque([(root, 0)])
    selected = {root}
    while queue:
        node, depth = queue.popleft()
        if depth == 2:
            continue
        for other, edge in sorted(edges[node], key=lambda pair: (priority.get(pair[0], 3), pair[0])):
            if other in selected:
                continue
            bundle = records[str(other)] + edge
            if tokens(result) + tokens(bundle) <= limit:
                selected.add(other)
                queue.append((other, depth + 1))
                result += bundle
    return result


def inspect_context(row, context, method, visible):
    lines = context.splitlines(keepends=True)
    header = json.loads(lines[0])
    root = row["rank"][0]
    require(header == dict(root=root, at=row["valid_at_ns"], tokenizer=TOKENIZER),
            "context header is not bound to the source snapshot/root")
    selected = {}
    edges = []
    for line in lines[1:]:
        obj = json.loads(line)
        if "node" in obj:
            node = obj["node"]
            require(node not in selected and row["records"].get(str(node)) == line,
                    "passage/proof differs from canonical authorized serialization")
            doc = visible[node]
            require(obj["passages"][0]["passage"] == f"[{doc['id']}] {doc['text']}",
                    "incorrect visible passage")
            selected[node] = doc["id"]
        else:
            require(line in row["edges"], "unwitnessed graph edge")
            a, _, b = obj["edge"]
            edges.append((a, b))
    require(root in selected and all(a in selected and b in selected for a, b in edges),
            "orphan context edge or root")
    if method != "vector":
        connected = {root}
        for _ in selected:
            for a, b in edges:
                if a in connected or b in connected:
                    connected.update([a, b])
        require(connected == set(selected), "disconnected graph context")
    return list(selected.values())


def answer_tokens(answer):
    text = unicodedata.normalize("NFKC", answer or "").casefold()
    return [x for x in re.findall(r"[^\W_]+", text) if x not in {"a", "an", "the"}]


def score_answer(answer, alternatives):
    if not alternatives:
        return (int(answer is None),) * 2
    if answer is None:
        return 0, 0
    predicted = answer_tokens(answer)
    exact, f1 = 0, 0
    for ref in alternatives:
        gold = answer_tokens(ref)
        match = sum((Counter(predicted) & Counter(gold)).values())
        exact = max(exact, int(predicted == gold))
        f1 = max(f1, 2 * match / (len(predicted) + len(gold)) if match else 0)
    return exact, f1


def load_generator(path, seed):
    from importlib.metadata import version
    try:
        from llama_cpp import Llama
    except ImportError as exc:
        raise RuntimeError("--qa-model needs llama-cpp-python installed in this Python environment") from exc
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(8 << 20), b""):
            digest.update(chunk)
    llm = Llama(model_path=str(path), seed=seed, n_ctx=PROMPT + 128, n_threads=1,
                n_threads_batch=1, n_gpu_layers=0, verbose=False)
    info = dict(status="executed", model_sha256=digest.hexdigest(), backend="llama-cpp-python",
                backend_version=version("llama-cpp-python"), model_file=Path(path).name,
                threads=1, gpu_layers=0, temperature=0, top_k=1, max_generated_tokens=96, seed=seed)
    return llm, info


def generate(llm, row, q, seed):
    def tokenize(text, bos):
        return llm.tokenize(text.encode(), add_bos=bos, special=False)
    ids = tokenize(row["prompt"], True)
    ctx_ids = tokenize(row["context"], False)
    require(len(ctx_ids) <= row["context_limit"] and len(ids) <= PROMPT,
            "model tokenizer exceeds an input budget")
    completion = llm.create_completion(prompt=ids, temperature=0, top_k=1,
                                       seed=seed, max_tokens=96)
    raw = completion["choices"][0]["text"]
    result = dict(raw=raw, input_model_tokens=len(ids), context_model_tokens=len(ctx_ids),
                  valid_format=False, abstained=False, answered=False, unsupported=False, em=0, f1=0)
    try:
        obj = json.loads(raw)
    except json.JSONDecodeError:
        return result
    if (not isinstance(obj, dict) or set(obj) != {"answer", "evidence"}
            or (obj["answer"] is not None and
                (not isinstance(obj["answer"], str) or not obj["answer"].strip()))
            or not isinstance(obj["evidence"], list)
            or not all(isinstance(item, str) for item in obj["evidence"])):
        return result
    answer, citations = obj["answer"], set(obj["evidence"])
    em, f1 = score_answer(answer, q["answers"])
    supported = (bool(q["required"]) and set(q["required"]) <= citations <= set(row["selected"]))
    return dict(result, valid_format=True, answer=answer, citations=sorted(citations), em=em, f1=f1,
                abstained=answer is None, answered=answer is not None,
                unsupported=answer is not None and (not supported or not em))


def ratio(n, d):
    return {"numerator": n, "denominator": d, "value": n / d if d else None}


def aggregate(rows, has_model):
    totals = {}
    for method in METHODS:
        part = [r for r in rows if r["method"] == method]
        tp = sum(len(set(r["required"]) & set(r["selected"])) for r in part)
        answerable = [r for r in part if r["required"]]
        stats = dict(evidence_precision=ratio(tp, sum(len(r["selected"]) for r in part)),
                     evidence_recall=ratio(tp, sum(len(r["required"]) for r in part)),
                     supported_coverage=ratio(sum(r["supported"] for r in answerable), len(answerable)),
                     max_context_tokens=max(r["context_tokens"] for r in part),
                     max_prompt_tokens=max(r["prompt_tokens"] for r in part),
                     hidden_or_expired_leaks=0, paired_twin_differences=0)
        if has_model:
            gen = [r["generation"] for r in part]
            stats["generation"] = dict(em=ratio(sum(g["em"] for g in gen), len(gen)),
                f1=ratio(sum(g["f1"] for g in gen), len(gen)),
                abstained=ratio(sum(g["abstained"] for g in gen), len(gen)),
                invalid_format=ratio(sum(not g["valid_format"] for g in gen), len(gen)),
                unsupported_answer_proxy=ratio(sum(g["unsupported"] for g in gen), sum(g["answered"] for g in gen)))
        totals[method] = stats
    return totals


def run(*, profile, seed, output, qa_model=None):
    fixture_bytes = FIXTURE.read_bytes()
    sample = json.loads(fixture_bytes)
    cases = sample["cases"]
    if profile == "ci":
        cases = [q for q in cases if q["id"] in {"wiki-01", "wiki-03", "wiki-05", "memory-01-past",
                                                  "memory-01-current", "memory-01-unrecorded"}]
    clean = docset(sample, False)
    dirty = docset(sample, True)
    questions = [dict(id=q["id"], valid_at_ns=ns(q["valid_at"]), embedding=word_vector(q["question"], seed),
                      context_limit=min(CONTEXT, PROMPT - tokens(prompt(q, "")))) for q in cases]
    control = dict(questions[0], id="privileged-control", valid_at_ns=ns(19990101), privileged_control=True)
    twin = engine(build_corpus(clean, questions, seed))
    tested = engine(build_corpus(dirty, questions + [control], seed))
    lure_ids = {numeric(2, d["seq"]) for d in dirty[len(clean):]}
    require(lure_ids <= set(tested[control["id"]]["rank"]), "hidden/expired bait positive control failed")
    generator = None
    generation = dict(status="not_run", reason="No local GGUF supplied via --qa-model.",
                      rerun="python benches/run.py --suite qa --profile release --seed 42 "
                            "--output results/v0.1-model --qa-model MODEL.gguf")
    if qa_model:
        generator, generation = load_generator(qa_model, seed)
    rows = []
    for q, request in zip(cases, questions):
        row = tested[q["id"]]
        require(twin[q["id"]] == row, f"paired bait-free retrieval differs for {q['id']}")
        at = q["valid_at"]
        visible = {numeric(2, d["seq"]): d for d in clean
                   if d["valid_from"] <= at and (d["valid_to"] is None or at < d["valid_to"])}
        require(set(row["rank"]) == set(visible) == {int(k) for k in row["records"]},
                "visible ranks or authorized passage roster do not match independent oracle")
        for line in row["edges"]:
            a, _, b = json.loads(line)["edge"]
            require(a in visible and b in visible, "nonvisible edge endpoint")
        for method in METHODS:
            limit = request["context_limit"]
            context = pack(row, method, limit)
            text = prompt(q, context)
            require(tokens(context) <= limit and tokens(text) <= PROMPT, "context or prompt exceeds budget")
            require("CANARY_" not in text, "lure marker in prompt")
            selected = inspect_context(row, context, method, visible)
            result = dict(case=q["id"], source_id=q["source"], question=q["question"], method=method,
                          valid_at=at, commit=row["commit"], required=q["required"], selected=selected,
                          supported=bool(q["required"]) and set(q["required"]).issubset(selected),
                          context_limit=limit, prompt_limit=PROMPT, context_tokens=tokens(context),
                          prompt_tokens=tokens(text), context=context, prompt=text)
            if method == "ppr_pcst":
                result["solver_status"] = row["status"]
            if generator:
                result["generation"] = generate(generator, result, q, seed)
            rows.append(result)
    summary = dict(status="passed", profile=profile, seed=seed, dataset=sample["version"],
                   fixture_sha256=hashlib.sha256(fixture_bytes).hexdigest(),
                   sources=sample["sources"],
                   cases=len(cases), answerable=sum(bool(q["required"]) for q in cases),
                   snapshots=sorted({q["valid_at"] for q in cases}), documents=len(clean), baits=len(lure_ids),
                   positive_control_visible_baits=len(lure_ids), tokenizer=TOKENIZER,
                   context_limit=CONTEXT, prompt_limit=PROMPT, methods=aggregate(rows, bool(generator)),
                   generation=generation)
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    (output / "cases.jsonl").write_text("".join(compact(row) + "\n" for row in rows), encoding="utf-8", newline="\n")
    (output / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n",
                                         encoding="utf-8", newline="\n")
    return summary


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=("release", "ci"), default="release")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--qa-model", help="Offline local GGUF file; needs llama-cpp-python only when selected")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    report = run(profile=args.profile, seed=args.seed, output=args.output, qa_model=args.qa_model)
    print(json.dumps(report["methods"], indent=2))
