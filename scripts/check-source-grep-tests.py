#!/usr/bin/env python3
"""Fail when a Rust test proves nothing but the presence of source text.

A test that loads its own crate's source with `include_str!` and then asserts
`source.contains("some snippet")` passes against any implementation that happens
to contain the snippet, including a completely broken one. Those tests look like
regression coverage in a diff and are worthless as a merge gate.

This check classifies every `#[test]` function in the Rust workspace:

  * source-text bindings are `let x = include_str!(...)`, a same-file helper
    that returns source text, and anything derived from them (`x.split(..)`,
    `x.find(..)`, a tuple element, a `for` loop variable, ...);
  * an assertion is *source-grep* when it looks at those bindings rather than
    handing them to production code;
  * an assertion is *behavioural evidence* only when it involves something the
    code produced - a binding that came out of a call, source text passed into
    production code, or a call made inside the assertion itself;
  * a test that uses source text and produces no behavioural evidence is a
    source-text-only test.

That last rule used to read "zero non-grep assertions", which a single
`assert_eq!(2 + 2, 4);` was enough to satisfy. A comparison between constants is
not evidence about an implementation.

The call rule used to be satisfied by one assertion that called anything
outside TEXT_METHODS: `assert_eq!(Some(1).unwrap(), 1);` cleared a test made
entirely of source greps (#640). A call now counts only when it could run code
of this workspace: a path or free call whose head is not the standard library
(INERT_CALL_HEADS), or a method whose chain starts from a name that is neither
the standard library nor a local bound without a call. `Some(1).unwrap()`,
`1.max(2)`, `"a".to_uppercase()` and `std::env::current_dir()` no longer count.
Names are not resolved, so a call to an undefined `made_up_name()` still
counts; that is the remaining hole. Requiring the call to involve the fixture
or a binding was measured and rejected: it misclassifies behavioural tests that
call production functions with literal arguments and bind nothing,
`assert_eq!(subtitle_style_label("Contrast"), "High contrast")` and
`assert_eq!(player_command_registry().iter().filter(..).count(), 1)`.
Resolving names against the workspace's `fn` index was measured too and breaks
the gate's fixture workspaces, which call production names they do not define.

Same-file neutral-named grep helpers (#641) are resolved to a fixpoint: a
non-method function in the same file whose body reaches a TEXT_METHODS call on
a parameter (or another same-file grep helper) without calling workspace
production code or constructing a domain struct literal is treated as an
inspection rather than production code, both when called inside an assertion
and when its result is bound to a local. Cross-module helpers stay out of
reach, matching `file_seeds`.

KNOWN FALSE POSITIVE, not fixed: source text handed to production code as a
*receiver* is read as inspection, so `assert!(source.parse::<T>().is_ok())` is
rejected although it runs code. `passed_into_a_call` recognises the argument
form, `parse(source)`. Accepting `source.<method>(..)` whenever the method is
outside TEXT_METHODS also accepts `source.to_uppercase().contains("x")` and
every other text operation nobody thought to list - TEXT_METHODS is a floor,
not a closed set - and telling a parser from a text helper by receiver method
needs type resolution this check does not have. Bind the result first
(`let parsed = source.parse::<T>();`): a bound call result already counts as
behaviour. No test in the workspace takes the rejected shape today.

Existing offenders are grandfathered by an explicit allowlist that may only
shrink. See the allowlist header for the rules and for the full list of what
this does not detect.

Usage:
  check-source-grep-tests.py [--root DIR] [--base-ref REF] [--require-base-ref]
                             [--list]
"""

from __future__ import annotations

import argparse
from collections import Counter
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

ALLOWLIST_PATH = ".github/source-grep-test-allowlist.txt"

# Attributes that introduce a test function.
TEST_ATTR = re.compile(r"#\[(?:[A-Za-z_][A-Za-z0-9_]*::)*test(?:\s*\(|\])")
FN_DECL = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")
LET_BINDING = re.compile(r"\blet\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*(?::[^=;]*)?=")
# `let (source, _) = (include_str!(..), 1);` binds through a tuple pattern.
LET_TUPLE = re.compile(r"\blet\s+(?:mut\s+)?\(([^)]*)\)\s*(?::[^=;]*)?=")
# `for source in files`, `for source in files.iter()`, `for source in
# [include_str!(..), include_str!(..)]` - a collection of source texts walked
# one element at a time. The iterable runs to the opening brace of the body.
FOR_BINDING = re.compile(
    r"\bfor\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s+in\s+([^{]*)\{"
)
CONST_BINDING = re.compile(
    r"\b(?:const|static)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:[^=;]*=\s*([^;]*);"
)
# A helper that hands back source text: `fn main_rs() -> &'static str {
# include_str!("main.rs") }`. Calling it is the same as writing the macro.
FN_SIGNATURE = re.compile(
    r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^>]*>)?\s*\([^()]*\)\s*->\s*([^{;]+)"
)
ASSERT_MACRO = re.compile(r"\bassert(?:_eq|_ne|_matches)?!\s*\(")
# `parse(sample).expect(..)` asserts too: it fails the test when production code
# cannot handle the input. So does `source.find(..).expect(..)`, about the text.
FALLIBLE_CALL = re.compile(r"\.(?:expect\s*\(|unwrap\s*\(\s*\))")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
# Any call: `parse(x)`, `x.len()`, `Type::new()`. Used to tell an assertion that
# runs code from one that only compares constants.
ANY_CALL = re.compile(r"([A-Za-z_][A-Za-z0-9_]*)\s*(?:::\s*[A-Za-z_][A-Za-z0-9_]*\s*)*\(")
# `include_str!` as a macro invocation, not as a substring of a longer name. An
# identifier such as `include_stream` contains the word and loads nothing;
# matching the substring set `uses_source` on a test that never touches source
# text, and the test was then reported as source-text-only with zero greps.
# Where the name is looked up in a *set* of identifiers the substring problem
# does not arise, so those sites are left alone.
INCLUDE_STR_MACRO = re.compile(r"\binclude_str\s*!")
# Source text read at runtime is the same binding as `include_str!`:
# `fs::read_to_string("src/main.rs")`, `std::fs::read(Path::new("x.rs"))`,
# `File::open("x.toml")`. Only a string literal ending in a source suffix counts;
# a runtime read of a data file is a fixture, not source text (#648).
RUNTIME_SOURCE_READ = re.compile(
    r"(?:\b(?:std\s*::\s*)?fs\s*::\s*(?:read_to_string|read)|\bFile\s*::\s*open)"
    r"\s*\(\s*(?=&?\s*(?:Path\s*::\s*new\s*\(\s*)?\"[^\"\\\n]*\.(?:rs|cs|xaml|toml)\"\s*\)*\s*[,)])"
)


