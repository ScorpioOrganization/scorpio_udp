#!/usr/bin/env python3
"""Joins test coverage and proof coverage and writes the reports. scripts/coverage.sh calls it, docs/coverage.md explains it.

A line counts when the compiler made code for it. It is covered by tests when a test ran it, and covered by proofs when
it belongs to a function that Verus proved. Test code does not count.
"""

import argparse
import json
import re
import subprocess
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

# Covered by tests, by proofs, by both of them, and by any of them. Coverview shows them next to each other.
VIEWS = ("tests", "proofs", "both", "any")
# These functions come from `derive`. The compiler makes no coverage for them.
DERIVED = re.compile(r" as core::(clone|cmp|default|fmt|hash|marker)::")
# Modules that exist only for the proofs, such as `scheduler_check`, are never compiled.
ONLY_PROOF = re.compile(r"#\[cfg\(verus_only\)\]\s*(?:pub(?:\([a-z]+\))? )?mod (\w+)")


def without_generics(name):
    """`endpoint::Endpoint::<A>::poll` is `endpoint::Endpoint::poll`."""
    out, depth = "", 0
    for i, c in enumerate(name):
        arrow = c == ">" and name[i - 1 : i] == "-"
        if c == "<":
            if depth == 0:
                out = out.removesuffix("::")
            depth += 1
        elif c == ">" and not arrow:
            depth -= 1
        elif depth == 0:
            out += c
    return out


def split_outside_brackets(text, separator):
    depth = 0
    for i, c in enumerate(text):
        if c == "<":
            depth += 1
        elif c == ">" and text[i - 1 : i] != "-":
            depth -= 1
        if depth == 0 and text.startswith(separator, i):
            return text[:i], text[i + len(separator) :]
    return text, None


def function_key(name, crate):
    """One name for a function, for how the compiler and how Verus write it. A closure belongs to its function."""
    name = re.sub(r"\[[0-9a-f]+\]", "", name).replace(crate + "::", "")
    name = name.split("::{closure")[0]
    if not name.startswith("<"):
        return without_generics(name)
    head, rest = split_outside_brackets(name, ">")
    kind, trait = split_outside_brackets(head[1:], " as ")
    if trait is None:
        return without_generics(kind) + without_generics(rest)
    return f"<{without_generics(kind)} as {without_generics(trait)}>{without_generics(rest)}"


def test_code_lines(source):
    """The lines of `#[cfg(test)] mod name { ... }`. rustfmt puts the closing bracket below the start of `mod`."""
    lines = source.split("\n")
    found = set()
    for i, line in enumerate(lines):
        if line.strip() != "#[cfg(test)]" or i + 1 == len(lines) or not lines[i + 1].endswith("{"):
            continue
        end = line[: len(line) - len(line.lstrip())] + "}"
        last = next(k for k in range(i + 1, len(lines)) if lines[k] == end)
        found.update(range(i + 1, last + 2))
    return found


def read_lcov(text, relative):
    """The lines and branches of every file: `{file: {line: count}}` and `{file: {line: [(block, branch, count)]}}`."""
    lines, branches, file = {}, {}, None
    for record in text.splitlines():
        tag, _, value = record.partition(":")
        if tag == "SF":
            file = relative(value)
            lines[file], branches[file] = {}, defaultdict(list)
        elif tag == "DA":
            line, count = value.split(",")[:2]
            lines[file][int(line)] = int(count)
        elif tag == "BRDA":
            line, block, branch, count = value.split(",")
            branches[file][int(line)].append((block, branch, 0 if count == "-" else int(count)))
    return lines, branches


def read_diff(text):
    """The added lines of every file of `git diff --unified=0`."""
    added, file, line, left = defaultdict(set), None, 0, 0
    for record in text.splitlines():
        if left == 0 and record.startswith("+++ "):
            file = record[len("+++ b/") :] if record.startswith("+++ b/") else None
        elif left == 0 and record.startswith("@@"):
            start, _, count = re.match(r"@@ -\S+ \+(\d+)(,(\d+))? @@", record).groups()
            line, left = int(start), int(count or 1)
        elif left and record.startswith("+"):
            added[file].add(line)
            line, left = line + 1, left - 1
    return added


