"""Optional wall-clock observer for the unchanged Sprint 15 raw benchmark."""
import hashlib
import json
import os
from pathlib import Path
import sys
import time


def observe(frame, event, result):
    if frame.f_code.co_name != "generate" or Path(frame.f_code.co_filename).resolve() != benchmark:
        return
    if event == "call":
        starts[id(frame)] = time.perf_counter_ns()
    elif event == "return" and isinstance(result, dict):
        elapsed = time.perf_counter_ns() - starts.pop(id(frame))
        row = frame.f_locals["row"]
        completion = frame.f_locals["completion"]
        fields = {
            "case": row["case"], "method": row["method"], "elapsed_ns": elapsed,
            "prompt_sha256": hashlib.sha256(row["prompt"].encode()).hexdigest(),
            "raw_sha256": hashlib.sha256(result["raw"].encode()).hexdigest(),
            "completion_tokens": completion["usage"]["completion_tokens"],
            "prompt_tokens": completion["usage"]["prompt_tokens"],
            "finish_reason": completion["choices"][0]["finish_reason"],
        }
        with Path(output).open("a", encoding="utf-8", newline="\n") as stream:
            stream.write(json.dumps(fields, separators=(",", ":")) + "\n")


output = os.environ.get("ONTOBASE_QA_TIMINGS")
if output and sys.argv and Path(sys.argv[0]).name == "grounded_qa.py":
    benchmark = Path(sys.argv[0]).resolve()
    starts = {}
    sys.setprofile(observe)