def normalise_runtime_reads(src: str) -> str:
    """Rewrite runtime source reads to `include_str!(` so one binding rule covers both.

    The rewrite only feeds the analysis, never the repository, and keeps every
    newline so reported line numbers stay right.
    """
    return RUNTIME_SOURCE_READ.sub(
        lambda m: "include_str!(" + "\n" * m.group(0).count("\n"), src
    )
# Searching a string is not running the code under test, whatever the string is.
# Without this, a grep against a constant that the detector does not track as
# source text would count as evidence and clear the real greps beside it.
TEXT_METHODS = {
    "contains", "find", "rfind", "matches", "match_indices", "starts_with",
    "ends_with", "split", "splitn", "rsplit", "split_once", "rsplit_once",
    "lines", "chars", "bytes", "len", "count", "nth", "next", "trim",
    "to_string", "to_owned", "as_str", "is_empty", "iter", "collect",
}
# Standard Option/Result/Iterator/str combinators that may appear inside a
# same-file grep helper alongside TEXT_METHODS without running workspace code.
TEXT_HELPER_CHAIN_METHODS = {
    "unwrap", "expect", "unwrap_or", "unwrap_or_default", "unwrap_or_else",
    "is_some", "is_none", "is_ok", "is_err", "ok", "err",
    "as_ref", "as_deref", "cloned", "copied", "clone",
    "any", "all", "filter", "map", "filter_map", "find_map", "position",
    "enumerate", "take", "skip", "rev", "zip", "chain", "flatten", "flat_map",
    "strip_prefix", "strip_suffix", "trim_start", "trim_end",
    "trim_matches", "trim_start_matches", "trim_end_matches",
    "replace", "replacen", "to_lowercase", "to_uppercase",
    "to_ascii_lowercase", "to_ascii_uppercase", "eq_ignore_ascii_case",
    "is_ascii", "into_iter", "into_owned",
    "push", "push_str", "extend", "insert", "get", "first", "last",
    "checked_add", "checked_sub", "saturating_add", "saturating_sub",
    "min", "max", "cmp",
}
CALL_WITH_TURBOFISH = re.compile(
    r"([A-Za-z_][A-Za-z0-9_]*)\s*(?:::\s*(?:<[^()]*>|[A-Za-z_][A-Za-z0-9_]*)\s*)*\("
)
STRUCT_LITERAL = re.compile(r"\b[A-Z][A-Za-z0-9_]*\s*\{")
SELF_PARAM = re.compile(
    r"^(?:&\s*(?:'[A-Za-z_][A-Za-z0-9_]*\s*)?)?(?:mut\s+)?self\b"
)
# Rust keywords that can precede `(` without being a function call, e.g.
# `let (_, rest) = ...`, `if (a < b)`, `return (x, y)`.
RUST_KEYWORDS = {
    "let", "if", "else", "while", "match", "return", "for", "in", "as",
    "mut", "ref", "move", "async", "await", "loop", "break", "continue",
    "where", "fn", "pub", "use", "mod", "type", "impl", "trait", "struct",
    "enum", "const", "static", "unsafe", "extern",
}
# Path heads that name the standard library, its prelude constructors and its
# primitive types. A call through one of them runs no code of this workspace:
# `Some(1)`, `Box::new(2)`, `i32::max(1, 2)`, `std::env::current_dir()`. Without
# this set, `assert_eq!(Some(1).unwrap(), 1);` beside a wall of source greps was
# "a call" and cleared the whole test (#640).
INERT_CALL_HEADS = {
    "std", "core", "alloc",
    "Some", "Ok", "Err", "Option", "Result", "Box", "Rc", "Arc", "Cell",
    "RefCell", "Mutex", "RwLock", "String", "Vec", "VecDeque", "HashMap",
    "HashSet", "BTreeMap", "BTreeSet", "Default", "From", "Into", "ToString",
    "Iterator", "IntoIterator", "Path", "PathBuf", "Duration", "Cow",
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize",
    "i8", "i16", "i32", "i64", "i128", "isize", "f32", "f64",
}
# The leading `a::b::c` of a method chain, with an optional turbofish.
PATH_HEAD = re.compile(
    r"([A-Za-z_][A-Za-z0-9_]*)(?:\s*::\s*(?:<[^()]*>|[A-Za-z_][A-Za-z0-9_]*))*"
)


def mask_literals(src: str) -> str:
    """Return src with string/char/comment bodies blanked, length preserved.

    Brace and paren matching runs on the mask so that braces inside string
    literals (`r#"...{..."#`) and comments cannot desynchronise the parser.
    """
    out = list(src)
    i, n = 0, len(src)

    def blank(start: int, end: int) -> None:
        for k in range(start, min(end, n)):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = src[i]
        if c == "/" and i + 1 < n and src[i + 1] == "/":
            j = src.find("\n", i)
            j = n if j == -1 else j
            blank(i, j)
            i = j
            continue
        if c == "/" and i + 1 < n and src[i + 1] == "*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        if c == "r" and i + 1 < n and src[i + 1] in '#"':
            j = i + 1
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                terminator = '"' + "#" * hashes
                end = src.find(terminator, j + 1)
                end = n if end == -1 else end + len(terminator)
                blank(i, end)
                i = end
                continue
        if c == '"':
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            blank(i, j)
            i = j
            continue
        if c == "'":
            # Character literal, but `'a` is a lifetime. Only mask when it closes.
            j = i + 1
            if j < n and src[j] == "\\":
                j += 2
            elif j < n:
                j += 1
            if j < n and src[j] == "'":
                blank(i, j + 1)
                i = j + 1
                continue
        i += 1
    return "".join(out)


def match_delimiter(mask: str, open_at: int, opener: str, closer: str) -> int:
    """Index just past the delimiter closing the one at open_at, or -1."""
    depth = 0
    for i in range(open_at, len(mask)):
        if mask[i] == opener:
            depth += 1
        elif mask[i] == closer:
            depth -= 1
            if depth == 0:
                return i + 1
    return -1


@dataclass
class TestFn:
    name: str
    line: int
    body: str
    body_mask: str
    # Offsets of the body in the file, so a declaration can be placed inside it.
    start: int = 0
    end: int = 0