def proven_lines(functions, crate, verus, relative, only_proof):
    """The lines of the functions that Verus proved, as `{file: lines}`, and the names of the functions it did not."""
    if not verus["verification-results"]["success"] or not verus["verification-results"]["is-verifying-entire-crate"]:
        raise SystemExit(f"Verus did not prove all of {crate}")
    proved = {
        function_key(f["def-path"], crate)
        for module in verus["times-ms"]["smt"]["smt-run-module-times"]
        for f in module["function-breakdown"]
        if f["mode:"] == "exec" and f["success"]
    }
    functions = [f for f in functions if f"/{crate}/src/" in f["filenames"][0]]
    mangled = sorted({f["name"] for f in functions})
    plain = subprocess.run(["c++filt"], input="\n".join(mangled), capture_output=True, text=True, check=True).stdout
    keys = {name: function_key(text, crate) for name, text in zip(mangled, plain.splitlines(), strict=True)}

    # A proved function that the compiler does not know means that the names no longer match, for example after an
    # update of Verus. Its lines would count as not proved without anyone noticing.
    lost = {k for k in proved - set(keys.values()) if not DERIVED.search(k) and k.split("::")[0] not in only_proof}
    if lost:
        raise SystemExit(f"Proved functions of {crate} without coverage data: {', '.join(sorted(lost))}")

    lines, others = defaultdict(set), {}
    for f in functions:
        file, key = relative(f["filenames"][0]), keys[f["name"]]
        # A region is [first line, column, last line, column, ...].
        first, last = min(r[0] for r in f["regions"]), max(r[2] for r in f["regions"])
        if key in proved:
            lines[file].update(range(first, last + 1))
        else:
            others[key] = (file, first)
    return lines, others


def percent(part, whole):
    return f"{100 * part / whole:.2f}% ({part}/{whole})" if whole else "n/a"


class Report:
    """The coverage of a set of lines."""

    def __init__(self, lines, branches, proved):
        self.branches = branches
        self.views = {
            "tests": lines,
            "proofs": {f: {n: int(n in proved[f]) for n in own} for f, own in lines.items()},
            "both": {f: {n: int(c > 0 and n in proved[f]) for n, c in own.items()} for f, own in lines.items()},
            "any": {f: {n: int(c > 0 or n in proved[f]) for n, c in own.items()} for f, own in lines.items()},
        }

    def only(self, keep):
        """The part of the report for the lines in `keep`, as `{file: lines}`."""
        small = object.__new__(Report)
        cut = lambda data: {f: d for f, own in data.items() if (d := {n: c for n, c in own.items() if n in keep.get(f, ())})}
        small.views = {name: cut(data) for name, data in self.views.items()}
        small.branches = cut(self.branches)
        return small

    def count(self, view, files=None):
        counts = [c for f, own in self.views[view].items() if files is None or f in files for c in own.values()]
        return sum(c > 0 for c in counts), len(counts)

    def count_branches(self):
        counts = [c for own in self.branches.values() for line in own.values() for _, _, c in line]
        return sum(c > 0 for c in counts), len(counts)

    def row(self, name):
        cells = [percent(*self.count(view)) for view in VIEWS] + [percent(*self.count_branches())]
        return f"| {name} | {' | '.join(cells)} |"

    def write(self, out, root, about):
        """The directory that Coverview shows."""
        out.mkdir(parents=True)
        types = {}
        for view in VIEWS:
            types[view] = [f"{view}.info"]
            (out / f"{view}.info").write_text(
                "TN:\n" + "".join(
                    f"SF:{f}\n" + "".join(f"DA:{n},{c}\n" for n, c in sorted(own.items())) + "end_of_record\n"
                    for f, own in sorted(self.views[view].items())
                )
            )
        if any(self.branches.values()):
            (out / "branches.info").write_text(
                "TN:\n" + "".join(
                    f"SF:{f}\n"
                    + "".join(f"BRDA:{n},{b},{i},{c}\n" for n, all_ in sorted(own.items()) for b, i, c in all_)
                    + "end_of_record\n"
                    for f, own in sorted(self.branches.items()) if own
                )
            )
            types["branches"] = ["branches.info"]
        (out / "sources.txt").write_text(
            "".join(f"### FILE: {f}\n{(root / f).read_text()}\n" for f in sorted(self.views["tests"]))
        )
        (out / "config.json").write_text(json.dumps({**about, "datasets": {"coverage": types}}, indent=2))


