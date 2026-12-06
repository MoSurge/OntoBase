"""Shared data builders from the public, tested five-minute scenario."""
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "quickstart"))
import scenario
import phase1

WASM = ROOT / "crates/ontobase-cli-sdk/tests/fixtures/receipt.wasm"


def display(value):
    print(json.dumps(value, ensure_ascii=False, indent=2))


def ensure_assertions():
    if not __debug__:
        raise RuntimeError("Run these checked examples without python -O")
