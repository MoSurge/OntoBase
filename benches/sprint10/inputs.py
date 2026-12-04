"""Freeze the Sprint 10 corpora, masks and little-endian f32 encoder outputs."""

import argparse
import hashlib
import json
import shutil
import string
import struct
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "docs/validation/phase1/sprint10/preflight"))
from oracle_probe import SQUAD, id_digest, priority, vector_set  # noqa: E402 (frozen review helper)

MODELS = {
    "colbert": (
        "colbert-ir/colbertv2.0",
        "c1e84128e85ef755c096a95bdb06b47793b13acf",
        "model.onnx",
        "bfe81fa313c4c2a12319ec9ef0cdf1c995daad051e9c5a1fcabcb90feb3c8286",
    ),
    "nomic": (
        "nomic-ai/nomic-embed-text-v1.5",
        "cf11296044913bcb5232c8cf0a30f1b95132f37c",
        "onnx/model.onnx",
        "3046cea194c3e309904fc9df6539890df6eefdd200f4ef4deccce8d82aa7acb8",
    ),
}


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def acquire(path, url, sha=None):
    if not path.is_file():
        path.parent.mkdir(parents=True, exist_ok=True)
        temp = path.with_suffix(path.suffix + ".partial")
        with urllib.request.urlopen(url, timeout=150) as response, temp.open("wb") as f:
            shutil.copyfileobj(response, f)
        if sha and digest(temp) != sha:
            raise ValueError(f"unexpected digest for {url}")
        temp.replace(path)
    actual = digest(path)
    if sha and actual != sha:
        raise ValueError(f"unexpected digest for {path}")
    return actual


def squad(path):
    docs, questions = {}, {}
    for split, expected in SQUAD.items():
        name = f"{split}-v1.1.json"
        source = path / name
        acquire(
            source,
            "https://rajpurkar.github.io/SQuAD-explorer/dataset/" + name,
            expected,
        )
        for article in json.loads(source.read_bytes())["data"]:
            for para in article["paragraphs"]:
                body = para["context"]
                key = hashlib.sha256(body.encode()).hexdigest()
                docs[key] = body
                if split == "dev":
                    questions.update(
                        {q["id"]: (key, q["question"]) for q in para["qas"]}
                    )
    ids = sorted(docs, key=lambda k: (priority("doc", k), k))[:10_000]
    allowed = set(ids)
    qids = sorted(
        (q for q, (k, _) in questions.items() if k in allowed),
        key=lambda k: (priority("query", k), k),
    )[:160]
    assert (len(ids), len(qids)) == (10_000, 160)
    assert (
        id_digest(ids)
        == "b0c2d66fa8fc5a893ca2d41ea23e7e670c199be0cd29eafb8041f453e97c52ba"
    )
    assert (
        id_digest(qids[32:])
        == "938488a5aebc49700f920bae7604208cc5db8509650114d2b6ca9a8c2f441cff"
    )
    return ids, qids, [docs[k] for k in ids], [questions[q][1] for q in qids]


def masks(out, ids, qids):
    p = out / "masks.u32"
    with p.open("wb") as f:
        fmt = struct.Struct(f"<{len(ids)}I")
        for q in qids:
            order = sorted(
                range(len(ids)), key=lambda i: (priority("mask", q, ids[i]), ids[i])
            )
            f.write(fmt.pack(*order))
    print(p.name, digest(p), flush=True)


def report(out, stem):
    for ext in ("idx", "f32"):
        p = out / f"{stem}.{ext}"
        print(stem, ext, p.stat().st_size, digest(p), flush=True)


def synth(out, ci):
    ids = list(range(2000 if ci else 20_000))
    qids = list(range(48 if ci else 160))
    dim = 32 if ci else 128
    masks(out, ids, qids)
    row = struct.Struct(f"<{dim}f")
    for family, item_ids in (("query", qids), ("doc", ids)):
        stem = "multi-" + family
        offsets = [0]
        with (out / (stem + ".f32")).open("wb") as f:
            for i in item_ids:
                vec = vector_set(family, i, dim)
                f.write(b"".join(row.pack(*v) for v in vec))
                offsets.append(offsets[-1] + len(vec))
        (out / (stem + ".idx")).write_bytes(struct.pack(f"<{len(offsets)}Q", *offsets))
        report(out, stem)


def encode(model, base, out, families, threads, batch):
    import numpy as np
    import onnxruntime as ort
    from tokenizers import Tokenizer

    repo, rev, weights, sha = MODELS[model]
    folder = base / "models" / model
    root = f"https://huggingface.co/{repo}/resolve/{rev}/"
    print(
        model, weights, acquire(folder / "model.onnx", root + weights, sha), flush=True
    )
    for name in (
        "tokenizer.json",
        "vocab.txt",
        "config.json",
        "special_tokens_map.json",
        "tokenizer_config.json",
    ):
        print(model, name, acquire(folder / name, root + name), flush=True)
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    options.inter_op_num_threads = 1
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.use_deterministic_compute = True
    session = ort.InferenceSession(
        str(folder / "model.onnx"), options, providers=["CPUExecutionProvider"]
    )
    tokenizer = Tokenizer.from_file(str(folder / "tokenizer.json"))
    tokenizer.no_padding()
    tokenizer.no_truncation()
    punctuation = {
        i
        for c in string.punctuation
        for i in tokenizer.encode(c, add_special_tokens=False).ids
    }
    print(
        repo,
        rev,
        "fp32",
        "onnxruntime",
        ort.__version__,
        "numpy",
        np.__version__,
        "threads",
        threads,
        "inputs",
        [(t.name, t.shape) for t in session.get_inputs()],
        "outputs",
        [(t.name, t.shape) for t in session.get_outputs()],
        flush=True,
    )
    for family, texts in families:
        encode_family(session, tokenizer, punctuation, model, out, family, texts, batch)