def ranges(numbers):
    out = []
    for n in sorted(numbers):
        if out and out[-1][1] == n - 1:
            out[-1][1] = n
        else:
            out.append([n, n])
    return ", ".join(str(a) if a == b else f"{a}-{b}" for a, b in out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True, help="the repository")
    parser.add_argument("--data", type=Path, required=True, help="where coverage.sh put lcov.info, functions.json and verus.json")
    parser.add_argument("--crate", required=True, help="the crate that is proven")
    parser.add_argument("--leave-out", action="append", default=[], help="a crate that only tests use")
    parser.add_argument("--diff", type=Path, help="the change for the patch coverage")
    parser.add_argument("--base", default="", help="the commit that the change is compared with")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--repo", default="")
    parser.add_argument("--branch", default="")
    parser.add_argument("--commit", default="")
    args = parser.parse_args()
    root = args.root.resolve()

    def relative(path):
        return str(Path(path).relative_to(root))

    lines, branches = read_lcov((args.data / "lcov.info").read_text(), relative)
    for file in list(lines):
        parts = Path(file).parts
        if "src" not in parts or parts[-1] == "tests.rs" or any(crate in parts for crate in args.leave_out):
            del lines[file], branches[file]
            continue
        tests = test_code_lines((root / file).read_text())
        lines[file] = {n: c for n, c in lines[file].items() if n not in tests}
        branches[file] = {n: b for n, b in branches[file].items() if n not in tests}

    library = next(root.glob(f"**/crates/{args.crate}/src/lib.rs"))
    functions = json.loads((args.data / "functions.json").read_text())["data"][0]["functions"]
    verus = json.loads((args.data / "verus.json").read_text())
    only_proof = set(ONLY_PROOF.findall(library.read_text()))
    proved, others = proven_lines(functions, args.crate, verus, relative, only_proof)
    others = {k: at for k, at in others.items() if at[0] in lines and at[1] in lines[at[0]]}

    full = Report(lines, branches, proved)
    about = {
        "title": f"{args.repo.split('/')[-1]} coverage",
        "repo": args.repo,
        "branch": args.branch,
        "commit": args.commit,
        "timestamp": datetime.now(timezone.utc).isoformat(),
    }
    full.write(args.out / "full", root, about)
    table = [
        "### Coverage report",
        "",
        "| Report | Lines: tests | Lines: proofs | Lines: both | Lines: any | Branches: tests |",
        "| --- | --- | --- | --- | --- | --- |",
        full.row("Full tree"),
    ]
    if args.diff:
        added = read_diff(args.diff.read_text())
        patch, name = full.only(added), f"Patch (vs `{args.base[:8]}`)"
        if patch.count("tests")[1]:
            table.append(patch.row(name))
            title = f"{about['title']} of the patch"
            patch.write(args.out / "patch", root, {**about, "title": title, "branch": f"{args.branch} (vs {args.base[:8]})"})
        else:
            table.append(f"| {name} | no added line with code | | | | |")
    (args.out / "summary.md").write_text("\n".join(table) + "\n")

    details = ["Lines per crate: tests, proofs, both, any", ""]
    for crate in sorted({f.split("/src/")[0] for f in lines}):
        files = [f for f in lines if f.startswith(crate + "/src/")]
        details.append(f"{crate}: " + ", ".join(percent(*full.count(view, files)) for view in VIEWS))
    details += ["", f"Functions of {args.crate} without a proof", ""]
    details += [f"{file}:{line} {key}" for key, (file, line) in sorted(others.items(), key=lambda o: o[1])]
    details += ["", "Lines without a test and without a proof", ""]
    for file, own in sorted(full.views["any"].items()):
        if missing := [n for n, c in own.items() if not c]:
            details.append(f"{file}: {ranges(missing)}")
    (args.out / "details.txt").write_text("\n".join(details) + "\n")


if __name__ == "__main__":
    main()
