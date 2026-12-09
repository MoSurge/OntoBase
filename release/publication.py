"""Validate release refs, immutable asset handoffs and registry retries."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import tempfile
import subprocess
import time
import tomllib
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
METADATA = {"THIRD-PARTY-NOTICES.txt", "RUST-STDLIB-NOTICES.html", "sbom.cdx.json", "SHA256SUMS", "manifest.json"}
VERSION = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
CHANNELS = {"testpypi": "https://test.pypi.org", "pypi": "https://pypi.org"}


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def release_notes(version):
    contents = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    matches = re.findall(r"^## v" + re.escape(version) + r" \(\d{4}-\d{2}-\d{2}\)\s*\n(.*?)(?=^## |\Z)", contents, re.M | re.S)
    if len(matches) != 1 or not matches[0].strip():
        raise ValueError("Expected one dated CHANGELOG section matching the stable tag")
    return re.sub(r"\]\((?![a-zA-Z]+:|#|/)([^)]+)\)",
                  lambda m: f"](https://github.com/MoSurge/OntoBase/blob/v{version}/{m[1].removeprefix('./')})",
                  matches[0].strip())


def output(name, value):
    print(f"{name}={value}")
    if os.getenv("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
            print(f"{name}={value}", file=f)


def check_ref(event, ref, dry, channel, sha):
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]
    python = tomllib.loads((ROOT / "crates/ontobase-python/pyproject.toml").read_text(encoding="utf-8"))["project"]
    version = workspace["version"]
    head = git("rev-parse", "HEAD")
    if version != python["version"] or not re.fullmatch(VERSION, version) or git("rev-parse", sha + "^{commit}") != head:
        raise ValueError("Version or checked-out event commit mismatch")
    if event == "workflow_dispatch" and dry == "true":
        status = "release-candidate"
    elif event == "push" and ref == "refs/tags/v" + version:
        release_notes(version)
        if git("rev-parse", ref + "^{commit}") != head:
            raise ValueError("Tag moved away from the event commit")
        subprocess.run(["git", "merge-base", "--is-ancestor", head, "origin/main"], check=True, cwd=ROOT)
        protection = subprocess.check_output(["gh", "api", "repos/{owner}/{repo}/branches/main", "--jq", ".protected"], text=True).strip()
        if protection != "true" or channel not in CHANNELS:
            raise ValueError("A protected main and an approved package channel are required")
        status = "released"
    else:
        raise ValueError("Only read-only dry runs and exact stable release tags are accepted")
    for key, value in (("commit", head), ("version", version), ("status", status)):
        output(key, value)


def inventory(folder, version, commit, status):
    manifest = json.loads((folder / "manifest.json").read_bytes())
    if (manifest["version"], manifest["engine_revision"], manifest["status"]) != (version, commit, status):
        raise ValueError("Manifest is bound to a different release")
    wanted = {"ontobase-x86_64-pc-windows-msvc.exe", "ontobase-x86_64-unknown-linux-gnu",
              f"ontobase-{version}-cp310-abi3-win_amd64.whl", f"ontobase-{version}-cp310-abi3-manylinux_2_28_x86_64.whl"}
    if len(manifest["artifacts"]) != 4 or {item["name"] for item in manifest["artifacts"]} != wanted:
        raise ValueError("Expected two specific CLIs and two specific wheels")
    if {p.name for p in folder.iterdir()} != wanted | METADATA:
        raise ValueError("Release handoff must contain exactly nine assets")
    all_hashes = {}
    for path in sorted(folder.iterdir()):
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"Non-regular asset {path.name}")
        with path.open("rb") as stream:
            all_hashes[path.name] = hashlib.file_digest(stream, "sha256").hexdigest()
    sums = (folder / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    if sorted(sums) != sorted(f"{all_hashes[n]}  {n}" for n in wanted):
        raise ValueError("SHA256SUMS differs from the four asset bytes")
    for item in manifest["artifacts"]:
        n = item["name"]
        if all_hashes[n] != item["sha256"] or (folder / n).stat().st_size != item["bytes"]:
            raise ValueError(f"Manifest integrity error: {n}")
    return all_hashes


def platform_digest(items, platform):
    rows = [item for item in items if item["platform"] == platform]
    if len(rows) != 2 or {item["kind"] for item in rows} != {"cli", "wheel"}:
        raise ValueError(f"Invalid tested asset set for {platform}")
    return hashlib.sha256(json.dumps(sorted(rows, key=lambda row: row["name"]),
                                     sort_keys=True).encode()).hexdigest()


def compare_tested(args):
    full = json.loads((args.folder / "manifest.json").read_bytes())
    for platform, expected in (("windows-x86_64", args.windows), ("linux-x86_64", args.linux)):
        if platform_digest(full["artifacts"], platform) != expected:
            raise ValueError(f"Assembled assets differ from the tested {platform} bytes")
    print("4/4 assembled artifact names, byte lengths and SHA-256 match the platform test inventories")


def handoff(args):
    values = inventory(args.folder, args.version, args.commit, args.status)
    digest = hashlib.sha256(json.dumps(values, sort_keys=True).encode()).hexdigest()
    if args.expected is not None and args.expected != digest:
        raise ValueError("Release byte set differs from the tested handoff")
    output("asset_digest", digest)
    return values


def remote_json(url):
    try:
        with urllib.request.urlopen(url, timeout=40) as reply:
            return json.load(reply)
    except urllib.error.HTTPError as err:
        if err.code == 404:
            return None
        raise


def verify_remote_tag(repo, tag, commit):
    def fetch(path):
        return json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/git/{path}"], text=True))
    obj = fetch(f"ref/tags/{tag}")["object"]
    while obj["type"] == "tag":
        obj = fetch("tags/" + obj["sha"])["object"]
    if obj["type"] != "commit" or obj["sha"] != commit:
        raise ValueError("Published tag moved")


def prepare_pypi(args):
    hashes = handoff(args)
    verify_remote_tag(os.environ["GITHUB_REPOSITORY"], "v" + args.version, args.commit)
    channel = CHANNELS[args.channel]
    response = remote_json(f"{channel}/pypi/ontobase/{args.version}/json")
    remote = {entry["filename"]: entry["digests"]["sha256"] for entry in response["urls"]} if response else {}
    wheels = {name: value for name, value in hashes.items() if name.endswith(".whl")}
    if any(wheels.get(name) != value for name, value in remote.items()):
        raise ValueError("Registry contains an unexpected release file or digest")
    args.pending.mkdir(parents=True, exist_ok=False)
    for name in sorted(wheels.keys() - remote.keys()):
        shutil.copyfile(args.folder / name, args.pending / name)
    output("pending", str(len(wheels.keys() - remote.keys())))


def github(args):
    hashes = handoff(args)
    tag = "v" + args.version
    repo = os.environ["GITHUB_REPOSITORY"]

    def gh(*argv):
        return subprocess.check_output(["gh", *argv], text=True).strip()

    def get():
        result = subprocess.run(["gh", "api", f"repos/{repo}/releases/tags/{tag}"], text=True, capture_output=True)
        if result.returncode == 0:
            return json.loads(result.stdout)
        if "(HTTP 404)" in result.stderr:
            pages = json.loads(gh("api", "--paginate", "--slurp", f"repos/{repo}/releases?per_page=100"))
            drafts = [r for page in pages for r in page if r["draft"] and r["tag_name"] == tag]
            if len(drafts) > 1:
                raise ValueError("Multiple release drafts for the same tag")
            return drafts[0] if drafts else None
        raise RuntimeError(result.stderr)

    def verify(rel):
        if (rel.get("tag_name") != tag or rel.get("prerelease") is not False
                or not isinstance(rel.get("draft"), bool) or not isinstance(rel.get("body"), str)
                or rel["body"].replace("\r\n", "\n").strip() != release_notes(args.version)):
            raise ValueError("Existing release metadata differs")
        names = set()
        for asset in rel["assets"]:
            name = asset.get("name")
            if (name not in hashes or name in names or asset.get("state") != "uploaded"
                    or asset.get("digest") != "sha256:" + hashes[name]):
                raise ValueError(f"Unexpected existing GitHub asset: {name}")
            names.add(name)
        return names

    def read_after_write(operation, *, require_all=False, require_public=False):
        # Only visibility can lag. Validate every visible record before deciding to wait.
        for attempt in range(10):
            if attempt:
                time.sleep(1)
            rel = get()
            if rel is None:
                continue
            names = verify(rel)
            if require_all and names != hashes.keys():
                continue
            if require_public and rel["draft"]:
                continue
            return rel, names
        raise RuntimeError(f"GitHub release {tag} did not reflect {operation} after 10 reads")

    verify_remote_tag(repo, tag, args.commit)
    rel = get()
    if rel is None:
        with tempfile.TemporaryDirectory() as temp:
            notes = Path(temp) / "notes.md"
            notes.write_text(release_notes(args.version) + "\n", encoding="utf-8")
            gh("release", "create", tag, "--repo", repo, "--verify-tag", "--draft", "--title", tag, "--notes-file", str(notes))
        rel, existing = read_after_write("draft creation")
    else:
        existing = verify(rel)
    if existing != hashes.keys():
        if not rel["draft"]:
            raise ValueError("Published release is incomplete")
        gh("release", "upload", tag, "--repo", repo, *(str(args.folder / n) for n in sorted(hashes.keys() - existing)))
        rel, _ = read_after_write("asset upload", require_all=True)
    if rel["draft"]:
        gh("release", "edit", tag, "--repo", repo, "--draft=false", "--latest")
        rel, _ = read_after_write("publication", require_all=True, require_public=True)
    print(rel["html_url"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    ref_parser = sub.add_parser("ref")
    for opt in ("event", "ref", "sha", "dry", "channel"):
        ref_parser.add_argument("--"+opt, required=True)
    receipt = sub.add_parser("receipt")
    receipt.add_argument("--manifest", type=Path, required=True)
    receipt.add_argument("--platform", choices=["windows-x86_64", "linux-x86_64"], required=True)
    compare = sub.add_parser("compare-tested")
    compare.add_argument("--folder", type=Path, required=True)
    compare.add_argument("--windows", required=True)
    compare.add_argument("--linux", required=True)
    for name in ("verify", "github", "pypi"):
        p = sub.add_parser(name)
        p.add_argument("--folder", type=Path, required=True)
        for opt in ("version", "commit", "status"):
            p.add_argument("--"+opt, required=True)
        p.add_argument("--expected", required=name != "verify")
        if name == "pypi":
            p.add_argument("--channel", required=True, choices=CHANNELS)
            p.add_argument("--pending", required=True, type=Path)
    args = parser.parse_args()
    if args.action == "ref":
        check_ref(args.event, args.ref, args.dry, args.channel, args.sha)
    elif args.action == "receipt":
        output("tested", platform_digest(json.loads(args.manifest.read_bytes())["artifacts"], args.platform))
    elif args.action == "compare-tested":
        compare_tested(args)
    elif args.action == "github":
        github(args)
    elif args.action == "pypi":
        prepare_pypi(args)
    else:
        handoff(args)
