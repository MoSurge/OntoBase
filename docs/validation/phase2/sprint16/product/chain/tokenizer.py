"""Offline tokenizer from the archived wheel + the exact Qwen 2.5 1.5B GGUF.
The vocabulary is checked against recorded token counts from other Qwen sizes.
No weights are executed. No network or installation into the host Python."""
import ctypes
from pathlib import Path
import sys
from zipfile import ZipFile
import json
from native import TMP, sha


class Tokenizer:
    def __init__(self, archive):
        asset = archive/"OntoBase-paper-assets/sprint15-qa"
        model = asset/"pinned/qwen2.5-1.5b-instruct-q4_k_m.gguf"
        wheel = asset/"llama_cpp_python-0.3.19-cp313-cp313-win_amd64.whl"
        assert sha(model) == "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e"
        assert sha(wheel) == "a7ff33fd7f76f4d747f13e032c66747c3c8b05b4ea185609c6b133032ec7249a"
        folder = TMP/"vocab"
        folder.mkdir(exist_ok=True, parents=True)
        with ZipFile(wheel) as zipfile:
            for name in zipfile.namelist():
                if name in ("llama_cpp/llama_cpp.py","llama_cpp/_ctypes_extensions.py") or name.startswith("llama_cpp/lib/"):
                    zipfile.extract(name, folder)
        sys.path.insert(0, str(folder))
        import llama_cpp.llama_cpp as ll
        ll.llama_backend_init()
        params = ll.llama_model_default_params()
        params.vocab_only = True
        params.n_gpu_layers = 0
        self.ll = ll
        self.model = ll.llama_model_load_from_file(str(model).encode(), params)
        assert self.model
        self.vocab = ll.llama_model_get_vocab(self.model)
        self.space = (ll.llama_token * 8192)()

    def __call__(self, text):
        raw = text.encode()
        size = self.ll.llama_tokenize(self.vocab, raw, len(raw), self.space, len(self.space), False, False)
        assert size > 0
        return size

    def close(self):
        self.ll.llama_model_free(self.model)
        self.ll.llama_backend_free()


def check(tok, stage):
    counts = {}
    for file in sorted((stage/"raw").glob("ontobench-q*.jsonl")):
        for line in file.read_bytes().splitlines():
            row = json.loads(line)
            if row["system"]=="ontobase" and row["protocol"]=="chat_gbnf":
                assert tok(row["context"]) == row["context_tokens"] <= row["budget"]
                key = row["model"]
                counts[key] = counts.get(key,0)+1
    assert counts == {"q15":280, "q7":440, "q14":280, "q32":440}
    return counts


if __name__ == "__main__":
    root = Path("../Archive").resolve()
    ll = Tokenizer(root)
    try:
        print(check(ll, root/"OntoBase-paper-experiments/baremetal-stage2"))
    finally:
        ll.close()
