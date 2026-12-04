"""Summarize frozen candidate ranks; report thresholds before any ANN timing."""

import argparse
import csv
import gzip
import io
import re
from collections import defaultdict
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("raw", type=Path)
parser.add_argument("out", type=Path)
args = parser.parse_args()
args.out.mkdir(parents=True, exist_ok=True)


def profile_key(stem):
    corpus, *params = stem.split("-")
    return (corpus, *(int(x[1:]) for x in params))


stems = sorted(
    (
        p.name.removesuffix("-query-ranks.tsv")
        for p in args.raw.glob("*-query-ranks.tsv")
    ),
    key=profile_key,
)
with (args.out / "coverage-run.log").open("w", encoding="utf-8", newline="\n") as out:
    for stem in stems:
        print(stem, file=out)
        out.write((args.raw / (stem + ".log")).read_text(encoding="utf-8-sig"))
        print(file=out)
with (
    (args.out / "candidate-ceilings.tsv").open("w", newline="") as summ,
    (args.out / "query-ranks.tsv.gz").open("wb") as output,
    gzip.GzipFile(fileobj=output, mode="wb", mtime=0) as zipstream,
    io.TextIOWrapper(zipstream, encoding="utf-8", newline="") as rows,
):
    sw = csv.writer(summ, delimiter="\t", lineterminator="\n")
    rw = csv.writer(rows, delimiter="\t", lineterminator="\n")
    sw.writerow(
        [
            "corpus",
            "R",
            "h",
            "p",
            "fde_dim",
            "permille",
            "visible",
            "C_for_304",
            "C_for_309",
            "C_for_314",
            "C_for_318",
            "hits_at_128",
            "C_min160_permille100_max1500",
            "hits_min160_p100",
            "C_min176_permille120_max1500",
            "hits_min176_p120",
            "canonical_sha256",
        ]
    )
    rw.writerow(
        [
            "corpus",
            "R",
            "h",
            "p",
            "permille",
            "visible",
            "query",
            "ranks_of_exhaustive_MaxSim_top10",
        ]
    )
    for stem in stems:
        corpus, rr, hh, pp = stem.split("-")
        r, h, p = (int(x[1:]) for x in (rr, hh, pp))
        log = (args.raw / (stem + ".log")).read_text(encoding="utf-8-sig")
        digest = re.search(r"definition_sha256 ([0-9a-f]{64})", log).group(1)
        groups = defaultdict(list)
        with (args.raw / (stem + "-query-ranks.tsv")).open() as raw:
            for row in csv.DictReader(raw, delimiter="\t"):
                pm, visible, q = (
                    int(row[k]) for k in ("per_mille", "visible", "query")
                )
                ranks = row["coarse_ranks_of_exact_top10"]
                rw.writerow([corpus, r, h, p, pm, visible, q, ranks])
                groups[pm, visible].extend(map(int, ranks.split(",")))
        for (pm, visible), ranks in sorted(groups.items()):
            assert len(ranks) == 320
            ranks.sort()
            c1 = min(visible, max(160, min(1500, (100 * visible + 999) // 1000)))
            c2 = min(visible, max(176, min(1500, (120 * visible + 999) // 1000)))

            def hits(c):
                return sum(rank <= c for rank in ranks)

            sw.writerow(
                [
                    corpus,
                    r,
                    h,
                    p,
                    r * (1 << h) * p,
                    pm,
                    visible,
                    *(ranks[k - 1] for k in (304, 309, 314, 318)),
                    hits(128),
                    c1,
                    hits(c1),
                    c2,
                    hits(c2),
                    digest,
                ]
            )