def find_tests(src: str, mask: str) -> list[TestFn]:
    tests: list[TestFn] = []
    for attr in TEST_ATTR.finditer(mask):
        decl = FN_DECL.search(mask, attr.end())
        if not decl:
            continue
        # Guard against an attribute that belongs to something else entirely.
        between = mask[attr.end() : decl.start()]
        if "{" in between:
            continue
        brace = mask.find("{", decl.end())
        if brace == -1:
            continue
        end = match_delimiter(mask, brace, "{", "}")
        if end == -1:
            continue
        tests.append(
            TestFn(
                name=decl.group(1),
                line=src.count("\n", 0, attr.start()) + 1,
                body=src[brace:end],
                body_mask=mask[brace:end],
                start=brace,
                end=end,
            )
        )
    return tests


def statement_spans(body: str, body_mask: str) -> list[tuple[int, int]]:
    """Split a function body into top-level-ish statements on `;` outside literals."""
    spans, start = [], 0
    for i, ch in enumerate(body_mask):
        if ch == ";":
            spans.append((start, i))
            start = i + 1
    if start < len(body):
        spans.append((start, len(body)))
    return spans


def _rhs_runs_workspace_code(
    rhs: str, tracked: set[str], grep_helpers: set[str] | frozenset[str]
) -> bool:
    """Does `rhs` invoke any call outside TEXT_METHODS, std combinators, and grep_helpers?"""
    for call in CALL_WITH_TURBOFISH.finditer(rhs):
        head = call.group(1)
        if head in TEXT_METHODS or head in RUST_KEYWORDS:
            continue
        before = rhs[: call.start()].rstrip(" \t\r\n")
        if not before.endswith("."):
            if head in INERT_CALL_HEADS or head in grep_helpers or "assert" in head.lower():
                continue
            return True
        if head not in TEXT_HELPER_CHAIN_METHODS:
            return True
    return False


def source_bindings(
    body: str,
    body_mask: str,
    seeds: set[str],
    grep_helpers: set[str] | frozenset[str] = frozenset(),
) -> tuple[set[str], set[str], set[str]]:
    """(direct, derived, production) names bound in the body.

    Direct names are bound straight from `include_str!` (or from a helper that
    returns source text - see `file_seeds`). Derived names are cut out of a
    direct one (`window.find(..)`, `playback.split(..)`, or a same-file grep
    helper) and therefore describe the text rather than anything the code did
    with it.

    Production names are everything else that was bound from a call:
    `let output = Command::new(script)`, `let cues = parse_srt(sample)`. They
    hold what the code under test produced, so an assertion that mentions one is
    evidence that something was actually executed.

    Resolution runs to a fixpoint because a `for` loop can bind from a
    collection declared after it in source order inside a nested block.
    """
    direct, derived, production = set(seeds), set(), set()

    def classify_rhs(names: set[str], rhs: str) -> None:
        rhs_idents = set(IDENT.findall(rhs))
        if "include_str" in rhs_idents:
            direct.update(names)
            return
        stripped = rhs.lstrip().lstrip("&*").lstrip()
        head = IDENT.match(stripped)
        if head and head.group(0) in direct | derived:
            # Cutting text out of the source (`source.split(..)`, `&source[a..]`)
            # keeps describing the text. Handing it to production code through
            # receiver syntax - `sample.parse().unwrap()` - does not: the result
            # is what the code made of the text, so asserting on it is
            # behaviour, not inspection.
            tail = stripped[head.end() :].lstrip()
            method = re.match(r"\.\s*([A-Za-z_][A-Za-z0-9_]*)\s*[(:<]", tail)
            if method and method.group(1) not in TEXT_METHODS:
                production.update(names - direct - derived)
                return
            derived.update(names)
            return
        if grep_helpers and (rhs_idents & grep_helpers):
            if not _rhs_runs_workspace_code(rhs, direct | derived, grep_helpers):
                if rhs_idents & (direct | derived):
                    derived.update(names)
                return
        if ANY_CALL.search(rhs):
            production.update(names - direct - derived)

    for _ in range(4):
        before = (len(direct), len(derived), len(production))
        for start, end in statement_spans(body, body_mask):
            stmt_mask = body_mask[start:end]
            tuple_let = LET_TUPLE.search(stmt_mask)
            if tuple_let:
                # Read the right-hand side from the mask so that a string
                # literal that merely mentions a name cannot be mistaken for
                # code that uses it.
                classify_rhs(
                    set(IDENT.findall(tuple_let.group(1))),
                    stmt_mask[tuple_let.end() :],
                )
                continue
            let = LET_BINDING.search(stmt_mask)
            if let:
                classify_rhs({let.group(1)}, stmt_mask[let.end() :])
        for loop in FOR_BINDING.finditer(body_mask):
            iterable = loop.group(2)
            names = set(IDENT.findall(iterable))
            if "include_str" in names:
                direct.add(loop.group(1))
            elif names & (direct | derived):
                derived.add(loop.group(1))
        if (len(direct), len(derived), len(production)) == before:
            break
    return direct, derived, production - direct - derived


def assertions(body: str, body_mask: str) -> list[tuple[str, str, bool]]:
    """(original, masked, is_macro) text of every assertion in the body.

    An assertion is an assert-family macro - classified by its arguments - or a
    fallible call that panics on failure, classified by the whole statement it
    sits in, since that is what names the value being unwrapped.

    The two are distinguished because a fallible call is a much weaker signal: a
    macro is written to check something, while `.unwrap()` also appears in
    routine setup that asserts nothing about the subject under test.
    """
    args: list[tuple[str, str, bool]] = []
    for m in ASSERT_MACRO.finditer(body_mask):
        open_at = body_mask.index("(", m.start())
        end = match_delimiter(body_mask, open_at, "(", ")")
        if end == -1:
            continue
        args.append(
            (body[open_at + 1 : end - 1], body_mask[open_at + 1 : end - 1], True)
        )
    for start, end in statement_spans(body, body_mask):
        statement_mask = body_mask[start:end]
        if not FALLIBLE_CALL.search(statement_mask):
            continue
        if ASSERT_MACRO.search(statement_mask):
            continue  # already counted through its arguments
        args.append((body[start:end], statement_mask, False))
    return args


