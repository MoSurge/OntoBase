"""Collect source, copyright and license notices from the locked Cargo packages."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tomllib


ROOT = Path(__file__).resolve().parents[1]
NOTICE = re.compile(r"^(?:LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|PATENTS|AUTHORS|UNLICENSE)(?:[._-]|$)", re.I)


def read(path):
    return path.read_text(encoding="utf-8-sig").replace("\r\n", "\n").rstrip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--zig-root", type=Path, help="Zig distribution used for the Linux linker")
    parser.add_argument("--rust-toolchain", default="1.90.0")
    parser.add_argument("--status", choices=("release-candidate", "released"), default="release-candidate")
    args = parser.parse_args()
    args.output.mkdir(exist_ok=True, parents=True)
    sysroot = Path(subprocess.check_output(["rustc", "+" + args.rust_toolchain, "--print", "sysroot"], text=True).strip())
    rust_docs = sysroot / "share/doc/rust"
    meta = json.loads(subprocess.check_output(
        ["cargo", "+" + args.rust_toolchain, "metadata", "--locked", "--all-features", "--format-version", "1"],
        cwd=ROOT,
    ))
    crates = sorted((p for p in meta["packages"] if p["source"]), key=lambda p: (p["name"], p["version"]))
    locked = {(p["name"], p["version"]): p["checksum"] for p in
              tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"] if "checksum" in p}
    if {(p["name"], p["version"]) for p in crates} != locked.keys():
        raise ValueError("Cargo metadata and registry lockfile inventory differ")
    roots = {p["name"]: Path(p["manifest_path"]).parent for p in crates}
    texts = {}

    def reference(path):
        content = read(path)
        digest = hashlib.sha256(content.encode()).hexdigest()
        texts[digest] = content
        return digest

    release_version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    label = " release candidate" if args.status == "release-candidate" else ""
    subject = "The RC" if args.status == "release-candidate" else "This release"
    rows = [
        f"OntoBase v{release_version}{label} · Third-party notices",
        "",
        "This inventory covers the entire Cargo.lock, including development tools and",
        "target-specific alternatives. An entry does not imply linkage into every artifact.",
        "Package URLs identify the exact corresponding sources. Each checksum is the",
        "Cargo checksum of that source archive. SPDX expressions are quoted as published.",
        "For packages offering GPL/LGPL as an alternative, this distribution uses the",
        "offered Apache-2.0 or MIT option. Source files remain under their upstream terms.",
        "Matching notice text is printed once and referenced by its SHA-256 below.",
        "Distribute this notice, LICENSE and the accompanying Rust library notices with",
        f"the binaries and wheels. {subject} uses unmodified crates.io source archives.",
        "",
    ]
    for pkg in crates:
        name, version = pkg["name"], pkg["version"]
        folder = Path(pkg["manifest_path"]).parent
        files = sorted(p for p in folder.rglob("*") if p.is_file() and
                       (NOTICE.match(p.name) or p.parent.name.upper() == "LICENSES") and
                       p.suffix.lower() not in (".rs", ".c", ".h", ".toml", ".py", ".sh", ".js"))
        if pkg["license_file"]:
            files.append(folder / pkg["license_file"])
        labels = [(p.relative_to(folder).as_posix(), p) for p in files]
        if not any("licen" in label.lower() or "copying" in label.lower() for label, _ in labels):
            # Workspace crates sometimes omit their shared root LICENSE in the .crate file.
            if name.startswith(("wasmtime-", "cranelift-", "pulley-")):
                labels.append(("shared Wasmtime workspace LICENSE", roots["wasmtime"] / "LICENSE"))
            elif name.startswith("egglog-"):
                labels.append(("shared egglog workspace LICENSE", roots["egglog"] / "LICENSE"))
            elif name.startswith("tantivy-") or name == "ownedbytes":
                labels.append(("shared Tantivy workspace LICENSE", roots["tantivy"] / "LICENSE"))
            elif "Apache-2.0" in pkg["license"]:
                labels.append(("Apache-2.0 terms (declared upstream option)", rust_docs / "licenses/Apache-2.0.txt"))
            else:
                raise ValueError(f"Review missing license text for {name}@{version}")
        rows.extend([f"{name} {version} | {pkg['license']}",
                     f"  https://static.crates.io/crates/{name}/{name}-{version}.crate",
                     f"  Source archive SHA-256: {locked[name, version]}"])
        if pkg["authors"]:
            rows.append("  Upstream authors: " + ", ".join(pkg["authors"]))
        # Preserve attribution for crates that ship only in-source copyright lines.
        entry = folder / "src/lib.rs"
        if entry.is_file():
            rows.extend("  " + line.lstrip("/*#! ").rstrip(" */") for line in
                        read(entry).splitlines()[:30] if "copyright" in line.lower())
        for label, path in labels:
            rows.append(f"  {label}: {reference(path)}")
        rows.append("")
    if args.zig_root:
        rows.append("Linux cross-linker runtime materials: Zig 0.14.1 and bundled LLVM libunwind")
        for rel in ("LICENSE", "lib/libunwind/LICENSE.TXT"):
            rows.append(f"  {rel}: {reference(args.zig_root / rel)}")
    for digest, content in sorted(texts.items()):
        rows.extend(["", "=" * 72, digest, "", content])
    (args.output / "THIRD-PARTY-NOTICES.txt").write_text("\n".join(rows) + "\n", encoding="utf-8", newline="\n")

    rust_notice = rust_docs / "COPYRIGHT-library.html"
    (args.output / "RUST-STDLIB-NOTICES.html").write_bytes(rust_notice.read_bytes())
    print(f"{len(crates)} locked registry packages; {len(texts)} distinct notice texts; Rust library notices included")


if __name__ == "__main__":
    main()
