#!/usr/bin/env python3
"""Public-API process/PTY checks. First run: cargo build --all-features --example console."""

import errno
import os
from pathlib import Path
import pty
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target/debug/examples/console"
ENV = {key: value for key, value in os.environ.items() if key not in (
    "NO_COLOR", "CLICOLOR", "CLICOLOR_FORCE", "FORCE_COLOR", "COLORTERM", "TERM"
)}


def run(text=None, *, terminal=True, quiet=False, **environment):
    command = [str(BINARY), "console:markup"]
    if text is not None:
        command.append(text)
    if quiet:
        command.append("--quiet")
    env = ENV | {"TERM": "xterm-256color", "COLORTERM": "truecolor"} | environment
    if not terminal:
        result = subprocess.run(command, env=env, capture_output=True, check=True, timeout=10)
        assert result.stderr == b"", result.stderr
        return result.stdout.decode()

    master, slave = pty.openpty()
    try:
        process = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL, stdout=slave, stderr=subprocess.PIPE)
        os.close(slave)
        output = bytearray()
        while True:
            try:
                part = os.read(master, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
            if not part:
                break
            output.extend(part)
        _, stderr = process.communicate(timeout=10)
        assert process.returncode == 0 and stderr == b"", (process.returncode, stderr)
        return output.decode().replace("\r\n", "\n")
    finally:
        os.close(master)


assert run("<fg=red>ANSI</>") == "\x1b[31mANSI\x1b[0m\n"
assert run("<fg=bright-blue;bg=gray>X</>") == "\x1b[94m\x1b[100mX\x1b[0m\n"
assert run("<fg=sky-400;options=bold>A<fg=#ff0000>B</>C</>D") == (
    "\x1b[38;2;0;188;255m\x1b[1mA\x1b[0m"
    "\x1b[38;2;255;0;0m\x1b[1mB\x1b[0m"
    "\x1b[38;2;0;188;255m\x1b[1mC\x1b[0mD\n"
)
assert run("<fg=black;bg=cyan>A<bg=emerald-400>B</>C</>") == (
    "\x1b[30m\x1b[46mA\x1b[0m\x1b[30m\x1b[48;2;0;212;146mB\x1b[0m"
    "\x1b[30m\x1b[46mC\x1b[0m\n"
)
assert run("<options=bold>A<options=underscore>B</>C</>") == (
    "\x1b[1mA\x1b[0m\x1b[1m\x1b[4mB\x1b[0m\x1b[1mC\x1b[0m\n"
)
assert run("<options=blink,reverse,conceal>X</>") == "\x1b[5m\x1b[7m\x1b[8mX\x1b[0m\n"
assert run("<fg=#AbC>X</>") == "\x1b[38;2;170;187;204mX\x1b[0m\n"
assert run("<fg=#ff0000;bg=#0000ff>X</>", COLORTERM="") == "\x1b[38;5;196m\x1b[48;5;21mX\x1b[0m\n"
assert run("<fg=#ff0000;bg=#0000ff>X</>", COLORTERM="", TERM="xterm") == "\x1b[91m\x1b[104mX\x1b[0m\n"
assert run("<fg=red>outer <fg=nope>literal</> restored</>") == (
    "\x1b[31mouter \x1b[0m\x1b[31m<fg=nope>literal\x1b[0m"
    "\x1b[31m</> restored\x1b[0m\n"
)

plain = "Hello plain\n"
sample = "<fg=sky-400>Hello <options=bold>plain</></>"
assert run(sample, terminal=False, FORCE_COLOR="1", CLICOLOR_FORCE="1") == plain
assert run(sample, NO_COLOR="1", FORCE_COLOR="1", CLICOLOR_FORCE="1") == plain
assert run(sample, TERM="dumb", FORCE_COLOR="1", CLICOLOR_FORCE="1") == plain
assert run(sample, quiet=True) == ""
assert run(sample, quiet=True, terminal=False) == ""
assert run("<fg=red>unclosed") == "\x1b[31munclosed\x1b[0m\n"
assert run(r"\<fg=red>literal\</> \\") == "<fg=red>literal</> \\\n"
assert run("\x1b[31m<fg=red>X</>\x1b[0m\x07", terminal=False) == "X\n"

families = "red orange amber yellow lime green emerald teal cyan sky blue indigo violet purple fuchsia pink rose slate gray zinc neutral stone mauve olive mist taupe".split()
palette = "".join(f"<fg={family}-{shade}>X</>" for family in families for shade in [50, *range(100, 1000, 100), 950])
rendered = run(palette)
assert len(re.findall(r"\x1b\[38;2;\d+;\d+;\d+mX\x1b\[0m", rendered)) == 286
assert run(palette, terminal=False) == "X" * 286 + "\n"

showcase = run()
assert run(terminal=False) == re.sub(r"\x1b\[[\d;]*m", "", showcase)
assert "line stays literal: <fg=red>not parsed</>" in showcase
assert showcase.endswith("No style leaks into the next line.\n")

reader, writer = os.pipe()
os.close(reader)
try:
    closed = subprocess.run([str(BINARY), "console:markup", "<fg=red>closed</>"], env=ENV,
                            stdout=writer, stderr=subprocess.PIPE, timeout=10)
    assert closed.returncode == 141 and closed.stderr == b"", (closed.returncode, closed.stderr)
finally:
    os.close(writer)

print("PASS: process/PTY markup, nesting, backgrounds, options, escapes, 24/8/4-bit color, plain/quiet streams, and all 286 Tailwind shades")