def passed_into_a_call(
    head: str, tail: str, grep_helpers: set[str] | frozenset[str] = frozenset()
) -> bool:
    """Is this occurrence handed to a function whole, as `parse(sample)`?

    Text passed into production code and then asserted on is behaviour, whatever
    loaded the text. Everything else - slicing it, comparing it, measuring it -
    is an assertion about the text itself.
    """
    if tail.lstrip(" \t\r\n")[:1] not in {",", ")"}:
        return False
    before = head.rstrip(" \t\r\n").rstrip("&*").rstrip(" \t\r\n")
    if not before.endswith("("):
        return False
    callee = before[:-1].rstrip(" \t\r\n")
    name = re.search(r"[A-Za-z0-9_]+$", callee)
    if not name:
        return False
    # `assert_source_contains(source, ..)` and same-file helpers whose bodies
    # only inspect text (`grep_helpers`, #641) are not production code.
    # Cross-module helpers remain out of reach, matching `file_seeds`.
    callee_name = name.group(0)
    return "assert" not in callee_name.lower() and callee_name not in grep_helpers


def inspects_source_text(
    arg_mask: str,
    direct: set[str],
    derived: set[str],
    grep_helpers: set[str] | frozenset[str] = frozenset(),
) -> bool:
    """Does this assertion look *at* source text rather than run code on it?

    `source.contains("x")`, `assert_eq!(source, expected)` and `renderer < gtk`
    (indices cut out of the text) all look at it. `parse(sample).len()` hands the
    text to production code and asserts on what came back.
    """
    if set(IDENT.findall(arg_mask)) & derived:
        return True
    for name in direct | {"include_str"}:
        for match in re.finditer(rf"\b{re.escape(name)}\b", arg_mask):
            head, tail = arg_mask[: match.start()], arg_mask[match.end() :]
            if name == "include_str":
                # Rust accepts any macro delimiter: include_str!(..), ![..], !{..}.
                call = re.match(r"!\s*(?:\([^()]*\)|\[[^\[\]]*\]|\{[^{}]*\})", tail)
                if not call:
                    continue
                tail = tail[call.end() :]
            if not passed_into_a_call(head, tail, grep_helpers):
                return True
    return False


def bound_names(body_mask: str) -> set[str]:
    """Every name a `let`, a tuple `let` or a `for` binds in the body."""
    names: set[str] = set()
    for m in LET_BINDING.finditer(body_mask):
        names.add(m.group(1))
    for m in LET_TUPLE.finditer(body_mask):
        names.update(IDENT.findall(m.group(1)))
    for m in FOR_BINDING.finditer(body_mask):
        names.add(m.group(1))
    return names - {"mut", "ref"}


def receiver_root(arg_mask: str, dot: int) -> str:
    """The expression a method chain starts from, read backwards from its `.`.

    `Some(1).unwrap()` -> `Some(1)`, `recorder.steps().len()` -> `recorder`,
    `"x".len()` (masked to blanks) -> ``, `(a, b).0.max()` -> `(a, b)`.
    """
    i = dot
    start = dot
    while True:
        j = i - 1
        while j >= 0 and arg_mask[j] in " \t\r\n?":
            j -= 1
        if j < 0:
            return arg_mask[start:dot].strip()
        if arg_mask[j] in ")]":
            closer = arg_mask[j]
            opener = "(" if closer == ")" else "["
            depth, k = 0, j
            while k >= 0:
                if arg_mask[k] == closer:
                    depth += 1
                elif arg_mask[k] == opener:
                    depth -= 1
                    if depth == 0:
                        break
                k -= 1
            if k < 0:
                return arg_mask[start:dot].strip()
            j = k - 1
            # A call or an index: the callee or the indexed value precedes it.
            while j >= 0 and arg_mask[j] in " \t":
                j -= 1
            if j < 0 or not (arg_mask[j].isalnum() or arg_mask[j] in "_>"):
                start = k
                i = k
                if j >= 0 and arg_mask[j] == ".":
                    i = j
                    continue
                return arg_mask[start:dot].strip()
        # An identifier, a number or a `path::segment`, possibly turbofished.
        while j >= 0 and (arg_mask[j].isalnum() or arg_mask[j] in "_:<>"):
            j -= 1
        start = j + 1
        if j >= 0 and arg_mask[j] == ".":
            i = j
            continue
        return arg_mask[start:dot].strip()


def runs_workspace_code(
    arg_mask: str,
    call: re.Match[str],
    inert_locals: set[str],
    grep_helpers: set[str] | frozenset[str] = frozenset(),
) -> bool:
    """Could this call run code of the workspace rather than only std on literals?

    A path or free call counts unless its head is the standard library
    (`Some(..)`, `Box::new(..)`, `i32::max(..)`, `std::env::current_dir()`) or a
    same-file grep helper (#641). A method call counts only when its chain starts
    from a name that is neither inert nor a local bound without a call:
    `Some(1).unwrap()`, `"x".len()`, `1.max(2)` and `n.max(2)` after `let n = 1;`
    run nothing of the subject. A chain that starts from a call is decided by
    that call, which is matched on its own.
    """
    head = call.group(1)
    if head in TEXT_METHODS:
        return False
    before = arg_mask[: call.start()].rstrip(" \t\r\n")
    if not before.endswith("."):
        return head not in INERT_CALL_HEADS and head not in grep_helpers
    root = receiver_root(arg_mask, len(before) - 1)
    # A literal (blanked by the mask), a number, or a parenthesised / array
    # expression: whatever calls it holds are matched on their own.
    first = PATH_HEAD.match(root)
    if not first:
        return False
    if root[first.end() :].lstrip().startswith("("):
        return False  # the chain starts from a call, decided by that call
    name = first.group(1)
    return name not in INERT_CALL_HEADS and name not in inert_locals


def is_behavioural_evidence(
    arg_mask: str,
    direct: set[str],
    derived: set[str],
    production: set[str],
    inert_locals: set[str] = frozenset(),
    grep_helpers: set[str] | frozenset[str] = frozenset(),
) -> bool:
    """Does this non-grep assertion show that code was actually executed?

    Counting every non-grep assertion as behaviour let a single unrelated
    assertion - `assert_eq!(2 + 2, 4);` - clear a test made entirely of source
    greps. An assertion is evidence only when it involves something the code
    produced:

      * it mentions a binding that came out of a call (`cues`, `output`); or
      * it hands source text into production code (`parse_srt(sample).len()`);
        or
      * it calls something itself, where searching a string does not count
        (`assert_eq!(parse("x"), Ok(1))` does, `SOME_CONST.contains("x")` does
        not).

    A comparison between constants mentions no binding and calls nothing, so it
    proves nothing about the implementation and does not launder a source grep.
    """
    names = set(IDENT.findall(arg_mask))
    if names & production:
        return True
    if names & (direct | derived) or "include_str" in names:
        # The caller already established this is not an inspection, so the text
        # is being handed to production code.
        return True
    return any(
        runs_workspace_code(arg_mask, call, inert_locals, grep_helpers)
        for call in ANY_CALL.finditer(arg_mask)
    )


