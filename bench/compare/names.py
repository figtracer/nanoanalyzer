"""Item names as the compare scorers compare them. Python 3 standard library only."""

import re


def nospace(s):
    return re.sub(r"\s+", "", s)


def strip_generics(s):
    """Drops generic arguments, lifetimes (with a `+` before them) and spaces: the loose key
    that pairs an item whose container's generics changed."""
    s = re.sub(r"(\+\s*)?'[A-Za-z_][A-Za-z0-9_]*", "", s)
    s = re.sub(r"\s+", "", s)
    out, depth = [], 0
    for ch in s:
        if ch == "<" and out and (out[-1].isalnum() or out[-1] == "_"):
            depth += 1
        elif ch == ">" and depth:
            depth -= 1
        elif not depth:
            out.append(ch)
    return "".join(out)


def split_qname(q):
    """Container segments and name of a `::`-joined qualified name, keeping `<..>` intact."""
    parts, depth, cur, i = [], 0, "", 0
    while i < len(q):
        ch = q[i]
        depth += (ch == "<") - (ch == ">")
        if depth == 0 and q.startswith("::", i):
            parts.append(cur)
            cur = ""
            i += 2
            continue
        cur += ch
        i += 1
    parts.append(cur)
    return parts[:-1], parts[-1]


def sem_name(kind, container, name):
    """A name in sem's spelling: `Trait for Type` for a trait impl, no `impl` keyword,
    containers joined by `::`, no spaces."""
    def seg(s):
        m = re.match(r"^<(.*) as (.*)>$", s)
        return f"{m.group(2)}for{m.group(1)}" if m else s
    if kind == "impl":
        name = re.sub(r"^impl", "", name)
    return nospace("::".join([seg(c) for c in container] + [name]))


def sem_key_of(kind, qualified):
    """sem-style name of an item from its spaced qualified name (oracle or nanoanalyzer)."""
    if kind == "impl":
        i = qualified.rfind("::impl ")
        if i < 0:
            return sem_name("impl", [], qualified)
        cont, last = split_qname(qualified[:i])
        return sem_name("impl", cont + [last], qualified[i + 2:])
    cont, name = split_qname(qualified)
    return sem_name(kind, cont, name)
