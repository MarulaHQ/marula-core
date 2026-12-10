#!/usr/bin/env python3
"""Attribute one cargo-mutants run to the packages in the floors file.

cargo-mutants writes one line per outcome in ``caught.txt``, ``missed.txt``,
``timeout.txt`` and ``unviable.txt``. Every line begins with the mutant's
source path, so the four lists can be turned into per-package counts without
re-reading the crate layout.

The floors file names each package by the path prefix it owns. The parser is
deliberately lenient: a line that matches no package is reported in
``unmapped`` and the command still exits 0, because a per-run trend should not
fail when a new crate is added. The monthly floor check reads the same field
and treats it as a configuration gap.
"""
from __future__ import annotations

import argparse
import json
import sys
import tempfile
from collections import defaultdict
from pathlib import Path

LISTS = ("caught", "missed", "timeout", "unviable")
REPO_ROOT = Path(__file__).resolve().parent.parent


def load_mapping(floors_path: Path) -> list[tuple[str, str]]:
    """Return ``(path prefix, package)`` pairs, longest prefix first."""
    data = json.loads(floors_path.read_text())
    pairs = [
        (str(spec.get("path", "")).rstrip("/") + "/", name)
        for name, spec in data.get("packages", {}).items()
        if spec.get("path")
    ]
    return sorted(pairs, key=lambda pair: len(pair[0]), reverse=True)


def package_for(source: str, mapping: list[tuple[str, str]]) -> str | None:
    for prefix, name in mapping:
        if source.startswith(prefix):
            return name
    return None


def summarize(out_dir: Path, floors_path: Path) -> dict:
    mapping = load_mapping(floors_path)
    counts: dict[str, dict[str, int]] = defaultdict(lambda: {kind: 0 for kind in LISTS})
    unmapped: list[dict[str, str]] = []
    for kind in LISTS:
        outcome_list = out_dir / f"{kind}.txt"
        if not outcome_list.is_file():
            continue
        for raw in outcome_list.read_text(errors="replace").splitlines():
            line = raw.strip()
            if not line:
                continue
            # `crates/core-billing/src/payments.rs:92:9: replace ...`
            source = line.split(":", 1)[0]
            name = package_for(source, mapping)
            if name is None:
                unmapped.append({"list": kind, "path": source})
                continue
            counts[name][kind] += 1

    packages: dict[str, dict[str, int | float | None]] = {}
    for name in sorted(counts):
        c = counts[name]
        viable = c["caught"] + c["missed"] + c["timeout"]
        pct = round(100.0 * c["caught"] / viable, 1) if viable else None
        packages[name] = {**c, "viable": viable, "mutants_pct": pct}
    return {"packages": packages, "unmapped": unmapped}


def self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        floors = root / "floors.json"
        floors.write_text(
            json.dumps(
                {
                    "packages": {
                        "alpha": {"path": "crates/alpha/"},
                        "beta": {"path": "crates/beta/"},
                    }
                }
            )
        )
        out = root / "mutants.out"
        out.mkdir()
        (out / "caught.txt").write_text(
            "crates/alpha/src/a.rs:1:1: one\n"
            "crates/alpha/src/a.rs:2:1: two\n"
            "crates/alpha/src/a.rs:3:1: three\n"
            "crates/beta/src/b.rs:1:1: one\n"
        )
        (out / "missed.txt").write_text(
            "crates/alpha/src/a.rs:4:1: four\n"
            "crates/beta/src/b.rs:2:1: two\n"
            "crates/gamma/src/g.rs:1:1: orphan\n"
        )
        (out / "timeout.txt").write_text("crates/beta/src/b.rs:3:1: three\n")
        (out / "unviable.txt").write_text("crates/alpha/src/a.rs:5:1: five\n")

        result = summarize(out, floors)
        alpha = result["packages"]["alpha"]
        beta = result["packages"]["beta"]
        assert alpha == {
            "caught": 3,
            "missed": 1,
            "timeout": 0,
            "unviable": 1,
            "viable": 4,
            "mutants_pct": 75.0,
        }, alpha
        assert beta == {
            "caught": 1,
            "missed": 1,
            "timeout": 1,
            "unviable": 0,
            "viable": 3,
            "mutants_pct": 33.3,
        }, beta
        assert result["unmapped"] == [
            {"list": "missed", "path": "crates/gamma/src/g.rs"}
        ], result["unmapped"]
    print("mutants-packages: self-test ok")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, help="a cargo-mutants mutants.out directory")
    parser.add_argument(
        "--floors",
        type=Path,
        default=REPO_ROOT / ".cargo/mutants-floors.json",
        help="the package configuration (default: .cargo/mutants-floors.json)",
    )
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()

    if args.self_test:
        self_test()
        return 0
    if args.out is None:
        parser.error("--out is required unless --self-test is given")
    json.dump(summarize(args.out, args.floors), sys.stdout, indent=2, sort_keys=True)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