def classify(
    test: TestFn,
    seeds: set[str],
    grep_helpers: set[str] | frozenset[str] = frozenset(),
) -> tuple[bool, int, int, bool]:
    """(is_source_text_only, grep_assertions, behavioural_assertions, uses_source)."""
    direct, derived, production = source_bindings(
        test.body, test.body_mask, seeds, grep_helpers
    )
    uses_source = bool(INCLUDE_STR_MACRO.search(test.body_mask)) or bool(
        seeds & set(IDENT.findall(test.body_mask))
    )
    inert_locals = bound_names(test.body_mask) - direct - derived - production
    grep_count = evidence_count = 0
    for _, arg_mask, is_macro in assertions(test.body, test.body_mask):
        if inspects_source_text(arg_mask, direct, derived, grep_helpers):
            grep_count += 1
            continue
        if not is_behavioural_evidence(
            arg_mask, direct, derived, production, inert_locals, grep_helpers
        ):
            continue
        if not is_macro and not (
            set(IDENT.findall(arg_mask)) & (direct | derived | {"include_str"})
        ):
            # A bare `.unwrap()` that never touches the fixture is setup, not an
            # assertion: `std::env::current_dir().unwrap()` beside a wall of
            # source greps says nothing about the subject under test.
            continue
        evidence_count += 1
    return (
        uses_source and evidence_count == 0,
        grep_count,
        evidence_count,
        uses_source,
    )


def file_seeds(
    src: str, mask: str
) -> tuple[list[tuple[str, int, bool]], set[str]]:
    """(constant names, helper function names) that stand for source text.

    They are returned separately because they are used differently. A constant
    is referred to by name, so it seeds every test that mentions it. A helper
    seeds a test only when that test *calls* it: seeding by mention meant a test
    with a local binding of the same name - `let fixture = make_value();` beside
    a file-level `fn fixture() -> &str { include_str!(..) }` - had its own value
    classified as source text and was rejected.

    A helper such as

        fn window_source() -> &'static str { include_str!("window.rs") }

    is `include_str!` behind one indirection, so calling it must seed the same
    bindings the macro would. Only functions declared in the same file are
    resolved: a helper in another module is not followed.
    """
    # Every const declaration, with where it is and whether it holds source text:
    # a const declared inside one test is that test's alone (see `seeds_for`).
    constants: list[tuple[str, int, bool]] = []
    helpers: set[str] = set()
    for m in CONST_BINDING.finditer(mask):
        rhs = mask[m.start(2) : m.end(2)]
        constants.append((m.group(1), m.start(), bool(INCLUDE_STR_MACRO.search(rhs))))
    for m in FN_SIGNATURE.finditer(mask):
        # Only a function that hands back the text itself is source text. A
        # helper that parses a fixture and returns a value is production code,
        # and treating it as source text would flag every test that uses it.
        if "str" not in m.group(2) and "String" not in m.group(2):
            continue
        brace = mask.find("{", m.end())
        if brace == -1:
            continue
        end = match_delimiter(mask, brace, "{", "}")
        if end == -1 or not INCLUDE_STR_MACRO.search(mask[brace:end]):
            continue
        helpers.add(m.group(1))
    return constants, helpers


def scoped_source_constants(
    test: TestFn, constants: list[tuple[str, int, bool]], tests: list[TestFn]
) -> set[str]:
    """The source-text constants visible in `test`.

    A const declared inside a test body is scoped to that body, as in Rust: it
    neither seeds other tests nor is seeded by a same-named const elsewhere.
    File-level consts seed every test, unless the test declares its own const
    of that name, which shadows it.
    """
    def inside(pos: int, fn: TestFn) -> bool:
        return fn.start <= pos < fn.end

    local = {name for name, pos, _ in constants if inside(pos, test)}
    local_source = {name for name, pos, source in constants if source and inside(pos, test)}
    file_level_source = {
        name
        for name, pos, source in constants
        if source and not any(inside(pos, fn) for fn in tests)
    }
    return (file_level_source - local) | local_source


def seeds_for(test: TestFn, constants: set[str], helpers: set[str]) -> set[str]:
    """The seed names this test actually reaches: constants it mentions, helpers
    it calls."""
    mentioned = set(IDENT.findall(test.body_mask))
    called = {
        name
        for name in helpers
        if re.search(rf"\b{re.escape(name)}\s*\(", test.body_mask)
    }
    return (constants & mentioned) | called


def _split_top_level(text: str, sep: str = ",") -> list[str]:
    """Split `text` on `sep` at delimiter depth 0."""
    parts: list[str] = []
    depth = 0
    start = 0
    for i, ch in enumerate(text):
        if ch in "([<{":
            depth += 1
        elif ch in ")]>}":
            depth = max(0, depth - 1)
        elif ch == sep and depth == 0:
            parts.append(text[start:i])
            start = i + 1
    parts.append(text[start:])
    return parts


def _parse_fn_params(params_mask: str) -> tuple[bool, set[str]]:
    """Return `(is_method, parameter_names)` from a masked Rust parameter list."""
    params: set[str] = set()
    for raw in _split_top_level(params_mask):
        part = raw.strip()
        if not part:
            continue
        if SELF_PARAM.match(part):
            return True, set()
        pat = part.split(":", 1)[0].strip()
        pat = re.sub(r"^(?:ref\s+|mut\s+)+", "", pat)
        for ident in IDENT.findall(pat):
            if ident not in {"mut", "ref", "_"}:
                params.add(ident)
    return False, params


def _find_helper_fns(
    src: str, mask: str, test_starts: set[int]
) -> list[tuple[str, set[str], str, str]]:
    """Every non-test, non-method `fn` with a body in the file."""
    fns: list[tuple[str, set[str], str, str]] = []
    n = len(mask)
    for decl in FN_DECL.finditer(mask):
        name = decl.group(1)
        i = decl.end()
        while i < n and mask[i] in " \t\r\n":
            i += 1
        if i < n and mask[i] == "<":
            after_gen = match_delimiter(mask, i, "<", ">")
            if after_gen == -1:
                continue
            i = after_gen
            while i < n and mask[i] in " \t\r\n":
                i += 1
        if i >= n or mask[i] != "(":
            continue
        after_params = match_delimiter(mask, i, "(", ")")
        if after_params == -1:
            continue
        params_mask = mask[i + 1 : after_params - 1]
        is_method, params = _parse_fn_params(params_mask)
        if is_method:
            continue
        brace = mask.find("{", after_params)
        semi = mask.find(";", after_params)
        if brace == -1 or (semi != -1 and semi < brace):
            continue
        if brace in test_starts:
            continue
        end = match_delimiter(mask, brace, "{", "}")
        if end == -1:
            continue
        fns.append((name, params, src[brace:end], mask[brace:end]))
    return fns


