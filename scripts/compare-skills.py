#!/usr/bin/env python3
"""Recompute offline instruction loads and score saved single-choice trials."""
import csv
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures/skills"
SKILLS = ROOT / "skills"


def read_sources():
    # Resolve paths through the installed catalog. Never read user workspaces.
    catalog = {}
    for name in ("io-gws", "io-mso", "io-telegram", "io-kakao", "inbox-intake", "inbox-process"):
        raw = subprocess.check_output(["askill", "resolve", name, "--json"])
        catalog[name] = Path(json.loads(raw)["dir"])
    old = dict(zip("GMTKIP", (directory / "SKILL.md" for directory in catalog.values())))
    for key, skill, reference in [
        ("C", "io-mso", "command-map"), ("L", "io-kakao", "relay-layout"),
        ("H", "inbox-intake", "manifest-schema"), ("R", "inbox-intake", "receipt-schema"),
        ("S", "inbox-process", "summary-schema"), ("D", "inbox-process", "route-file"),
        ("V", "inbox-process", "maru-review-output"), ("A", "inbox-process", "extract-tasks")
    ]:
        old[key] = catalog[skill] / "references" / (reference + ".md")
    old["Y"] = catalog["inbox-intake"] / "templates/manifest.yaml"
    new = {}
    for line in (SKILLS / "bundle.txt").read_text().splitlines():
        dest, _, source = line.partition(" ")
        new[dest] = SKILLS / (source or dest)
    return old, new


def measure():
    old, new = read_sources()
    totals = [0, 0, 0, 0]
    for job, baseline, skill, refs in [
        ("Gmail search", "G", "fetch", ["gws"]),
        ("Teams import", "MCIHRY", "fetch", ["mso", "staging"]),
        ("Telegram scan", "T", "fetch", ["telegram"]),
        ("Kakao bus", "KL", "fetch", ["kakao"]),
        ("Outlook send", "MC", "send", ["mso", "outbox"]),
        ("Desktop review", "PHSDV", "triage", ["proposal", "review"]),
        ("Task candidates", "PHA", "triage", ["tasks"]),
        ("Approved filing", "PHDR", "file", []),
    ]:
        files = ["SKILL.md"] + [f"references/{ref}.md" for ref in refs]
        row = [sum(len(old[k].read_bytes()) for k in baseline), len(baseline),
               sum(len(new[f"achan-{skill}/{f}"].read_bytes()) for f in files), len(files)]
        print(job, *row, sep="\t")
        totals = [a + b for a, b in zip(totals, row)]
    print("Total", *totals, sep="\t")
    if totals[2] >= totals[0]:
        raise SystemExit("No reduction in instruction bytes")


def score():
    prompts = (FIXTURES / "requests.txt").read_text().splitlines()
    with (FIXTURES / "selections.tsv").open() as observations:
        rows = list(csv.DictReader(observations, delimiter="\t"))
    if len(rows) < 60 or [r["id"] for r in rows] != [p.split()[0] for p in prompts]:
        raise SystemExit("Missing selection results")
    errors = {}
    for stage in ("old", "initial", "final", "outbound"):
        expected = "old_expected" if stage == "old" else "new_expected"
        errors[stage] = [r["id"] for r in rows if r[stage + "_selected"] != r[expected]]
        print(stage, len(rows) - len(errors[stage]), "/", len(rows), "misses", errors[stage])
    if len(errors["outbound"]) > len(errors["old"]):
        raise SystemExit("Selection regression")


if __name__ == "__main__":
    score()
    measure()
