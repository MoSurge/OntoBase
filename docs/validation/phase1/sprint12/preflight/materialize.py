"""Prepare a private probe workspace from an exact baseline commit and its lock."""
import argparse
import io
from pathlib import Path
import shutil
import subprocess
import tarfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["combined", "columnar"])
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    destination = args.destination.resolve()
    destination.mkdir(parents=True, exist_ok=False)
    here = Path(__file__).resolve().parent
    repo = subprocess.check_output(["git", "-C", str(here), "rev-parse", "--show-toplevel"], text=True).strip()
    archive = subprocess.check_output([
        "git", "-C", repo, "archive", "--format=tar", "fe1e0f4",
        "Cargo.toml", "Cargo.lock", "deny.toml", "crates",
    ])
    with tarfile.open(fileobj=io.BytesIO(archive)) as files:
        files.extractall(destination, filter="data")
    manifest = destination / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace("members = [", 'members = [\n    "probe",', 1))
    probe = destination / "probe"
    (probe / "src").mkdir(parents=True)
    deps = (here / "combined.toml").read_text()
    if args.mode == "columnar":
        deps = "\n".join(line for line in deps.splitlines() if not line.startswith(("vortex =", "iceberg ="))) + "\n"
    (probe / "Cargo.toml").write_text(deps)
    shutil.copyfile(here / "parquet_io.rs", probe / "src" / "main.rs")


if __name__ == "__main__":
    main()