def _body_is_grep_helper(
    params: set[str],
    body: str,
    body_mask: str,
    known_grep_helpers: set[str],
) -> bool:
    """True when a same-file helper only inspects its parameter(s) as text.

    A helper that calls production code, parses through receiver syntax
    (`source.parse()`), or constructs a domain struct literal is production
    code, not a grep helper.
    """
    if not params:
        return False
    if STRUCT_LITERAL.search(body_mask):
        return False
    direct, derived, production = source_bindings(
        body, body_mask, params, known_grep_helpers
    )
    if production:
        return False
    tracked = direct | derived

    # Must reach a TEXT_METHODS call on a parameter/derived local, derive from
    # a parameter, or pass a parameter/derived local to a known grep helper.
    tracked_alt = "|".join(re.escape(n) for n in sorted(tracked))
    methods_alt = "|".join(re.escape(m) for m in sorted(TEXT_METHODS))
    reaches_text = bool(derived) or bool(
        re.search(rf"\b(?:{tracked_alt})\s*\.\s*(?:{methods_alt})\s*[(:<]", body_mask)
    )
    if not reaches_text and known_grep_helpers:
        for call in CALL_WITH_TURBOFISH.finditer(body_mask):
            callee = call.group(1)
            if callee in known_grep_helpers or "assert" in callee.lower():
                open_at = call.end() - 1
                close_at = match_delimiter(body_mask, open_at, "(", ")")
                if close_at != -1 and (
                    set(IDENT.findall(body_mask[open_at + 1 : close_at - 1])) & tracked
                ):
                    reaches_text = True
                    break
    if not reaches_text:
        return False

    # Reject if any call in the body runs workspace production code.
    for call in CALL_WITH_TURBOFISH.finditer(body_mask):
        head = call.group(1)
        if head in TEXT_METHODS or head in RUST_KEYWORDS:
            continue
        before = body_mask[: call.start()].rstrip(" \t\r\n")
        if not before.endswith("."):
            if (
                head in INERT_CALL_HEADS
                or head in known_grep_helpers
                or "assert" in head.lower()
            ):
                continue
            return False
        if head not in TEXT_HELPER_CHAIN_METHODS:
            return False
    return True


def file_grep_helpers(src: str, mask: str, tests: list[TestFn]) -> set[str]:
    """Same-file neutral-named helpers whose bodies only inspect text (#641).

    Resolved to a fixpoint so a helper calling another same-file grep helper is
    also recognised. Same-file only, matching `file_seeds`: a cross-module
    helper stays out of reach. When a file defines multiple functions with the
    same name, the name counts only if every definition is a grep helper.
    """
    test_starts = {t.start for t in tests}
    by_name: dict[str, list[tuple[set[str], str, str]]] = {}
    for name, params, body, body_mask in _find_helper_fns(src, mask, test_starts):
        by_name.setdefault(name, []).append((params, body, body_mask))

    grep_helpers: set[str] = set()
    for _ in range(4):
        before = len(grep_helpers)
        for name, defs in by_name.items():
            if name in grep_helpers:
                continue
            if all(
                _body_is_grep_helper(params, body, body_mask, grep_helpers)
                for params, body, body_mask in defs
            ):
                grep_helpers.add(name)
        if len(grep_helpers) == before:
            break
    return grep_helpers


def scan(root: Path) -> tuple[list[tuple[str, TestFn, int, int]], set[str], dict[str, int]]:
    """(offenders, keys still bound to source text, how many tests each key hits).

    The second set is what the allowlist ledger is keyed on. An entry may be
    deleted only once its test has stopped *reading* source text altogether -
    acquiring one behavioural assertion is not progress, it is laundering.

    Keying this on "a visible grep survives" was itself drainable: moving
    `source.contains(..)` into a same-file helper whose name does not contain
    "assert" makes the grep invisible to this check (a disclosed gap), the entry
    goes stale, and the check then demands the ledger line be deleted. Keying it
    on "the test still binds source text at all" removes that route: the helper
    call does not remove the `include_str!`. The cost is the opposite direction
    - a test genuinely rewritten to assert on behaviour while still loading a
    source file keeps its ledger line until someone deletes it by hand, which
    the check never rejects.

    The third is there because `path::function` is not a unique identity.
    """
    findings: list[tuple[str, TestFn, int, int]] = []
    still_binding: set[str] = set()
    key_counts: dict[str, int] = {}
    rust_root = root / "rust"
    for path in sorted(rust_root.rglob("*.rs")):
        if "target" in path.parts:
            continue
        src = normalise_runtime_reads(path.read_text(encoding="utf-8", errors="replace"))
        if "#[test" not in src and "#[tokio::test" not in src:
            continue
        mask = mask_literals(src)
        constants, helpers = file_seeds(src, mask)
        rel = path.relative_to(root).as_posix()
        tests = find_tests(src, mask)
        grep_helpers = file_grep_helpers(src, mask, tests)
        for test in tests:
            key = f"{rel}::{test.name}"
            key_counts[key] = key_counts.get(key, 0) + 1
            visible = scoped_source_constants(test, constants, tests)
            only, grep, behav, uses_source = classify(
                test, seeds_for(test, visible, helpers), grep_helpers
            )
            if only:
                findings.append((rel, test, grep, behav))
            if uses_source:
                still_binding.add(key)
    scan_csharp(root, findings, still_binding, key_counts)
    return findings, still_binding, key_counts


# --- C# test projects (#648) --------------------------------------------------
CS_TEST_ATTR = re.compile(r"\[\s*(?:Fact|Theory)\b[^\]]*\]")
CS_METHOD = re.compile(r"\b(?:void|Task(?:<[^>]*>)?)\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(")
CS_SOURCE_READ = re.compile(r"\bFile\s*\.\s*ReadAll(?:Text|Lines)(?:Async)?\s*\(")
CS_SOURCE_LITERAL = re.compile(r"\"[^\"\n]*\.(?:cs|xaml|rs|toml)\"")
CS_ASSERT = re.compile(r"\bAssert\s*\.\s*([A-Za-z]+)\s*\(")
CS_TEXT_METHODS = {
    "Contains", "Matches", "IsMatch", "StartsWith", "EndsWith", "IndexOf", "Replace",
    "Trim", "Split", "ToString", "Any", "Count", "Where", "Select", "Join", "ToLower",
    "ToLowerInvariant", "Substring", "Regex", "Match",
}


