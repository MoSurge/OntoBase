"""Read the official Cargo sparse index; keep only versions relevant to the preflight."""
import json
from urllib.request import Request, urlopen


def releases(crate):
    path = f"{crate[:2]}/{crate[2:4]}/{crate}"
    req = Request(f"https://index.crates.io/{path}", headers={"User-Agent": "OntoBase-OSS-Sprint12-preflight"})
    with urlopen(req, timeout=40) as response:
        return [json.loads(row) for row in response if row.strip()]


if __name__ == "__main__":
    for crate in ["vortex", "iceberg", "parquet", "parquet-variant", "parquet-variant-compute", "arrow-array"]:
        rows = [row for row in releases(crate) if not row["yanked"] and "-" not in row["vers"]]
        latest = rows[-1]
        print(crate, "latest", latest["vers"], "rust", latest.get("rust_version"), flush=True)
        prior = None
        for row in rows:
            arrow = sorted({d["req"] for d in row["deps"] if d["name"] in {"arrow-array", "arrow-schema"}})
            state = row.get("rust_version"), arrow
            if state != prior or row["vers"] in {"58.4.2","0.11.0","0.94.0"}:
                print(" ", row["vers"], *state, flush=True)
            prior = state
        print("features(latest)", sorted(set(latest["features"]) | set(latest.get("features2", {}))),flush=True)