def encode_family(session, tokenizer, punctuation, model, out, family, texts, batch):
    import numpy as np

    numpy_int = {"tensor(int64)": np.int64, "tensor(int32)": np.int32}
    multi = model == "colbert"
    query = family == "query"
    tok = tokenizer.token_to_id
    stem = ("multi-" if multi else "mrl-") + family
    if multi:
        cap = 32 if query else 180
        front = [tok("[CLS]"), tok("[unused0]" if query else "[unused1]")]
    else:
        cap, front = 512, [tok("[CLS]")]
        texts = [
            ("search_query: " if query else "search_document: ") + s for s in texts
        ]
    token_rows = [
        front + e.ids[: cap - len(front) - 1] + [tok("[SEP]")]
        for e in tokenizer.encode_batch(texts, add_special_tokens=False)
    ]
    # Field rows are indexed by frozen entity ID regardless of inference batch order.
    order = sorted(range(len(token_rows)), key=lambda i: (len(token_rows[i]), i))

    def kept(ids):
        return [
            pos
            for pos, token in enumerate(ids)
            if token not in punctuation and token != 0
        ]

    if not multi:
        counts = [1] * len(token_rows)
    elif query:
        counts = [32] * len(token_rows)
    else:
        counts = [len(kept(row)) for row in token_rows]
    offsets = np.concatenate(([0], np.cumsum(counts))).astype("<u8")
    output = np.memmap(
        out / (stem + ".partial"),
        dtype="<f4",
        mode="w+",
        shape=(int(offsets[-1]), 128 if multi else 768),
    )
    started = time.monotonic()
    for at in range(0, len(order), batch):
        group = order[at : at + batch]
        width = 32 if multi and query else max(len(token_rows[i]) for i in group)
        ids = np.full(
            (len(group), width),
            tok("[MASK]") if multi and query else 0,
            dtype=np.int64,
        )
        mask = np.zeros_like(ids)
        for n, i in enumerate(group):
            length = len(token_rows[i])
            ids[n, :length] = token_rows[i]
            mask[n, :length] = 1
        args = {
            "input_ids": ids,
            "attention_mask": mask,
            "token_type_ids": np.zeros_like(ids),
        }
        hidden_states = session.run(
            None,
            {
                k.name: args[k.name].astype(numpy_int[k.type], copy=False)
                for k in session.get_inputs()
            },
        )[0]
        for n, i in enumerate(group):
            if multi:
                v = hidden_states[n] if query else hidden_states[n, kept(token_rows[i])]
                if v.ndim != 2 or v.shape[-1] != 128:
                    raise ValueError(
                        f"ColBERT graph output is not its projected token matrix: {hidden_states.shape}"
                    )
                norm = np.linalg.norm(v, axis=1, keepdims=True)
                assert np.isfinite(norm).all() and (norm > 0).all()
                v = v / norm
            else:
                if hidden_states.ndim != 3 or hidden_states.shape[-1] != 768:
                    raise ValueError(
                        f"Nomic graph must return token hidden states: {hidden_states.shape}"
                    )
                v = hidden_states[n, : len(token_rows[i])].mean(axis=0)
                v = (v - v.mean()) / np.sqrt(v.var() + np.float32(1e-5))
                v = v / np.linalg.norm(v)
            output[int(offsets[i]) : int(offsets[i + 1])] = v
        if at % (batch * 32) == 0:
            print(
                stem,
                at + len(group),
                "/",
                len(order),
                round(time.monotonic() - started, 1),
                "s",
                flush=True,
            )
    output.flush()
    del output
    (out / (stem + ".partial")).replace(out / (stem + ".f32"))
    offsets.tofile(out / (stem + ".idx"))
    report(out, stem)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, required=True)
    parser.add_argument(
        "--model", choices=["synthetic", "colbert", "nomic"], required=True
    )
    parser.add_argument("--threads", type=int, default=6)
    parser.add_argument("--batch", type=int, default=16)
    parser.add_argument("--profile", choices=["release", "ci"], default="release")
    args = parser.parse_args()
    if args.profile == "ci" and args.model != "synthetic":
        parser.error("the CI corpus is generated offline")
    corpus = "real"
    if args.model == "synthetic":
        corpus = "synthetic-ci" if args.profile == "ci" else "synthetic"
    out = args.base / corpus
    out.mkdir(parents=True, exist_ok=True)
    if args.model == "synthetic":
        synth(out, args.profile == "ci")
    else:
        ids, qids, docs, queries = squad(args.base / "corpus")
        if args.model == "colbert":
            masks(out, ids, qids)
        encode(
            args.model,
            args.base,
            out,
            [("query", queries), ("doc", docs)],
            args.threads,
            args.batch,
        )


if __name__ == "__main__":
    main()
