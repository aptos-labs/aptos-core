#!/usr/bin/env python3
# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Run the offline pinned-CLI comparison against an actual host worker."""

import json
import os
import subprocess
import tempfile
from pathlib import Path

from harness.isolated_shell import Toolchain, bridge

root = Path(__file__).resolve().parents[1]
tools = Toolchain(
    root / "sandbox/landlock-exec",
    Path("/bin/false"),
    Path("/bin/false"),
    Path("/bin/false"),
    "probe::identity",
    40,
)
with tempfile.TemporaryDirectory() as tmp:
    run = Path(tmp)
    work = run / "workspace"
    work.mkdir()
    with bridge(run, tools, Path("/tmp/w")) as endpoint:
        argv = [
            "bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--clearenv",
            "--setenv",
            "HOME",
            "/tmp/h",
            "--setenv",
            "PATH",
            "/bin:/usr/bin",
            "--setenv",
            "PYTHONPATH",
            "/sdk:/eval",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/lib",
            "/lib",
            "--symlink",
            "usr/bin",
            "/bin",
            "--dev",
            "/dev",
            "--ro-bind",
            "/proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/tmp/h",
            "--bind",
            str(work),
            "/tmp/w",
            "--chdir",
            "/tmp/w",
        ]
        if os.getenv("STRESS"):
            argv += ["--setenv", "STRESS", os.environ["STRESS"]]
        records = Path(os.environ["EVIDENCE"]).resolve()
        records.mkdir(parents=True, exist_ok=True)
        argv += ["--bind", str(records), "/records"]
        if Path("/lib64").is_dir():
            argv += ["--ro-bind", "/lib64", "/lib64"]
        for source, dest in [
            (os.environ["SDK_DIR"], "/sdk"),
            (os.environ["NATIVE_CLAUDE"], "/opt/claude"),
            (root / "harness", "/eval/harness"),
            (root / "sandbox/bash-client.py", "/opt/bash-client.py"),
            (endpoint, "/opt/bash.sock"),
            (root / "sandbox/check-bash-request.py", "/probe.py"),
        ]:
            argv += ["--ro-bind", str(source), dest]
        child = subprocess.run(
            [*argv, "--", "/usr/bin/python3", "-Bu", "/probe.py"],
            timeout=90,
            check=False,
        )
    (records / "shell.jsonl").write_bytes((run / "shell-events.jsonl").read_bytes())
    events = [
        json.loads(line)
        for line in (run / "shell-events.jsonl").read_text().splitlines()
    ]
    starts = [e for e in events if e["event"] == "bash_start"]
    ends = [e for e in events if e["event"] == "bash_end"]
    print("trusted exits", [(e["exit"], e["transport"]) for e in ends])
    assert len(starts) == len(ends) > 0
    assert {e["invocation"] for e in starts} == {e["invocation"] for e in ends}
    child.check_returncode()
    assert [e["command"] for e in starts] == json.loads(
        (records / "calls.json").read_text()
    )
    assert len(starts) == len({e["invocation"] for e in starts})
    assert all(e["transport"] == "completed" for e in ends)

# Identify volatile values exclusively from two independent stock runs. No
# other text or path component may change, including stable identifiers.
import difflib
import re

pattern = re.compile(
    r"\b(?:b[a-z0-9]{8}|[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12})\b"
)
stock, repeat, ask = [
    (records / (mode + ".json")).read_text() for mode in ("stock", "repeat", "ask")
]
(records / "native.diff").write_text(
    "".join(difflib.unified_diff(stock.splitlines(True), repeat.splitlines(True)))
)
left, right = pattern.findall(stock), pattern.findall(repeat)
assert len(left) == len(right)
volatile = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
(records / "rule.json").write_text(
    json.dumps(
        {"shape": pattern.pattern, "volatile_occurrences": sorted(volatile)}, indent=2
    )
)


def canonical(body):
    position = iter(range(len(left)))
    names = {}

    def replace(match):
        index = next(position)
        if index not in volatile:
            return match[0]
        assert len(match[0]) == len(left[index])
        return names.setdefault(match[0], f"<volatile-{len(names)}>")

    value = pattern.sub(replace, body)
    assert next(position, None) is None
    return value


assert canonical(stock) == canonical(repeat), "unclassified native difference"
assert canonical(stock) == canonical(ask), "stable model-facing difference"
print("matched all requests and output files")
