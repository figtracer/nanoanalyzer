#!/usr/bin/env python3
"""Scores `api` against cargo-semver-checks on the release pairs of `releases.tsv`.

The truth is `truth.tsv`: one line per finding of cargo-semver-checks v0.52.0, run by
truth.py on GitHub Actions (`--import DIR` rebuilds it from that run's output). For each pair
this runs `nanoanalyzer api v<old>..v<new>` on the repositories that fetch.py builds and
matches findings by item: a truth item matches a finding of ours whose path ends with the
item's names. It reports, per crate, the recall of the breaking findings (major in the truth),
our precision (our major findings that the truth also reports), the pair verdicts, and the
time of both tools. Every disagreement is listed with its class from `review.tsv`.

usage: score.py --rel DIR [--bin PATH] [--check | --update] [--import DIR] [-q]
"""

import argparse
import json
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import benchlib  # noqa: E402
import fetch  # noqa: E402

TRUTH = os.path.join(HERE, "truth.tsv")
LEVELS = os.path.join(HERE, "lints.tsv")
REVIEW = os.path.join(HERE, "review.tsv")
BASELINE = os.path.join(HERE, "baseline.json")


def item_names(lint, text):
    """The names of a truth item, outermost first: `variant Position::First` gives
    `["Position", "First"]`; `field x of struct S` gives `["S", "x"]`."""
    text = re.sub(r" \(.*$|,.*$| is no longer .*$| gained .*$| became .*$| now takes .*$"
                  r"| takes \d+ generic.*$| allows \d+.*$| in the package's Cargo.toml$", "", text)
    m = re.match(r"(?:method|function|field|const|associated type|associated const) (\S+) of "
                 r"(?:trait|struct|enum|union|variant) (\S+)$", text)
    if m:
        return m.group(2).split("::") + [m.group(1)]
    m = re.match(r"method (\S+) in trait (\S+)$", text)
    if m:
        return m.group(2).split("::") + [m.group(1)]
    words = text.split()
    name = words[-1] if words else ""
    if words and words[0] == "feature":
        return ["feature " + words[1]]
    return [n for n in re.split(r"::|\.", name) if n]


def our_names(finding, crate):
    """The names of one of our findings: its path without the crate, then the field or impl
    that its detail names."""
    path = finding["path"]
    if path.startswith("feature "):
        return [path]
    trait = None
    if ": " in path:
        path, trait = path.split(": ", 1)
    names = path.split("::")
    if names and names[0] == crate:
        names = names[1:]
    m = re.search(r"field `([^`]+)`", finding["detail"])
    if m and finding["rule"].startswith("field"):
        names.append(m.group(1))
    if trait:
        names.append(re.split(r"[<(]", trait.lstrip("!"))[0])
    return names


def from_type(names):
    """The names from the first type on: an associated item is listed under one of its
    type's paths, which may be another module's."""
    k = next((i for i, n in enumerate(names) if n[:1].isupper()), 0)
    return names[k:]


def ends_with(ours, theirs):
    ours, theirs = from_type(ours), from_type(theirs)
    return len(theirs) <= len(ours) and ours[len(ours) - len(theirs):] == theirs


def covers(finding, ours, lint, theirs):
    """Whether our finding is about the truth item: same names, an impl of the item's type
    for a lint about impls, or our removal of a module or type that holds it."""
    if ends_with(ours, theirs):
        return True
    if ": " in finding["path"] and "impl" in lint and ends_with(ours[:-1], theirs):
        return True
    return (finding["rule"] in ("removed", "macro-items") and len(ours) < len(theirs)
            and theirs[:len(ours)] == ours)