def mask_csharp(src: str) -> str:
    """Blank comments and string contents, keeping length and newlines."""
    out = list(src)
    i, n = 0, len(src)

    def blank(a: int, b: int) -> None:
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        two = src[i : i + 2]
        if two == "//":
            j = src.find("\n", i)
            j = n if j == -1 else j
            blank(i, j)
            i = j
        elif two == "/*":
            j = src.find("*/", i + 2)
            j = n if j == -1 else j + 2
            blank(i, j)
            i = j
        elif src[i] == '"' or src[i : i + 2] in ('@"', '$"'):
            verbatim = src[i] == "@" or src[i : i + 3] in ('$@"', '@$"')
            j = src.index('"', i) + 1
            while j < n:
                if src[j] == "\\" and not verbatim:
                    j += 2
                    continue
                if src[j] == '"':
                    if verbatim and src[j + 1 : j + 2] == '"':
                        j += 2
                        continue
                    break
                j += 1
            blank(src.index('"', i) + 1, min(j, n))
            i = j + 1
        else:
            i += 1
    return "".join(out)


def scan_csharp(
    root: Path,
    findings: list,
    still_binding: set[str],
    key_counts: dict[str, int],
) -> None:
    tests_root = root / "tests"
    if not tests_root.is_dir():
        return
    for path in sorted(tests_root.rglob("*.cs")):
        if {"bin", "obj"} & set(path.parts):
            continue
        src = path.read_text(encoding="utf-8", errors="replace")
        if "[Fact" not in src and "[Theory" not in src:
            continue
        mask = mask_csharp(src)
        rel = path.relative_to(root).as_posix()
        for attr in CS_TEST_ATTR.finditer(mask):
            decl = CS_METHOD.search(mask, attr.end())
            if not decl:
                continue
            brace = mask.find("{", decl.end())
            if brace == -1 or ";" in mask[decl.end() : brace] or "=>" in mask[decl.end() : brace]:
                continue
            end = match_delimiter(mask, brace, "{", "}")
            if end == -1:
                continue
            body, body_mask = src[brace:end], mask[brace:end]
            test = TestFn(
                name=decl.group(1),
                line=src.count("\n", 0, attr.start()) + 1,
                body=body,
                body_mask=body_mask,
                start=brace,
                end=end,
            )
            key = f"{rel}::{test.name}"
            key_counts[key] = key_counts.get(key, 0) + 1
            only, grep, behav, uses_source = classify_csharp(test)
            if only:
                findings.append((rel, test, grep, behav))
            if uses_source:
                still_binding.add(key)


def classify_csharp(test: TestFn) -> tuple[bool, int, int, bool]:
    names: set[str] = set()
    paths: set[str] = set()
    body, mask = test.body, test.body_mask
    # A name bound from an expression mentioning a source-file literal is a path.
    for m in re.finditer(r"\b(?:var|string)\s+([A-Za-z_]\w*)\s*=\s*([^;]*);", body):
        if CS_SOURCE_LITERAL.search(m.group(2)):
            paths.add(m.group(1))
    for m in re.finditer(
        r"\b(?:var|string|string\[\]|IEnumerable<string>)\s+([A-Za-z_]\w*)\s*=\s*([^;]*);", body
    ):
        rhs = m.group(2)
        read = CS_SOURCE_READ.search(rhs)
        if read and (
            CS_SOURCE_LITERAL.search(rhs) or set(IDENT.findall(rhs)) & paths
        ):
            names.add(m.group(1))
        elif set(IDENT.findall(rhs)) & names:
            names.add(m.group(1))
    if not names:
        return False, 0, 0, False
    grep = evidence = 0
    for a in CS_ASSERT.finditer(mask):
        close = match_delimiter(mask, mask.index("(", a.start()), "(", ")")
        arg = mask[a.end() : close]
        if not (set(IDENT.findall(arg)) & names):
            evidence += 1
            continue
        calls = {c.group(1) for c in ANY_CALL.finditer(arg)} - CS_TEXT_METHODS
        if calls - {"Assert"}:
            evidence += 1
        else:
            grep += 1
    return evidence == 0, grep, evidence, True


def read_allowlist(text: str) -> list[str]:
    entries = []
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            entries.append(line)
    return entries


NULL_SHA = "0" * 40


def git_show(root: Path, ref: str, path: str) -> str | None:
    proc = subprocess.run(
        ["git", "-C", str(root), "show", f"{ref}:{path}"],
        capture_output=True,
        text=True,
    )
    return proc.stdout if proc.returncode == 0 else None


def base_allowlist_state(root: Path, ref: str) -> tuple[str, str | None]:
    """("present"|"absent"|"unreachable", text).

    The growth guard is the only rule that catches a new offender added
    together with its allowlist entry, so it must fail closed. `git show` alone
    cannot say why it failed - a missing file and an unfetched ref look the
    same, and this check degraded to a warning on exactly that ambiguity. Ask
    the two questions separately: does the ref resolve, and does the path exist
    in it.
    """
    if not ref or ref == NULL_SHA:
        return "unreachable", None
    resolves = subprocess.run(
        ["git", "-C", str(root), "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"],
        capture_output=True,
        text=True,
    )
    if resolves.returncode != 0:
        return "unreachable", None
    exists = subprocess.run(
        ["git", "-C", str(root), "cat-file", "-e", f"{ref}:{ALLOWLIST_PATH}"],
        capture_output=True,
        text=True,
    )
    if exists.returncode != 0:
        return "absent", None
    text = git_show(root, ref, ALLOWLIST_PATH)
    if text is None:
        return "unreachable", None
    return "present", text


