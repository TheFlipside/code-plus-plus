"""Read a list of enumerators as its compiler numbers it.

Notepad++'s `enum LangType` is the one enum of the plugin ABI: a plugin
is told a buffer's language as an enumerator's number, which upstream's
header gives by position alone. `check.py` compares it with the enum in
Code++'s compat header and with the `lang_ids!` list in
`crates/core/src/lang.rs`.

The text handed in is a C header as `abi_sources.preprocessed` returns
it, or a Rust source with its comments stripped, and half of it comes
off the network: every scan here is linear in it, and no more than two
of a list's definitions are ever held.
"""

from __future__ import annotations

import itertools
import re
from collections.abc import Iterator

import abi_sources

BLANK = abi_sources.BLANK
# How much of a macro's name, which upstream chooses, a message shows.
MAX_SHOWN = 64
# Whitespace that may span lines: a list's brace may open on the line
# after its name. One class, so a run of it is scanned once.
GAP = rf"[\n\r{abi_sources.SPACES}]"
# One enumerator: a name, or a name and the number it is given.
ENUMERATOR = re.compile(r"(?a)\s*([A-Za-z_]\w*)\s*(?:=\s*(\w+)\s*)?")


def bodies(text: str, opening: str) -> Iterator[str]:
    """The text between the braces of each list `opening`, a regular
    expression ending at the list's `{`, finds in `text`, one at a time:
    a hostile header can open a list tens of thousands of times before
    one closing brace, and every body then runs to that brace. A list
    with no closing brace has no body, and neither has any after it."""
    for m in re.finditer(opening, text):
        start = m.end()
        end = text.find("}", start)
        if end == -1:
            return
        yield text[start:end]


def enumerators(body: str, explicit: bool) -> tuple[dict[str, int], list[str]]:
    """A list's enumerators as numbers, plus what could not be read.

    An enumerator without a number takes the one before it plus one, or
    0 for the first, as C numbers an enum; with `explicit`, as in the
    Rust list, every enumerator must state its number. A number is read
    by `abi_sources.literal`, so not with a leading zero, which C reads
    as octal. Not read, and returned by name: an enumerator given
    anything but such a number, every one after it, and one named
    twice. A body holding anything but enumerators is not read at all,
    and reported as `<the whole list>`.
    """
    items = body.split(",")
    if items and not items[-1].strip():
        # A trailing comma, which both languages allow.
        items.pop()
    names = []
    for item in items:
        m = ENUMERATOR.fullmatch(item)
        if not m:
            return {}, ["<the whole list>"]
        names.append((m.group(1), m.group(2)))
    values: dict[str, int] = {}
    following: int | None = 0
    for name, given in names:
        if given is not None:
            following = abi_sources.literal(given)
        elif explicit:
            following = None
        if following is None:
            # What follows an enumerator this cannot number cannot be
            # numbered by position either.
            break
        values[name] = following
        following += 1
    # The compiler refuses a name twice; neither is trusted.
    seen: set[str] = set()
    twice: set[str] = set()
    for name, _ in names:
        (twice if name in seen else seen).add(name)
    unread = {name for name, _ in names if name not in values} | twice
    for name in twice:
        values.pop(name, None)
    return values, sorted(unread)


def read_list(
    text: str, opening: str, explicit: bool
) -> tuple[dict[str, int], list[str]]:
    """The one list `opening` finds in `text`, as `enumerators` reads
    it. No list reads as nothing at all, which the caller reports; more
    than one is not read, since nothing says which the compiler takes."""
    found = list(itertools.islice(bodies(text, opening), 2))
    if not found:
        return {}, []
    if len(found) > 1:
        return {}, ["<the list, defined more than once>"]
    return enumerators(found[0], explicit)


def c_opening(tag: str) -> str:
    """The pattern for where `enum <tag> {` opens in a C header."""
    return rf"\benum{BLANK}+{re.escape(tag)}{GAP}*\{{"


def c_enum(text: str, tag: str) -> tuple[dict[str, int], list[str]]:
    """The enumerators of `enum <tag> { ... }` in a C header."""
    return read_list(text, c_opening(tag), explicit=False)


def not_plain(text: str, tag: str, prefix: str) -> str | None:
    """Why a compiler may read `enum <tag>`, whose enumerators begin
    with `prefix`, otherwise than `c_enum` does in a fetched header, or
    None. This module expands no macro and knows one spelling of a
    list, so a header could show it one enum and a compiler another: a
    macro that renames the tag, gives an enumerator a number or stands
    for `enum` or a brace; `<%` for a brace; or a decoy in a namespace
    beside an enum written in a form `c_enum` does not find. So the tag
    is named once, where the list opens, outside every brace; no macro
    is named like the list or holds a word of it or a brace; and the
    header holds no digraph for a brace. A header with no such enum is
    plain: `c_enum` finds none."""
    if "<%" in text or "%>" in text:
        return "a digraph for a brace"
    found = re.search(c_opening(tag), text)
    if found is None:
        return None
    named = sum(1 for _ in re.finditer(rf"\b{re.escape(tag)}\b", text))
    if named != 1:
        return f"its tag is named {named} times"
    before = found.start()
    if text.count("{", 0, before) != text.count("}", 0, before):
        return "it opens inside another brace"
    word = rf"enum|{re.escape(tag)}|{re.escape(prefix)}\w+"
    held = re.compile(rf"\b(?:{word})\b|[{{}}]")
    macro = rf"^{abi_sources.DEFINE}(\w+)(.*)$"
    for m in re.finditer(macro, text, re.M):
        name, body = m.groups()
        if re.fullmatch(word, name) or held.search(body):
            # A name may hold any letter, one that reorders a terminal's
            # line among them: shown cut, and escaped past ASCII.
            shown = name[:MAX_SHOWN].encode("ascii", "backslashreplace")
            return f"the macro {shown.decode('ascii')} may change it"
    return None


def rust_list(text: str, macro: str) -> tuple[dict[str, int], list[str]]:
    """The `NAME = number,` lines of the one `<macro>! { ... }`
    invocation in a Rust source."""
    opening = rf"\b{re.escape(macro)}!{GAP}*\{{"
    return read_list(text, opening, explicit=True)
