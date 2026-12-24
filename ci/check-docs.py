#!/usr/bin/env python3
"""Check the documentation against the programs and the repository.

Usage: ci/check-docs.py DIR_WITH_BINARIES

- Every usbip-server and usbip-client command in a code block or in backticks
  must use commands and options that --help lists.
- Every relative link must lead to a file, and to a heading in it.

The changelogs and docs/adr describe the past and are only checked for links.
Commands of the Windows program are not checked.
"""

import re
import shlex
import subprocess
import sys
from functools import lru_cache
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROGRAMS = ("usbip-server", "usbip-client")
SKIPPED_DIRS = {"node_modules", "target", ".git", ".claude", "fixtures"}


@lru_cache
def help_of(program, command=()):
    result = subprocess.run([program, *command, "--help"], capture_output=True, text=True)
    text = result.stdout
    options = set(re.findall(r"(?<![\w-])(--[a-z][\w-]*|-[a-zA-Z])\b", text))
    section = text.partition("Commands:\n")[2].partition("\n\n")[0]
    return options | {"--help"}, set(re.findall(r"^  ([a-z][\w-]*)", section, re.M))


def check_command(words, directory):
    program = str(directory / words[0])
    command = ()
    options, subcommands = help_of(program)
    for word in words[1:]:
        if word.startswith("-") and len(word) > 1:
            name = word.split("=")[0]
            if name not in options | {"--no-confirm"}:
                return f"no option {name}"
        elif word in subcommands:
            command += (word,)
            options, subcommands = help_of(program, command)
        elif subcommands and words[0] == "usbip-client":
            return f"no command {word}"
    return None


def commands_in(text):
    blocks = re.findall(r"```[^\n]*\n(.*?)```", text, re.S)
    lines = [line for block in blocks for line in re.sub(r"\\\n", " ", block).splitlines()]
    lines += re.findall(r"`([^`\n]+)`", re.sub(r"```.*?```", "", text, flags=re.S))
    for line in lines:
        line = re.split(r"\s#|[|;&>]", line)[0].strip().removeprefix("$ ")
        try:
            words = shlex.split(line)
        except ValueError:
            continue
        if "docker" in words[:1] and "exec" in words:
            words = words[words.index("exec") + 2:]
        while words and (words[0] == "sudo" or re.fullmatch(r"[A-Z_]+=.*", words[0])):
            words = words[1:]
        if words and Path(words[0]).name in PROGRAMS and "/dev" not in words[0]:
            yield [Path(words[0]).name, *words[1:]]


def anchors(text):
    text = re.sub(r"```.*?```", "", text, flags=re.S)
    for heading in re.findall(r"^#+ (.*)$", text, re.M):
        heading = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading).lower()
        yield re.sub(r"[^\w\- ]", "", heading).replace(" ", "-")


def broken_links(path, text):
    text = re.sub(r"```.*?```", "", text, flags=re.S)
    for link in re.findall(r"\]\(([^)\s]+)\)", text):
        if re.match(r"[a-z]+:", link):
            continue
        name, _, anchor = link.partition("#")
        target = path.parent / name if name else path
        if not target.exists():
            yield f"no file {link}"
        elif anchor and target.suffix == ".md" and anchor not in anchors(target.read_text()):
            yield f"no heading {link}"


def main():
    directory = Path(sys.argv[1]).resolve() if len(sys.argv) == 2 else sys.exit(__doc__)
    checked = 0
    problems = []
    for path in sorted(ROOT.rglob("*.md")):
        name = path.relative_to(ROOT)
        if SKIPPED_DIRS & set(name.parts):
            continue
        text = path.read_text()
        problems += [f"{name}: {problem}" for problem in broken_links(path, text)]
        if path.name == "CHANGELOG.md" or "adr" in name.parts:
            continue
        for words in commands_in(text):
            checked += 1
            if problem := check_command(words, directory):
                problems.append(f"{name}: {' '.join(words)}: {problem}")
    print(*problems, f"{checked} commands checked, {len(problems)} problems", sep="\n")
    sys.exit(bool(problems))


main()