def import_truth(src):
    """Parses truth.py output into truth.tsv rows."""
    rows = []
    for name, versions in fetch.chains():
        times = {}
        with open(os.path.join(src, name, "times.tsv")) as f:
            for line in f:
                old, new, status, secs = line.split()
                times[(old, new)] = (status, secs)
        for old, new in zip(versions, versions[1:]):
            status, secs = times[(old, new)]
            with open(os.path.join(src, name, f"{old}..{new}.txt"), errors="replace") as f:
                text = f.read()
            lint, items = None, []
            state = None
            for line in text.splitlines():
                m = re.match(r"^--- (failure|warning) (\w+):", line)
                if m:
                    lint, state = m.group(2), None
                    continue
                if line.startswith("Failed in:"):
                    state = "items"
                    continue
                if state == "items":
                    if not line.strip():
                        state = None
                        continue
                    item = re.sub(r",? (?:previously )?in (?:file )?/\S+$", "", line.strip())
                    items.append((lint, item))
            rows.append([name, old, new, status, secs, ""] if not items else None)
            for lint, item in items:
                rows.append([name, old, new, status, secs, f"{lint}\t{item}"])
    rows = [r for r in rows if r]
    with open(TRUTH, "w") as f:
        f.write("# crate\told\tnew\tstatus\tseconds\tlint\titem (empty: no finding)\n")
        for r in rows:
            f.write("\t".join(r[:5]) + "\t" + (r[5] or "\t") + "\n")
    print(f"{len(rows)} rows written to {TRUTH}")


