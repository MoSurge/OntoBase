"""Run mypy against a source-free consumer of an installed OntoBase wheel."""
import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile


POSITIVE = """from pathlib import Path
from typing import Any, assert_type
from ontobase import OntoBase, AsyncOntoBase
from ontobase import _native, __version__

assert_type(__version__, str)
assert_type(_native.__version__, str)

def sync(db_path: Path) -> None:
    with OntoBase.open(db_path, tenant=3) as db:
        epoch = assert_type(db.write([], expected_head=0), int)
        s = db.snapshot(commit=epoch, valid_at=0)
        assert_type(s.commit, int)
        assert_type(s.query("gql", "MATCH (a) RETURN a"), dict[str, Any])
        assert_type(s.import_rdf(b"", format="nt", key="demo"), dict[str, Any])
        assert_type(s.export_rdf(format="turtle"), dict[str, Any])
        assert_type(s.sparql("ASK {}", consistency_view="authorized_domain"), dict[str, Any])
        assert_type(s.query("gql", "query", consistency_view="global"), dict[str, Any])
        assert_type(s.explain("a", "p", {"node": "b"}), dict[str, Any] | None)
        with s.decision(host_event=db.independent_host_event()) as d:
            assert_type(d.ground({"text": "text"}), dict[str, Any])
            assert_type(d.invoke("ack", "node", {}, "key"), dict[str, Any])
    cancel = _native.Cancellation()
    cancel.cancel()

async def async_case() -> None:
    async with AsyncOntoBase.open("db", namespace="default") as db:
        epoch = assert_type(await db.write([]), int)
        view = await db.snapshot(commit=epoch, valid_at=1)
        assert_type(await view.query("pgq", "query"), dict[str, Any])
        assert_type(await view.import_rdf(b"", format="nt", key="demo"), dict[str, Any])
        assert_type(await view.export_rdf(format="jsonld", consistency_view="authorized_domain"), dict[str, Any])
        assert_type(await view.sparql("ASK {}"), dict[str, Any])
        assert_type(await view.explain("a", "p", {"node": "b"}), dict[str, Any] | None)
        async with await view.decision() as d:
            assert_type(await d.ground({"text": "text"}), dict[str, Any])
"""
NEGATIVE = """from ontobase import AsyncOntoBase, OntoBase, _native
db = OntoBase.open("db", tenant="wrong")
db.wait_entailed("bad epoch")
db.snapshot(valid_at=0).query("gql", 42)
AsyncOntoBase.open("db", not_an_option=True)
db.snapshot().import_rdf("not bytes", format="nt", key="k")
db.snapshot().export_rdf(format=42)
db.snapshot().sparql(b"text")
db.snapshot().sparql("ASK {}", consistency_view="invalid")
bad_version: int = _native.__version__
_native.Origin()
"""
# Origin.__new__ returns Never. Keep its negative case last so mypy visits every assignment.
# A failure on an unrelated import or an untyped library cannot satisfy these rows.
EXPECTED = {2: "arg-type", 3: "arg-type", 4: "arg-type", 5: "call-arg", 6: "arg-type", 7: "arg-type", 8: "arg-type", 9: "arg-type", 10: "assignment", 11: "call-arg"}


def verify(python, expected_prefix):
    # CPython identifies a venv by the launcher path, even when it links to the base binary.
    python = python.absolute()
    with tempfile.TemporaryDirectory(prefix="ontobase-mypy-") as directory:
        work = Path(directory)
        env = dict(os.environ)
        for key in ("PYTHONPATH", "MYPYPATH"):
            env.pop(key, None)
        minor, prefix = subprocess.check_output(
            [python, "-I", "-c", "import sys; print('%d.%d' % sys.version_info[:2]); print(sys.prefix)"],
            cwd=work, env=env, text=True,
        ).splitlines()
        if expected_prefix is not None and not Path(prefix).samefile(expected_prefix):
            raise ValueError(f"mypy target interpreter uses {prefix}; expected {expected_prefix}")
        print(f"mypy target={python} prefix={prefix}", flush=True)
        for name, source in (("positive", POSITIVE), ("negative", NEGATIVE)):
            script = work / (name + ".py")
            script.write_text(source, encoding="utf-8")
            cmd = [sys.executable, "-I", "-m", "mypy", "--strict", "--show-error-codes",
                   "--no-error-summary", "--no-pretty", "--no-color-output",
                   "--python-executable", python, "--python-version", minor, "--cache-dir", str(work / "cache"), script.name]
            result = subprocess.run(cmd, cwd=work, env=env, capture_output=True, text=True)
            print(name, result.stdout, result.stderr, f"exit={result.returncode}", flush=True)
            errors = [line for line in result.stdout.splitlines() if ": error:" in line]
            if name == "positive":
                if result.returncode != 0 or errors:
                    raise AssertionError("typed consumer failed")
            else:
                observed = {int(line.split(":")[1]): line.rstrip().rsplit("[", 1)[-1].rstrip("]")
                            for line in errors if line.startswith("negative.py:")}
                if result.returncode != 1 or len(errors) != len(EXPECTED) or observed != EXPECTED:
                    raise AssertionError(f"negative diagnostics: {observed}")
    print(f"static consumer accepted; expected diagnostics {len(EXPECTED)}/{len(EXPECTED)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", type=Path, required=True, help="Python with the final wheel installed")
    parser.add_argument("--expect-prefix", type=Path, help="Require the target Python to use this environment")
    options = parser.parse_args()
    verify(options.python, options.expect_prefix)
