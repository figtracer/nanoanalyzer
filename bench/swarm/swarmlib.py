"""Shared by the swarm truth and scoring scripts. Python 3 standard library only."""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402

# Fixed identity and dates, so that the rebased commits get the same ids on every machine.
COMMIT_ENV = {
    "GIT_AUTHOR_NAME": "swarm-bench", "GIT_AUTHOR_EMAIL": "swarm@bench",
    "GIT_COMMITTER_NAME": "swarm-bench", "GIT_COMMITTER_EMAIL": "swarm@bench",
    "GIT_AUTHOR_DATE": "1700000000 +0000", "GIT_COMMITTER_DATE": "1700000000 +0000",
}
# Seconds before a git command is killed.
GIT_DEADLINE = 120


def git(repo, *args, ok=(0,), env=None):
    """Runs git in `repo` and returns (status, stdout). Fails on a status not in `ok`."""
    p = benchlib.run(["git", "-C", repo, *args], env=dict(os.environ, **(env or {})),
                     deadline=GIT_DEADLINE)
    if p.returncode not in ok:
        raise RuntimeError(f"git {' '.join(args)}: {p.stderr.decode(errors='replace').strip()}")
    return p.returncode, p.stdout.decode(errors="replace")


def rebase(repo, base, head, label):
    """The changes of `head` replayed on `base` as one commit, or None if they conflict.
    `head`'s merge base with `base` must be an ancestor of `base`."""
    status, out = git(repo, "merge-tree", "--write-tree", base, head, ok=(0, 1))
    if status != 0:
        return None
    tree = out.split("\n", 1)[0].strip()
    _, commit = git(repo, "commit-tree", tree, "-p", base, "-m", label, env=COMMIT_ENV)
    return commit.strip()


def merge(repo, base, a, b):
    """`git merge-tree` of `a` and `b` with merge base `base`. Returns
    {path: [conflict types]} and the result tree."""
    status, out = git(repo, "merge-tree", "--write-tree", "--name-only", f"--merge-base={base}",
                      a, b, ok=(0, 1))
    head, _, messages = out.partition("\n\n")
    lines = head.split("\n")
    tree, names = lines[0].strip(), [l for l in lines[1:] if l]
    conflicts = {n: [] for n in names}
    for m in messages.split("\n"):
        # `CONFLICT (content): Merge conflict in <path>` and similar.
        if m.startswith("CONFLICT ("):
            kind = m[len("CONFLICT ("):m.index(")")]
            for n in names:
                if m.endswith(" " + n) or f" {n} " in m:
                    conflicts[n].append(kind)
    if status == 0:
        conflicts = {}
    return conflicts, tree


def hunks(repo, tree, path):
    """Line ranges `start-end` of the conflict markers of `path` in a merge result tree."""
    status, text = git(repo, "cat-file", "-p", f"{tree}:{path}", ok=(0, 128))
    if status != 0:
        return []
    out, start = [], None
    for i, line in enumerate(text.split("\n"), 1):
        if line.startswith("<<<<<<< "):
            start = i
        elif line.startswith(">>>>>>> ") and start is not None:
            out.append(f"{start}-{i}")
            start = None
    return out


def renames(repo, base, head):
    """{old path: new path} of the files that git sees renamed from `base` to `head`."""
    _, out = git(repo, "diff", "-M", "--name-status", base, head)
    pairs = {}
    for line in out.split("\n"):
        parts = line.split("\t")
        if len(parts) == 3 and parts[0].startswith("R"):
            pairs[parts[1]] = parts[2]
    return pairs