def load_truth():
    pairs = {}
    for r in benchlib.read_tsv(TRUTH):
        name, old, new, status, secs, lint, item = (r + [""] * 7)[:7]
        p = pairs.setdefault((name, old, new), {"status": int(status), "secs": float(secs),
                                                 "items": []})
        if lint:
            p["items"].append((lint, item))
    return pairs


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rel")
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--update", action="store_true")
    ap.add_argument("--import", dest="import_dir")
    ap.add_argument("-q", action="store_true")
    benchlib.add_macros_arg(ap)
    args = ap.parse_args()
    flags, baseline = benchlib.mode(args, BASELINE)
    if args.import_dir:
        return import_truth(args.import_dir)
    if not args.rel:
        sys.exit("--rel is needed")
    levels = dict(benchlib.read_tsv(LEVELS))
    review = {(r[0], r[1], r[2]): r[3] for r in benchlib.read_tsv(REVIEW)} \
        if os.path.exists(REVIEW) else {}
    truth = load_truth()
    per = {}
    disagree = []
    ours_secs = 0.0
    for (name, old, new), t in truth.items():
        c = per.setdefault(name, {"pairs": 0, "skipped": 0, "truth_major": 0, "found": 0,
                                  "unknown": 0, "missed": 0, "ours_major": 0,
                                  "confirmed": 0, "verdict_ok": 0, "secs_truth": 0.0,
                                  "secs_ours": 0.0})
        if t["status"] not in (0, 100):
            c["skipped"] += 1
            continue
        c["pairs"] += 1
        c["secs_truth"] += t["secs"]
        # A fresh store per pair: both sides are parsed, as cargo-semver-checks builds both.
        with benchlib.private_store() as store:
            start = time.monotonic()
            out = benchlib.run_json(args.bin, os.path.join(args.rel, name),
                                    [*flags, "api", f"v{old}..v{new}"], store)
            secs = time.monotonic() - start
        c["secs_ours"] += secs
        ours_secs += secs
        crate = name.replace("-", "_")
        report = next((r for r in out["crates"] if r["package"] == name), None)
        findings = report["changes"] if report else []
        mine = [(f, our_names(f, crate)) for f in findings]
        theirs = []
        for lint, item in t["items"]:
            names = item_names(lint, item)
            if names and names[0] == crate:
                names = names[1:]
            theirs.append((lint, item, names))
        for lint, item, names in theirs:
            if levels.get(lint) != "Major":
                continue
            c["truth_major"] += 1
            hits = [f for f, n in mine if covers(f, n, lint, names)]
            if any(f["class"] == "major" for f in hits):
                c["found"] += 1
            elif hits:
                c["unknown"] += 1
                disagree.append((name, f"{old}..{new}", f"unknown {lint}: {item}"))
            else:
                c["missed"] += 1
                disagree.append((name, f"{old}..{new}", f"missed {lint}: {item}"))
        seen = set()
        for f, n in mine:
            if f["class"] != "major":
                continue
            key = (f["path"], f["rule"], tuple(n))
            if key in seen:
                continue
            seen.add(key)
            c["ours_major"] += 1
            if any(covers(f, n, lint, names) or ends_with(names, n) for lint, _, names in theirs):
                c["confirmed"] += 1
            else:
                disagree.append((name, f"{old}..{new}",
                                 f"extra {f['rule']}: {f['path']} ({f['detail']})"))
        truth_breaks = any(levels.get(l) == "Major" for l, _ in t["items"])
        ours_breaks = report is not None and report["needed"] == "major"
        c["verdict_ok"] += truth_breaks == ours_breaks
    tot = {k: sum(c[k] for c in per.values()) for k in next(iter(per.values()))}
    print("| Crate | Pairs | Breaking (truth) | Found | Unknown | Missed | Recall | "
          "Ours major | Confirmed | Precision | Verdict agrees | semver-checks s | api s |")
    print("| --- | " + " --- |" * 12)
    for name, c in list(per.items()) + [("**total**", tot)]:
        print(f"| {name} | {c['pairs']} | {c['truth_major']} | {c['found']} | {c['unknown']} | "
              f"{c['missed']} | {benchlib.ratio(c['found'], c['truth_major']):.3f} | "
              f"{c['ours_major']} | {c['confirmed']} | "
              f"{benchlib.ratio(c['confirmed'], c['ours_major']):.3f} | "
              f"{c['verdict_ok']}/{c['pairs']} | {c['secs_truth']:.1f} | {c['secs_ours']:.2f} |")
    print()
    # After review: truth items out of our scope leave the recall; extras that the review
    # finds real breaks (their limit, scope) count for us.
    print("| Crate | In-scope breaking | Found | Recall in scope | Ours major | Real per review | "
          "Precision per review |")
    print("| --- |" + " --- |" * 6)
    for name, c in list(per.items()) + [("**total**", tot)]:
        rows = [d for d in disagree if name == "**total**" or d[0] == name]
        cls = [review.get(d, "unreviewed").split(":")[0] for d in rows]
        out_of_scope = sum(1 for d, k in zip(rows, cls)
                           if k == "scope" and not d[2].startswith("extra"))
        real = sum(1 for d, k in zip(rows, cls)
                   if d[2].startswith("extra") and k in ("scope", "their limit"))
        base = c["truth_major"] - out_of_scope
        print(f"| {name} | {base} | {c['found']} | {benchlib.ratio(c['found'], base):.3f} | "
              f"{c['ours_major']} | {c['confirmed'] + real} | "
              f"{benchlib.ratio(c['confirmed'] + real, c['ours_major']):.3f} |")
    print()
    classes = {}
    for d in disagree:
        cls = review.get(d, "unreviewed")
        classes[cls.split(":")[0]] = classes.get(cls.split(":")[0], 0) + 1
        if not args.q:
            print(f"{d[0]} {d[1]}  {d[2]}  [{cls}]")
    print("disagreements by class:", json.dumps(classes, sort_keys=True))
    result = {name: {k: v for k, v in c.items() if not k.startswith("secs")}
              for name, c in per.items()}
    result["disagreements"] = sorted(f"{a} {b} {c}" for a, b, c in disagree)
    if args.update:
        benchlib.save_baseline(baseline, result)
    if args.check:
        base = benchlib.load_baseline(baseline)
        if base != result:
            if base:
                for k in sorted(set(base) | set(result)):
                    if base.get(k) != result.get(k):
                        print(f"differs: {k}\n  baseline {base.get(k)}\n  now      {result.get(k)}")
            sys.exit(f"api scores differ from {os.path.basename(baseline)}")
        unreviewed = [d for d in disagree if d not in review]
        if unreviewed:
            sys.exit(f"{len(unreviewed)} disagreements are not in review.tsv")
        print(f"check: same as {os.path.basename(baseline)}, every disagreement reviewed")


if __name__ == "__main__":
    main()
