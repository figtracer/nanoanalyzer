"""Measure impact at file granularity, including the files of macro-generated tests."""

import json
import os
import re
from collections import Counter
from contextlib import closing
from pathlib import Path

import benchlib
from impact import mutate


def test_file(repo, test):
    """Follow the Rust module path to its deepest source file, then check the test name."""
    binary, path = test.split("$")
    package, target = binary.split("::")
    if target == "integration":
        root = Path("tests")
    elif package == "ripgrep":
        root = Path("crates/core")
    elif (repo / package / "src").is_dir():
        root = Path(package, "src")
    else:
        root = Path("crates", package.removeprefix("grep-"), "src")
    *modules, name = path.split("::")
    while modules:
        module = root.joinpath(*modules)
        for file in (module.with_suffix(".rs"), module / "mod.rs"):
            if (repo / file).is_file():
                return verify(repo, file, name)
        modules.pop()
    return verify(repo, root / "lib.rs", name)


def verify(repo, file, name):
    source = (repo / file).read_text()
    # axum-macros/src/axum_test.rs emits a second test for calls to Router::nest.
    # The original identifier can be a function name or a nested_route_test! argument.
    names = [name]
    if file.parts[0] == "axum" and name.endswith("_with_nest_service"):
        names.append(name.removesuffix("_with_nest_service"))
    if any(re.search(r"\b" + re.escape(n) + r"\b", source) for n in names):
        return str(file)
    raise ValueError(f"{name} missing in {file}")


def impact(tool, commit, path):
    if tool.kind == "nano":
        data = benchlib.run_json(tool.binary, tool.clone, ["impact", f"{commit}..HEAD"], tool.home)
        return {r["path"] for r in data["reached"]}
    if tool.kind == "graph":
        env = dict(os.environ, HOME=tool.home)
        for args in (["reindex"], ["affected", path, "--json"]):
            result = benchlib.run([tool.binary, *args], cwd=tool.clone, env=env)
            if result.returncode:
                raise RuntimeError(result.stderr[:500])
        data = json.loads(result.stdout)
        if data["not_indexed"]:
            raise ValueError(data["not_indexed"])
        return {r["path"] for r in data["affected_files"]}
    with closing(tool.start(cold=True)) as server:
        args = dict(project="sample", scope="impact", base_branch=commit, fixpoint=True,
                    limit=5000, format="json", max_output_tokens=1000000)
        files = set()
        while True:
            text, error, _ = server.call("detect_changes", args)
            if error:
                raise RuntimeError(text[:500])
            data = json.loads(text)
            if data["changed_files"] != [path] or data["impacted_total_relation"] != "eq":
                raise ValueError(text[:500])
            files.update(r["file"] for r in data["impacted"])
            if not data["impacted_has_more"]:
                return files
            args["impact_cursor"] = data["impacted_next_cursor"]


def replay(tool, rows):
    counts = Counter()
    repo = Path(tool.clone)
    for commit, path, fn, line, failures in rows:
        # detect_changes compares commits. Make an unpublished child in each disposable clone.
        mutate.git(repo, "checkout", "-q", "--force", commit)
        if not mutate.mutate(repo, path, line, fn, "panic"):
            raise ValueError(f"cannot mutate {fn} at {path}:{line}")
        mutate.git(repo, "-c", "user.name=benchmark", "-c", "user.email=bench@example.invalid",
                   "commit", "-qm", "panic mutant", "--", path)
        files = impact(tool, commit, path) | {path}
        tests = Counter(test_file(repo, t) for t in failures)
        hits = sum(tests[f] for f in files)
        counts.update(mutants=1, failing=len(failures), covered=hits, any_hit=int(hits > 0),
                      files=sum(f.endswith(".rs") for f in files))
        print("mutant", tool.kind, commit[:10], path, line, hits, len(failures), len(files))
    print("impact", tool.kind, json.dumps(counts))
