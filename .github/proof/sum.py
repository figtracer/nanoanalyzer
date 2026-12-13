#!/usr/bin/env python3
"""sum.py LOG...: the totals of the fuzzers' result lines, per binary."""
import ast, collections, re, sys
tot = collections.defaultdict(collections.Counter)
for f in sys.argv[1:]:
    for l in open(f):
        m = re.match(r"(na-\S+) seed \d+ (\{.*\})", l)
        if m: tot[m.group(1)].update(ast.literal_eval(m.group(2)))
for na in sorted(tot): print(na, "total", dict(sorted(tot[na].items())))
