"""Validate the Sprint 10 first-review inputs using only Python 3.11+ stdlib."""

from hashlib import sha256
from pathlib import Path
import tomllib


ROOT = Path(__file__).resolve().parents[5]
TEXT_DIGESTS = {
    "Cargo.lock": "4db5e7770dddacb3b4947a474c2bb0ae9a30641356747dae4aa742852c96075c",
    "deny.toml": "f7a2663c8a63165671773c51577c7abafcb6843048d6f0f10de72ba9745775c1",
}
FIXTURES = {
    "crates/ontobase-segment/tests/fixtures/sprint3-3546e78-graph.oseg": (
        1509, "9840c047f143409bc537a3e946480da8b0d9351e5ce6439b1b992bc66c17e67c"
    ),
    "crates/ontobase-segment/src/vector/fixtures/c993a8a-multifield.oseg": (
        2912, "d8d155fe32e1e6c4824db2677625b6f392f2b9e0e3659bab45f2a07590631458"
    ),
}


def check(name, actual, expected):
    if actual != expected:
        raise SystemExit(f"{name}: got {actual}, expected {expected}")
    print(f"{name}: {actual}")


def main():
    # Compare Git's canonical LF text across CRLF/LF checkouts. The binary
    # fixtures are hashed exactly as opened, including padding.
    for name, expected in TEXT_DIGESTS.items():
        contents = (ROOT / name).read_bytes().replace(b"\r\n", b"\n")
        check(f"{name} SHA256 (LF)", sha256(contents).hexdigest(), expected)
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    check("lock packages", len(packages), 425)
    check("registry packages", sum(p.get("source", "").startswith("registry+") for p in packages), 414)
    for name, (size, digest) in FIXTURES.items():
        contents = (ROOT / name).read_bytes()
        check(f"{name} bytes", len(contents), size)
        check(f"{name} SHA256 (binary)", sha256(contents).hexdigest(), digest)


if __name__ == "__main__":
    main()
