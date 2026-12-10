#!/usr/bin/env python3
"""Compare a complete cycle of mutation shards with the per-package floors.

The scheduled trend runs one shard of the configured scope per night, so a
single run cannot answer a per-package question: shards are contiguous slices
of the sorted mutant list, not samples of every package. This checker waits for
a complete cycle (one complete run for every ``k/N`` the floors file names),
sums the outcome lists of those runs per package, and compares the result with
``.cargo/mutants-floors.json``.

Exit codes:

* 0 — every package with a floor is at or above it
* 1 — at least one package is below its floor
* 2 — a configuration gap (a mutant path matches no package, or the floors
  file cannot be read) or a shard that cannot be parsed
* 3 — the cycle is incomplete; there is nothing to compare yet

Only a complete, unsharded cycle produces a verdict. A missing or partial shard
is reported, never filled with a zero.
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
PARSER = Path(__file__).resolve().parent / "mutants-packages.py"
COUNT_KEYS = ("caught", "missed", "timeout", "unviable")


def parse_trend(path: Path) -> list[dict[str, str]]:
    lines = [line for line in path.read_text(errors="replace").splitlines() if line.strip()]
    if not lines:
        return []
    header = lines[0].split("\t")
    rows = []
    for line in lines[1:]:
        values = line.split("\t")
        if len(values) == len(header):
            rows.append(dict(zip(header, values)))
    return rows


def discover(root: Path) -> list[tuple[dict[str, str], Path]]:
    """Pair every outcome directory with the trend row for its stamp."""
    runs: list[tuple[dict[str, str], Path]] = []
    for out_dir in sorted(root.rglob("mutants.out")):
        if not out_dir.is_dir():
            continue
        stamp = out_dir.parent.name
        trend = out_dir.parent.parent / "trend.tsv"
        if not trend.is_file():
            continue
        row = next((r for r in parse_trend(trend) if r.get("date") == stamp), None)
        if row is not None:
            runs.append((row, out_dir))
    return runs


def select_cycle(
    runs: list[tuple[dict[str, str], Path]], shards: int
) -> dict[int, tuple[dict[str, str], Path]]:
    """Keep the newest complete run for each shard index of one cycle."""
    best: dict[int, tuple[dict[str, str], Path]] = {}
    for row, out_dir in runs:
        if row.get("status") != "complete":
            continue
        match = re.fullmatch(r"(\d+)/(\d+)", row.get("shard", ""))
        if not match:
            continue
        index, total = int(match.group(1)), int(match.group(2))
        if total != shards or not 0 <= index < shards:
            continue
        current = best.get(index)
        if current is None or row.get("date", "") > current[0].get("date", ""):
            best[index] = (row, out_dir)
    return best


def table(results: list[dict], shards: int, dates: str, unmapped: int, errors: list[str]) -> str:
    lines = [
        "# Mutation floor check",
        "",
        f"Cycle: {shards} shards, {dates}.",
    ]
    if errors:
        lines += ["", "Shards that could not be parsed: " + "; ".join(errors)]
    if unmapped:
        lines += [
            "",
            f"{unmapped} mutant path(s) matched no package. "
            "Add the package to `.cargo/mutants-floors.json`.",
        ]
    lines += [
        "",
        "| package | caught | missed | timeout | unviable | viable | score | floor | delta | status |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for row in results:
        floor = row["floor"]
        floor_text = "n/a" if floor is None else f"{floor:.1f}"
        if row.get("provisional"):
            floor_text += " (provisional)"
        delta = "n/a" if row["delta"] is None else f"{row['delta']:+.1f} pp"
        score = "n/a" if row["score"] is None else f"{row['score']:.1f}%"
        lines.append(
            f"| {row['package']} | {row['caught']} | {row['missed']} | {row['timeout']} | "
            f"{row['unviable']} | {row['viable']} | {score} | {floor_text} | {delta} | {row['status']} |"
        )
    return "\n".join(lines) + "\n"


def check(artifacts: Path, floors_path: Path, report_dir: Path | None = None) -> tuple[int, str, dict]:
    floors = json.loads(floors_path.read_text())
    shards = int(floors["shards"])
    runs = discover(artifacts)
    best = select_cycle(runs, shards)
    missing = [index for index in range(shards) if index not in best]

    details: dict = {"shards": shards, "missing": missing}
    if missing:
        details["status"] = "incomplete"
        names = ", ".join(f"{index}/{shards}" for index in missing)
        markdown = (
            "# Mutation floor check\n\n"
            f"No complete {shards}-shard cycle yet. Missing shard(s): {names}.\n\n"
            "Nothing is compared until every shard of the cycle has a complete row.\n"
        )
        if report_dir is not None:
            write_report(report_dir, markdown, details)
        return 3, markdown, details

    totals: dict[str, dict[str, int]] = {}
    unmapped: list[dict[str, str]] = []
    errors: list[str] = []
    for index in sorted(best):
        _, out_dir = best[index]
        parsed = subprocess.run(
            [sys.executable, str(PARSER), "--out", str(out_dir), "--floors", str(floors_path)],
            capture_output=True,
            text=True,
        )
        if parsed.returncode != 0:
            errors.append(f"{index}/{shards}: {parsed.stderr.strip() or 'parser failed'}")
            continue
        data = json.loads(parsed.stdout)
        for package, counts in data.get("packages", {}).items():
            total = totals.setdefault(package, {key: 0 for key in COUNT_KEYS})
            for key in COUNT_KEYS:
                total[key] += int(counts.get(key, 0))
        unmapped.extend(data.get("unmapped", []))

    results = []
    for package in sorted(totals):
        c = totals[package]
        viable = c["caught"] + c["missed"] + c["timeout"]
        score = round(100.0 * c["caught"] / viable, 1) if viable else None
        spec = floors.get("packages", {}).get(package, {})
        floor = spec.get("min_pct")
        if floor is None:
            status = "no floor"
            delta = None
        elif score is None:
            status = "no verdict"
            delta = None
        else:
            delta = round(score - float(floor), 1)
            status = "ok" if score + 1e-9 >= float(floor) else "below floor"
        results.append(
            {
                "package": package,
                "caught": c["caught"],
                "missed": c["missed"],
                "timeout": c["timeout"],
                "unviable": c["unviable"],
                "viable": viable,
                "score": score,
                "floor": None if floor is None else float(floor),
                "provisional": bool(spec.get("provisional")),
                "delta": delta,
                "status": status,
            }
        )

    dates = sorted({row.get("date", "") for row, _ in best.values()})
    date_text = f"{dates[0]} to {dates[-1]}" if len(dates) > 1 else dates[0]
    markdown = table(results, shards, date_text, len(unmapped), errors)
    below = [row for row in results if row["status"] == "below floor"]
    details.update(
        {
            "status": "below" if below else ("config" if (errors or unmapped) else "ok"),
            "cycle": {
                "shards": [
                    {
                        "shard": row.get("shard"),
                        "date": row.get("date"),
                        "commit": row.get("commit"),
                        "status": row.get("status"),
                    }
                    for row, _ in (best[index] for index in sorted(best))
                ]
            },
            "packages": results,
            "unmapped": unmapped,
            "errors": errors,
        }
    )
    if report_dir is not None:
        write_report(report_dir, markdown, details)

    if errors or unmapped:
        return 2, markdown, details
    if below:
        return 1, markdown, details
    return 0, markdown, details


def write_report(report_dir: Path, markdown: str, details: dict) -> None:
    report_dir.mkdir(parents=True, exist_ok=True)
    (report_dir / "floor-report.md").write_text(markdown)
    (report_dir / "floor-report.json").write_text(json.dumps(details, indent=2, sort_keys=True) + "\n")


def _write_run(
    parent: Path,
    stamp: str,
    shard: str,
    counts: dict[str, dict[str, int]],
    extra_path: str | None = None,
) -> None:
    run = parent / stamp
    out = run / stamp / "mutants.out"
    out.mkdir(parents=True)
    header = "date\tcommit\tbase\tcaught\tmissed\ttimeout\tunviable\tviable\tmutants_pct\tstatus\tshard\n"
    (run / "trend.tsv").write_text(header + f"{stamp}\tabc123\torigin/main\t0\t0\t0\t0\t0\tn/a\tcomplete\t{shard}\n")
    for kind, per_package in counts.items():
        text = ""
        for package, number in per_package.items():
            text += "".join(
                f"crates/{package}/src/file.rs:{index}:1: mutant\n" for index in range(number)
            )
        if extra_path and kind == "missed":
            text += f"{extra_path}:1:1: mutant\n"
        (out / f"{kind}.txt").write_text(text)


def self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        artifacts = root / "artifacts"
        artifacts.mkdir()
        counts_zero = {
            "caught": {"alpha": 3, "beta": 2},
            "missed": {"alpha": 1, "beta": 0},
            "timeout": {},
            "unviable": {"alpha": 1},
        }
        counts_one = {
            "caught": {"alpha": 1, "beta": 1},
            "missed": {"alpha": 1, "beta": 1},
            "timeout": {},
            "unviable": {},
        }
        _write_run(artifacts, "20260101T000000Z", "0/2", counts_zero)
        _write_run(artifacts, "20260102T000000Z", "1/2", counts_one)

        floors = root / "floors.json"
        floors.write_text(
            json.dumps(
                {
                    "shards": 2,
                    "packages": {
                        "alpha": {"path": "crates/alpha/", "min_pct": 60.0},
                        "beta": {"path": "crates/beta/", "min_pct": 70.0},
                    },
                }
            )
        )
        rc, markdown, details = check(artifacts, floors)
        assert rc == 0, (rc, markdown)
        by_package = {row["package"]: row for row in details["packages"]}
        assert by_package["alpha"]["score"] == 66.7, by_package["alpha"]
        assert by_package["alpha"]["viable"] == 6, by_package["alpha"]
        assert by_package["beta"]["score"] == 75.0, by_package["beta"]

        # A package below its floor fails the check, with a negative delta.
        floors.write_text(
            json.dumps(
                {
                    "shards": 2,
                    "packages": {
                        "alpha": {"path": "crates/alpha/", "min_pct": 70.0},
                        "beta": {"path": "crates/beta/", "min_pct": 70.0},
                    },
                }
            )
        )
        rc, markdown, details = check(artifacts, floors)
        assert rc == 1, (rc, markdown)
        alpha = {row["package"]: row for row in details["packages"]}["alpha"]
        assert alpha["status"] == "below floor", alpha
        assert alpha["delta"] == -3.3, alpha

        # A missing shard is incomplete, not a zero-scored package.
        (artifacts / "20260102T000000Z").rename(root / "moved")
        rc, markdown, details = check(artifacts, floors)
        assert rc == 3, (rc, markdown)
        assert details["missing"] == [1], details

        # An outcome with no package is a configuration gap.
        (root / "moved").rename(artifacts / "20260102T000000Z")
        _write_run(
            artifacts,
            "20260103T000000Z",
            "1/2",
            counts_one,
            extra_path="crates/gamma/src/g.rs",
        )
        (artifacts / "20260102T000000Z").rename(root / "moved")
        rc, markdown, details = check(artifacts, floors)
        assert rc == 2, (rc, markdown)
        assert details["unmapped"], details
    print("mutants-floor: self-test ok")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, help="directory of downloaded contract-mutants artifacts")
    parser.add_argument(
        "--floors",
        type=Path,
        default=REPO_ROOT / ".cargo/mutants-floors.json",
        help="the package configuration (default: .cargo/mutants-floors.json)",
    )
    parser.add_argument("--report", type=Path, help="write floor-report.md and floor-report.json here")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()

    if args.self_test:
        self_test()
        return 0
    if args.artifacts is None:
        parser.error("--artifacts is required unless --self-test is given")
    rc, markdown, _ = check(args.artifacts, args.floors, args.report)
    sys.stdout.write(markdown)
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
