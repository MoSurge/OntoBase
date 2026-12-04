"""Compare the actual production shortlist with exhaustive FDE ranks on identical calibration IDs."""

import csv
import gzip
import re
from collections import defaultdict
from pathlib import Path

base = Path(__file__).resolve().parent
with gzip.open(base / "query-ranks.tsv.gz", "rt") as source:
    ranks = {
        (
            r["corpus"],
            int(r["R"]),
            int(r["h"]),
            int(r["p"]),
            int(r["permille"]),
            int(r["query"]),
        ): list(map(int, r["ranks_of_exhaustive_MaxSim_top10"].split(",")))
        for r in csv.DictReader(source, delimiter="\t")
    }

with (base / "navigation-gap.tsv").open("w", newline="") as output:
    w = csv.writer(output, delimiter="\t", lineterminator="\n")
    w.writerow(
        [
            "run",
            "permille",
            "C",
            "queries",
            "full_fde_matches",
            "actual_matches",
            "lost_from_full",
            "gained_vs_full",
            "lost_full_fde_rank_le_32",
            "lost_full_fde_rank_le_128",
            "mean_scored",
            "max_links",
        ]
    )
    for path in sorted(base.glob("*/*-multi.tsv.gz")):
        match = re.search(
            r"r(\d+)-h(\d+)-p(\d+)-", path.parent.name, flags=re.IGNORECASE
        )
        if match is None:
            continue
        geom = tuple(map(int, match.groups()))
        corpus = path.name.split("-")[0]
        groups = defaultdict(list)
        with gzip.open(path, "rt") as source:
            for row in csv.DictReader(source, delimiter="\t"):
                if row["round"] != "0":
                    continue
                pm, q, cap = (int(row[k]) for k in ("rate_pm", "q", "candidate_limit"))
                assert 0 <= q < 32
                key = (corpus, *geom, pm, q)
                if key not in ranks:
                    continue
                rank = ranks[key]
                actual = set(map(int, row["coarse_ids"].split(",")))
                oracle = list(map(int, row["oracle_top10"].split(",")))
                assert len(oracle) == len(rank) == 10
                initial = {j for j, v in enumerate(rank) if v <= cap}
                final = {j for j, idx in enumerate(oracle) if idx in actual}
                assert len(final) == int(row["coarse_c"])
                lost = initial - final
                groups[pm, cap].append(
                    (
                        len(initial),
                        len(final),
                        len(lost),
                        len(final - initial),
                        sum(rank[j] <= 32 for j in lost),
                        sum(rank[j] <= 128 for j in lost),
                        int(row["scored"]),
                        int(row["links"]),
                    )
                )
        for (pm, cap), rows in sorted(groups.items()):
            assert len(rows) == 32
            cols = list(zip(*rows))
            w.writerow(
                [
                    path.parent.name,
                    pm,
                    cap,
                    32,
                    *(sum(v) for v in cols[:6]),
                    round(sum(cols[6]) / 32, 1),
                    max(cols[7]),
                ]
            )
