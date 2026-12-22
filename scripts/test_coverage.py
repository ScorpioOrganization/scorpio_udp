#!/usr/bin/env python3
"""Tests of coverage.py. scripts/coverage.sh runs them."""

import unittest
from collections import defaultdict

import coverage


def verus(*names, success=True, whole=True):
    functions = [{"def-path": n, "mode:": "exec", "success": True} for n in names]
    return {
        "verification-results": {"success": success, "is-verifying-entire-crate": whole},
        "times-ms": {"smt": {"smt-run-module-times": [{"function-breakdown": functions}]}},
    }


def function(name, first, last):
    return {"name": name, "filenames": ["/r/crates/core_x/src/a.rs"], "regions": [[first, 5, last, 6, 1, 0, 0, 0]]}


class Names(unittest.TestCase):
    def same(self, compiler, proof):
        self.assertEqual(coverage.function_key(compiler, "core_x"), coverage.function_key(proof, "core_x"))

    def test_the_compiler_and_verus_agree(self):
        self.same("core_x[20c1e6]::seq::to_wire", "seq::to_wire")
        self.same("<core_x[20c1e6]::stream::Stream>::open", "stream::Stream::open")
        self.same("<core_x[2]::endpoint::Endpoint<core[1]::net::Addr>>::poll", "endpoint::Endpoint::<A>::poll")
        self.same("<core_x[2]::wire::AckPairs<'_>>::from_bytes", "wire::AckPairs::<'a>::from_bytes")
        self.same("<core_x[2]::wire::Reason as core[1]::fmt::Debug>::fmt", "<wire::Reason as core::fmt::Debug>::fmt")
        self.same("<core_x[2]::q::Q<fn(u8) -> u8>>::push::<u8>", "q::Q::<F>::push")

    def test_a_closure_belongs_to_its_function(self):
        self.same("<core_x[2]::q::Q>::push::{closure#0}::{closure#1}", "q::Q::push")

    def test_other_functions_differ(self):
        key = coverage.function_key
        self.assertNotEqual(key("<core_x[2]::a::A>::new", "core_x"), key("<core_x[2]::b::A>::new", "core_x"))
        self.assertNotEqual(key("<a::A as x::T>::f", "core_x"), key("a::A::f", "core_x"))


class Proofs(unittest.TestCase):
    def lines(self, functions, result):
        return coverage.proven_lines(functions, "core_x", result, lambda p: p.removeprefix("/r/"), {"check"})

    def test_only_proved_functions_count(self):
        lines, others = self.lines([function("core_x::a::f", 3, 5), function("core_x::a::g", 8, 9)], verus("a::f"))
        self.assertEqual(lines, {"crates/core_x/src/a.rs": {3, 4, 5}})
        self.assertEqual(others, {"a::g": ("crates/core_x/src/a.rs", 8)})

    def test_a_name_that_does_not_match_is_an_error(self):
        with self.assertRaises(SystemExit):
            self.lines([function("core_x::a::f", 3, 5)], verus("a::f", "a::other"))
        self.lines([function("core_x::a::f", 3, 5)], verus("a::f", "check::x", "<a::A as core::clone::Clone>::clone"))

    def test_a_failed_or_partial_proof_is_an_error(self):
        for result in (verus("a::f", success=False), verus("a::f", whole=False)):
            with self.assertRaises(SystemExit):
                self.lines([function("core_x::a::f", 3, 5)], result)


class Lines(unittest.TestCase):
    def test_test_modules_are_found(self):
        source = "fn a() {\n}\n\n#[cfg(test)]\nmod tests {\n    fn t() {\n    }\n}\n\nfn b() {}\n#[cfg(test)]\nmod more;\n"
        self.assertEqual(coverage.test_code_lines(source), {4, 5, 6, 7, 8})

    def test_added_lines_of_a_diff(self):
        diff = (
            "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -3 +3,2 @@ fn x\n-old\n+++ y\n+new\n"
            "@@ -9,2 +10,0 @@\n-a\n-b\n@@ -20,0 +19 @@\n+c\n"
            "diff --git a/gone.rs b/gone.rs\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n"
        )
        self.assertEqual(coverage.read_diff(diff), {"x.rs": {3, 4, 19}})

    def test_the_views(self):
        lines = {"a": {1: 5, 2: 5, 3: 0, 4: 0}}
        report = coverage.Report(lines, {"a": {1: [("0", "0", 1), ("0", "1", 0)]}}, defaultdict(set, a={1, 3}))
        self.assertEqual([report.count(v) for v in coverage.VIEWS], [(2, 4), (2, 4), (1, 4), (3, 4)])
        self.assertEqual(report.count_branches(), (1, 2))
        patch = report.only({"a": {3, 4, 99}, "b": {1}})
        self.assertEqual([patch.count(v) for v in coverage.VIEWS], [(0, 2), (1, 2), (0, 2), (1, 2)])
        self.assertEqual(patch.count_branches(), (0, 0))


if __name__ == "__main__":
    unittest.main()
