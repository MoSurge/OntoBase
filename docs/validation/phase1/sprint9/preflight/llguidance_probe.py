"""Probe the official LLGuidance consumer using the v0.1 metamodel test fixture."""

import argparse
import hashlib
from importlib.metadata import metadata
import json
from pathlib import Path
import platform

from llguidance import LLMatcher, LLTokenizer, TokenizerWrapper


ROOT = Path(__file__).resolve().parents[5]
FIXTURE = ROOT / "crates/ontobase-metamodel/tests/fixtures/invoice.schema.json"


class BytesVocabulary:
    """One token per byte and one EOS, with no network tokenizer or model."""

    tokens = [bytes([b]) for b in range(256)] + [b"<eos>"]
    eos_token_id = 256
    bos_token_id = None
    special_token_ids = [eos_token_id]

    def __call__(self, data):
        return list(data.encode("utf-8") if isinstance(data, str) else data)


def json_grammar(schema):
    return "%llguidance {}\nstart: %json " + json.dumps(schema, separators=(",", ":"))


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def expect_compile_error(tokenizer, grammar, needle):
    is_error, messages = LLMatcher.validate_grammar_with_warnings(grammar, tokenizer)
    require(is_error and any(needle in m for m in messages), messages)
    print("expected compile rejection:", messages[0].splitlines()[0])


def check_masks(tokenizer, grammar, cases):
    problems = LLMatcher.validate_grammar_with_warnings(grammar, tokenizer)
    require(problems == (False, []), problems)
    base = LLMatcher(tokenizer, grammar, log_level=0)
    for label, wire, expected in cases:
        matcher = base.deep_copy()
        accepted = True
        for token in [*wire.encode("utf-8"), tokenizer.eos_token]:
            mask = matcher.compute_bitmask()
            if not mask[token // 8] & (1 << (token % 8)):
                accepted = False
                break
            require(matcher.consume_token(token), f"allowed token refused in {label}")
        require(not matcher.is_error(), matcher.get_error())
        require(accepted == expected, f"{label}: expected {expected}, got {accepted}")
        if accepted:
            require(matcher.is_stopped(), f"EOS did not terminate {label}")
        print(f"{label}: {'accepted through EOS' if accepted else 'masked'}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wheel", type=Path, help="also fingerprint the original consumer wheel")
    args = parser.parse_args()
    package = metadata("llguidance")
    require(package["Version"] == "1.9.1", "install llguidance==1.9.1 in the probe environment")
    print("host:", platform.system(), platform.machine(), "CPython", platform.python_version())
    print("llguidance:", package["Version"], "license:", package["License-Expression"])
    if args.wheel:
        with args.wheel.open("rb") as stream:
            print("wheel:", args.wheel.name, hashlib.file_digest(stream, "sha256").hexdigest())

    tokenizer = LLTokenizer(TokenizerWrapper(BytesVocabulary()), slices=[])
    schema = json.loads(FIXTURE.read_text(encoding="utf-8"))
    expect_compile_error(tokenizer, json_grammar(schema), "uniqueItems")
    # Test the decoder/transaction boundary on this known fixture only.
    # Duplicate array members must be diagnosed on the original input before interning.
    for field in schema["anyOf"][0]["properties"].values():
        require(field.pop("uniqueItems") is True, "fixture uniqueness constraint missing")

    def wire(rank=None, **extra):
        obj = {'code"': ["C"], **extra}
        if rank is not None:
            obj["rank"] = rank
        return json.dumps(obj, separators=(",", ":"))

    check_masks(tokenizer, json_grammar(schema), [
        ("escaped enum", json.dumps({'code"': ['A"B']}), True),
        ("numeric endpoints", wire([-5, 12]), True),
        ("unknown predicate", wire(rogue=[1]), False),
        ("wrong item type", wire(["1"]), False),
        ("out-of-range number", wire([13]), False),
        ("array length", wire([1, 2, 3]), False),
        ("missing required property", "{}", False),
        ("unfinished object at EOS", wire()[:-1], False),
        ("duplicate array values requiring host check", wire([1, 1]), True),
        ("reverse object-key order", json.dumps({"rank": [0], 'code"': ["C"]}), False),
    ])

    lo, hi = -(2**63), 2**63 - 1
    expect_compile_error(tokenizer, json_grammar({"type": "integer", "minimum": lo, "maximum": hi}),
                         "Failed to generate regex for integer range")
    # Two narrow intervals authenticate the native Lark digit-rule alternative at both extremes.
    # This checkpoint does not implement the full Rust exporter.
    edges = '%llguidance {}\nstart: "922337203685477580" /[0-7]/ | "-922337203685477580" /[0-8]/'
    check_masks(tokenizer, edges, [(str(n), str(n), lo <= n <= hi) for n in (lo - 1, lo, hi, hi + 1)])
    print("PASS: two expected compiler diagnostics and 14 token-mask cases")


if __name__ == "__main__":
    main()
