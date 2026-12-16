"""Check a Windows wheel evidence directory without needing the original virtual environments."""
import argparse
import json
from pathlib import Path
import re


def check(root):
    if not __debug__:
        raise RuntimeError("enable Python assertions")
    data = json.loads((root/"checks.json").read_bytes())
    version = data["version"]
    assert data["platform"] == "win_amd64" and data["candidate"] and data["profile"] == "release"
    artifacts = data["artifacts"]
    wheel = f"ontobase-{version}-cp310-abi3-win_amd64.whl"
    assert set(artifacts) == {wheel, "ontobase.exe"}
    assert all(info["bytes"] > 0 and re.fullmatch("[a-f0-9]{64}",info["sha256"])
               for info in artifacts.values())
    assert data["record_checked"] > 0
    assert data["tools"] == {"twine":"7.0.0","mypy":"2.4.1","readme-renderer":"44.0"}
    checks = {"twine","readme"} | {f"cp3.{i}" for i in range(11,16)}
    assert data["checks"] == dict.fromkeys(checks,0)
    for key in sorted(checks):
        text = (root/f"{key}.txt").read_text(encoding="utf-8")
        assert text.strip().endswith("exit=0")
        if key == "twine":
            # Twine wraps long paths at the terminal width.
            assert "PASSED" in text and wheel in re.sub(r"\s+", "", text)
        elif key == "readme":
            assert "markdown_rendered=true" in text
        else:
            for name,info in artifacts.items():
                assert f"{name} sha256={info['sha256']}" in text
            assert "package/native/metadata/build: " + " ".join([version]*4) in text
            assert f"--python-version {key[2:]}" in text or f"\n{key[2:]}." in text
            assert "static consumer accepted" in text and "expected diagnostics 10/10" in text
            assert "RDF lexical variants=2 formats=3" in text
            assert "synchronous GIL release" in text and "asyncio cancellation" in text
            for prefix in ("rdf","bundle"):
                assert f"{prefix}_cancel_before_publish=0_commits {prefix}_cancel_after_publish=original_receipt" in text
            assert "source_removed=1" in text and "differences=0" in text
            assert "cell_exit=0" in text
    print(f"Windows {version} 5/5 regular CPython, PEP 561, W3C, versions, GIL, publish boundaries, "
          "source-free restore, consistent SHA-256 logs, wheel metadata and README passed")


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("folder",type=Path)
    check(p.parse_args().folder)
