"""Create a disposable, full-workspace dependency probe at the approved merge."""

import argparse
import io
from pathlib import Path
import shutil
import subprocess
import tarfile


BASELINE = "abd3da2c31f9e074b02440e621856ee33c423d7e"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("route", choices=("cold", "warm"))
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    here = Path(__file__).resolve().parent
    repo = subprocess.check_output(
        ["git", "-C", str(here), "rev-parse", "--show-toplevel"], text=True
    ).strip()
    source = here / args.route
    dest = args.destination.resolve()
    dest.mkdir(parents=True, exist_ok=False)
    archive = subprocess.check_output([
        "git", "-C", repo, "archive", "--format=tar", BASELINE,
        "Cargo.toml", "Cargo.lock", "deny.toml", "crates",
    ])
    with tarfile.open(fileobj=io.BytesIO(archive)) as tree:
        tree.extractall(dest, filter="data")
    manifest = dest / "Cargo.toml"
    original = manifest.read_text(encoding="utf-8")
    if original.count("members = [") != 1:
        raise ValueError("expected one workspace member list at pinned baseline")
    manifest.write_text(
        original.replace("members = [", 'members = [\n    "probe",', 1),
        encoding="utf-8",
    )
    probe = dest / "probe"
    probe.mkdir()
    shutil.copyfile(source / "Cargo.toml", probe / "Cargo.toml")
    shutil.copytree(source / "src", probe / "src")
    reviewed_lock = source / "probe.lock"
    if reviewed_lock.exists():
        shutil.copyfile(reviewed_lock, dest / "Cargo.lock")
    print(f"baseline={BASELINE} route={args.route} workspace={dest}")


if __name__ == "__main__":
    main()
