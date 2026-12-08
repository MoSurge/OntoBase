"""Receives both actual Rust grammar exports on stdin from the release test."""

from importlib.metadata import version
import hashlib
import json
from pathlib import Path
import platform
import random
import sys

from llguidance import LLMatcher, LLTokenizer, TokenizerWrapper

sys.path.insert(0, str(Path(__file__).with_name("preflight")))
from llguidance_probe import BytesVocabulary, check_masks, require


def compact(fields):
    return json.dumps(fields, ensure_ascii=False, separators=(",", ":"))


def main():
    require(version("llguidance") == "1.9.1", "expected the pinned official consumer")
    grammars = json.load(sys.stdin)
    tokenizer = LLTokenizer(TokenizerWrapper(BytesVocabulary()), slices=[])
    print("consumer:", version("llguidance"), platform.system(), "CPython", platform.python_version())
    for name, text in grammars.items():
        print(name, "Rust export SHA256", hashlib.sha256(text.encode()).hexdigest())
    check_masks(tokenizer, grammars["invoice"], [
        ("escaped name and enum", compact({'code"': ['A"B']}), True),
        ("bounded signed pair", compact({'code"': ['C'], 'rank': [-5, 12]}), True),
        ("undeclared field", compact({'code"': ['C'], 'typo': [0]}), False),
        ("missing required field", "{}", False),
        ("bad enum", compact({'code"': ['Other']}), False),
        ("premature EOS", compact({'code"': ['C']})[:-1], False),
        ("rank below limit", compact({'code"': ['C'], 'rank': [-6]}), False),
        ("rank above limit", compact({'code"': ['C'], 'rank': [13]}), False),
        ("rank cardinality exceeded", compact({'code"': ['C'], 'rank': [0, 1, 2]}), False),
        ("duplicate rank, checked by host", compact({'code"': ['C'], 'rank': [1, 1]}), True),
    ])
    lo, hi = -(2**63), 2**63 - 1
    check_masks(tokenizer, grammars["scalars"], [
        ("all native scalar types", compact({
            "count": [lo, hi], "instant": [lo, hi], "money": ["123"],
            "peer": ["0200000000000001"], "score": [-0.25], "signal": [True],
            "text": ['原文 / "quoted"'],
        }), True),
        ("unsigned integer overflow", compact({"count": [hi + 1]}), False),
        ("negative time overflow", compact({"instant": [lo - 1]}), False),
        ("coefficient above 38 digits", compact({"money": ["1" + "0"*38]}), False),
        ("invalid node tag", compact({"peer": ["ff00000000000000"]}), False),
        ("integer supplied as string", compact({"count": ["42"]}), False),
    ])

    # Compare 19 powers-of-ten transitions, both i64 boundaries and independent
    # uniformly drawn signed 65-bit inputs with Python's arbitrary-size integers.
    rng = random.Random(42)
    integers = {lo - 1, lo, lo + 1, hi - 1, hi, hi + 1, 0}
    for exponent in range(20):
        for sign in (-1, 1):
            integers.update(sign * 10**exponent + delta for delta in (-1, 0, 1))
    integers.update(rng.randrange(2*lo, 2*hi + 1) for _ in range(512))
    base = LLMatcher(tokenizer, grammars["scalars"], log_level=0)
    checked = 0
    for number in sorted(integers):
        for field in ("count", "instant"):
            payload = compact({field: [number]}).encode()
            matcher = base.deep_copy()
            # validate_tokens counts the longest accepted prefix including EOS.
            tokens = [*payload, tokenizer.eos_token]
            accepted = matcher.validate_tokens(tokens) == len(tokens)
            require(accepted == (lo <= number <= hi), f"range mismatch for {field} {number}")
            checked += 1
    print(f"seed=42 i64/timestamp comparisons={checked} differences=0")
    print("PASS: two native Rust exports, zero consumer warnings, 16 token-mask/EOS cases")


if __name__ == "__main__":
    main()
