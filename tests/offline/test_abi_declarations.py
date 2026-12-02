"""The C# and Java declarations of the C ABI are written by hand: check them against ciplink.h.

Every function of the header must be declared in the C# wrapper (bindings/dotnet/Ciplink/*.cs) and in the Java JNA
interface (CiplinkLib.java) with as many parameters, and void where the header says void (Go and C++ include the
header, so their compiler checks them).
"""

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HEADER = ROOT / "crates" / "ciplink-ffi" / "include" / "ciplink.h"
CSHARP = ROOT / "bindings" / "dotnet" / "Ciplink"
JAVA = ROOT / "bindings" / "java" / "src" / "main" / "java" / "io" / "github" / "rowanrama" / "ciplink" / "CiplinkLib.java"

# functions a binding leaves out on purpose: binding -> {name: why}
WAITS_ON_ITS_OWN = "the completion callback settles a Task / CompletableFuture"
NOT_DECLARED = {
    "C#": {"ciplink_request_done": WAITS_ON_ITS_OWN, "ciplink_request_wait": WAITS_ON_ITS_OWN},
    "Java": {"ciplink_request_done": WAITS_ON_ITS_OWN, "ciplink_request_wait": WAITS_ON_ITS_OWN},
}


def count_params(params: str) -> int:
    """Top-level parameters of a parameter list (commas inside (), <> and [] do not count)."""
    params = params.strip()
    if params in ("", "void"):
        return 0
    depth, count = 0, 1
    for c in params:
        if c in "(<[":
            depth += 1
        elif c in ")>]":
            depth -= 1
        elif c == "," and depth == 0:
            count += 1
    return count


def strip_comments(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return re.sub(r"//[^\n]*", "", text)


def header_functions() -> dict:
    """name -> (returns void, parameter count) of every function in ciplink.h."""
    text = strip_comments(HEADER.read_text(encoding="utf-8"))
    found = {}
    for m in re.finditer(r"([A-Za-z_][\w \*]*?)\b(ciplink_\w+)\(((?:[^()]|\([^()]*\))*)\);", text):
        ret = m.group(1).split()
        found[m.group(2)] = (ret == ["void"], count_params(m.group(3)))
    return found


def declared(paths, pattern: str) -> dict:
    """name (a C# EntryPoint if given) -> [(returns void, parameter count)] of the declarations in `paths`."""
    found = {}
    for path in paths:
        text = strip_comments(path.read_text(encoding="utf-8"))
        for m in re.finditer(pattern, text):
            name = m.groupdict().get("entry") or m.group("name")
            found.setdefault(name, []).append((m.group("ret") == "void", count_params(m.group("params"))))
    return found


CSHARP_DECL = (
    r'\[LibraryImport\(Lib(?:, EntryPoint = "(?P<entry>\w+)")?[^\]]*\]\s*(?:\[return:[^\]]*\]\s*)?'
    r"internal static (?:unsafe )?partial (?P<ret>[\w?]+) (?P<name>ciplink_\w+)\((?P<params>[^;]*?)\);"
)
JAVA_DECL = r"(?P<ret>\w+) (?P<name>ciplink_\w+)\((?P<params>[^;]*?)\);"


def check(binding: str, functions: dict, have: dict) -> list:
    problems = []
    for name, want in sorted(functions.items()):
        if name in NOT_DECLARED[binding]:
            continue
        if name not in have:
            problems.append(f"{binding}: {name} is not declared")
        elif any(got != want for got in have[name]):
            problems.append(f"{binding}: {name} has (void, params) {have[name]}, ciplink.h {want}")
    for name in sorted(set(have) - set(functions)):
        problems.append(f"{binding}: {name} is not in ciplink.h")
    return problems


def test_the_header_parses():
    functions = header_functions()
    assert len(functions) > 80
    assert functions["ciplink_driver_free"] == (True, 1)
    assert functions["ciplink_read_async"][1] == 6


def test_a_wrong_declaration_is_found():
    functions = {"ciplink_open": (False, 1), "ciplink_close": (False, 1)}
    have = {"ciplink_open": [(False, 2)], "ciplink_gone": [(True, 0)]}
    assert check("C#", functions, have) == [
        "C#: ciplink_close is not declared",
        "C#: ciplink_open has (void, params) [(False, 2)], ciplink.h (False, 1)",
        "C#: ciplink_gone is not in ciplink.h",
    ]


def test_csharp_declarations_match_the_header():
    assert check("C#", header_functions(), declared(sorted(CSHARP.glob("*.cs")), CSHARP_DECL)) == []


def test_java_declarations_match_the_header():
    assert check("Java", header_functions(), declared([JAVA], JAVA_DECL)) == []