def annotate(level: str, title: str, message: str, file: str | None = None,
             line: int | None = None) -> None:
    location = ""
    if file:
        location = f" file={file}"
        if line:
            location += f",line={line}"
    flat = message.replace("\n", "%0A")
    print(f"::{level}{location},title={title}::{flat}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument(
        "--base-ref",
        default=os.environ.get("BASE_REF", ""),
        help="Base revision; when given, the allowlist is required not to grow.",
    )
    parser.add_argument(
        "--require-base-ref",
        action="store_true",
        help="Fail when no base revision is available (set on pull request runs).",
    )
    parser.add_argument(
        "--list", action="store_true", help="Print findings as allowlist entries."
    )
    args = parser.parse_args()

    root = Path(args.root).resolve()
    findings, still_binding, key_counts = scan(root)

    if args.list:
        for rel, test, _, _ in findings:
            print(f"{rel}::{test.name}")
        return 0

    allowlist_file = root / ALLOWLIST_PATH
    allowed = read_allowlist(
        allowlist_file.read_text(encoding="utf-8") if allowlist_file.exists() else ""
    )
    allowed_set = set(allowed)

    failures = 0

    unlisted = [(rel, t, g, b) for rel, t, g, b in findings
                if f"{rel}::{t.name}" not in allowed_set]
    for rel, test, grep, _ in unlisted:
        failures += 1
        annotate(
            "error",
            "Test asserts on source text only",
            (
                f"`{test.name}` has {grep} assertion(s), all of which only check that "
                "source text contains a string. It would pass against a broken "
                "implementation, so it is not regression coverage.\n"
                "Fix: assert on behaviour - call the function or the state machine and "
                "check its output/events. Prove it by reverting the production change "
                "and watching this test fail.\n"
                f"This check does not accept new entries in {ALLOWLIST_PATH}."
            ),
            file=rel,
            line=test.line,
        )

    # An entry is stale only once its test has stopped reading source text
    # altogether. Keying staleness on "is it still an offender" made the ledger
    # drainable: adding one unrelated assertion to a grandfathered test turned
    # its entry stale, and the check then demanded the line be deleted - so the
    # prescribed fix for laundering was to record the laundering as progress.
    # Keying it on a surviving *visible* grep was drainable the same way through
    # the disclosed neutral-helper gap, so it is keyed on the binding instead.
    live_keys = {f"{rel}::{t.name}" for rel, t, _, _ in findings} | still_binding

    # `path::function` is not unique: two modules in one file may declare the
    # same test name, and one grandfathered entry would then cover both. That
    # is a silent way to add an offender with no ledger edit at all.
    for key, count in sorted(key_counts.items()):
        if count > 1 and key in allowed_set:
            failures += 1
            annotate(
                "error",
                "Ambiguous source-grep allowlist entry",
                (
                    f"`{key}` matches {count} tests - the same function name in "
                    "more than one module of that file - so one allowlist line "
                    "would grandfather all of them. Rename the tests so each has "
                    "a distinct name before touching the ledger."
                ),
                file=ALLOWLIST_PATH,
            )

    stale = [entry for entry in allowed if entry not in live_keys]
    for entry in stale:
        failures += 1
        annotate(
            "error",
            "Stale source-grep allowlist entry",
            (
                f"`{entry}` is allowlisted but no longer reads source text at "
                "all (it was fixed, renamed, or deleted). Delete the line from "
                f"{ALLOWLIST_PATH}; the allowlist may only shrink."
            ),
            file=ALLOWLIST_PATH,
        )

    state, base_text = base_allowlist_state(root, args.base_ref)
    if not args.base_ref:
        if args.require_base_ref:
            failures += 1
            annotate(
                "error",
                "No base revision for the allowlist growth check",
                "This run was told to compare the allowlist with its base state but "
                "no base revision was supplied (BASE_REF is empty). The growth guard "
                "is the only rule that catches a new offender added together with "
                "its allowlist entry, so it must not be skipped on a pull request.",
                file=ALLOWLIST_PATH,
            )
    elif state == "unreachable":
        failures += 1
        annotate(
            "error",
            "Allowlist growth check could not run",
            f"Could not read {ALLOWLIST_PATH} at {args.base_ref}: the revision does "
            "not resolve in this checkout. Check out the full history "
            "(fetch-depth: 0) so the allowlist can be compared with its base state. "
            "This check fails rather than warns, because a growth guard that "
            "degrades to a warning grandfathers whatever it could not see.",
            file=ALLOWLIST_PATH,
        )
    elif state == "absent":
        # The base commit predates the ledger, so there is nothing to compare
        # against and every entry looks new. This is reachable only until the
        # ledger reaches the base branch: removing it from a branch that has it
        # fails above, because every grandfathered test becomes unlisted.
        annotate(
            "notice",
            "Allowlist introduced",
            f"{ALLOWLIST_PATH} does not exist at {args.base_ref}, so this change "
            "introduces the ledger and there is no base state to compare with. "
            "Every entry is still required to match a test that greps source text.",
            file=ALLOWLIST_PATH,
        )
    else:
        base_entries = read_allowlist(base_text or "")
        # No exceptions. There used to be one for a test that moved to another
        # file, keyed on the bare function name, and every version of it was
        # forgeable: a new offender only had to take the name of an entry that
        # was leaving. A move is indistinguishable from a replacement by name
        # alone, so the rule is now literal - no key may be added, ever. Moving
        # a grandfathered test means fixing it first, which is the direction the
        # ledger exists to push.
        # Compared as multisets: a second copy of an existing line grows the
        # file just as a new line does, and the ledger may only shrink.
        base_counts = Counter(base_entries)
        for entry, count in sorted(Counter(allowed).items()):
            if count <= base_counts[entry]:
                continue
            if base_counts[entry]:
                failures += 1
                annotate(
                    "error",
                    "Source-grep allowlist grew",
                    (
                        f"{ALLOWLIST_PATH} lists `{entry}` {count} times, "
                        f"{base_counts[entry]} at the base. The allowlist may only "
                        "shrink: delete the duplicate line."
                    ),
                    file=ALLOWLIST_PATH,
                )
                continue
            failures += 1
            annotate(
                "error",
                "Source-grep allowlist grew",
                (
                    f"{ALLOWLIST_PATH} adds `{entry}`. The allowlist may only "
                    "shrink: it grandfathers tests that already existed, it does "
                    "not accept new ones - not even under the name of an entry "
                    "that is leaving. If this test moved, rewrite it to assert on "
                    "behaviour and delete its old line instead of re-keying it."
                ),
                file=ALLOWLIST_PATH,
            )

    print(
        f"source-text-only tests found: {len(findings)}; "
        f"allowlisted: {len(findings) - len(unlisted)}; "
        f"unlisted: {len(unlisted)}; stale allowlist entries: {len(stale)}"
    )
    if failures:
        print(f"FAILED: {failures} problem(s).", file=sys.stderr)
        return 1
    print("OK: no unlisted source-text-only tests.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
