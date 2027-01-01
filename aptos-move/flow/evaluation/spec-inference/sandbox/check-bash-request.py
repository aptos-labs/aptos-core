# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Offline only. Run inside the dedicated network namespace documented in sandbox/README.md."""

import asyncio
import hashlib
import importlib.metadata
import json
import os
import re
import subprocess
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from claude_agent_sdk import ClaudeAgentOptions, ClaudeSDKClient

from harness import isolated_shell, kimi
from harness.artifacts import JsonlWriter
from harness.sdk_metrics import recording_transport

COMMANDS = [
    "pwd",
    "echo hello > /tmp/w/x; cat /tmp/w/x",
    "mkdir -p sub; cd sub; echo relative > marker",
    "pwd",
    None,
    "echo ok >/tmp/state; export TEST_VAR=123",
    "cat /tmp/state; echo ${TEST_VAR-unset}",
    "echo fail >&2; exit 7",
]


scenario = os.getenv("STRESS")
if scenario == "timeout":
    COMMANDS = ["sleep 2", None]
elif scenario == "background":
    COMMANDS = ["sleep 0.2; echo bg", None]
elif scenario == "large":
    COMMANDS = ["python3 -c 'print(str(1234567890)*4000)'", None]
else:
    COMMANDS.append("kill -TERM $$")


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        if not self.server.bodies:
            self.server.initial = raw
        p = json.loads(raw)

        self.server.bodies.append(json.dumps(p, sort_keys=True).encode())

        n = self.server.n
        self.server.n += 1
        marker = "marker"
        if scenario == "large" and n == 1:
            marker = re.search(
                r"/tmp/h/[^\s]+/tool-results/[a-z0-9]+[.]txt", str(p["messages"])
            ).group()
            self.server.output = Path(marker).read_bytes()
            assert Path(marker).read_text().strip() == "1234567890" * 4000
        if scenario in ("background", "timeout") and n == 1:
            marker = re.search(
                r"/tmp/claude-\d+/[^\s]+/tasks/[a-z0-9]+[.]output", str(p["messages"])
            ).group()
            time.sleep(1.3)
            assert Path(marker).is_file()
            self.server.output = Path(marker).read_bytes()
            if scenario == "background":
                assert Path(marker).read_text() == "bg\n\n[exited with code 0]\n"
        contents = [
            {
                "type": "tool_use",
                "id": "tool_" + str(n),
                "name": "Bash" if c else "Read",
                "input": (
                    {
                        "command": c,
                        **({"timeout": 150} if c == "sleep 2" else {}),
                        **(
                            {"run_in_background": True}
                            if c == "sleep 0.2; echo bg"
                            else {}
                        ),
                    }
                    if c
                    else {"file_path": marker, "limit": 1}
                ),
            }
            for c in COMMANDS[n : n + 1]
        ] or [{"type": "text", "text": "OK"}]
        end = "tool_use" if n < len(COMMANDS) else "end_turn"
        m = {
            "type": "message",
            "id": "msg_" + str(n),
            "model": p["model"],
            "role": "assistant",
            "content": [],
            "usage": {
                "input_tokens": 5,
                "output_tokens": 0,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0,
            },
            "stop_reason": None,
        }
        frames = [{"type": "message_start", "message": m}]
        for i, c in enumerate(contents):
            inp = c.pop("input", None)
            if inp:
                c["input"] = {}
            frames.append(
                {"type": "content_block_start", "index": i, "content_block": c}
            )
            if inp:
                frames.append(
                    {
                        "type": "content_block_delta",
                        "index": i,
                        "delta": {
                            "type": "input_json_delta",
                            "partial_json": json.dumps(inp),
                        },
                    }
                )
            frames.append({"type": "content_block_stop", "index": i})
        frames.extend(
            [
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": end, "stop_sequence": None},
                    "usage": {"output_tokens": 10},
                },
                {"type": "message_stop"},
            ]
        )
        body = "".join(
            "event: " + f["type"] + "\ndata: " + json.dumps(f) + "\n\n" for f in frames
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


async def main():
    assert importlib.metadata.version("claude-agent-sdk") == kimi.SDK
    assert (
        await asyncio.to_thread(
            subprocess.check_output, ["/opt/claude", "--version"], text=True
        )
    ).split()[0] == kimi.CLI
    calls = []
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()

    async def cb(name, data, ctx):
        calls.append(data["command"])
        redirect = await isolated_shell.redirect_bash(name, data, ctx)
        assert redirect.updated_input["command"].startswith(
            "/usr/bin/python3 -I /opt/bash-client.py "
        )
        return redirect

    for mode in ["stock", "repeat", "ask"]:
        print("mode", mode)
        server.n = 0
        server.bodies = []
        server.output = b""
        inventory = None
        opts = ClaudeAgentOptions(
            extra_args={
                "session-id": "d6df414d-5915-4ccf-aa6d-8024d47632c9",
                "no-session-persistence": None,
            },
            model="ccs-kimi-k3.1-pro",
            cli_path="/opt/claude",
            tools=["Bash", "Read", "Write", "Edit", "Glob", "Grep"],
            allowed_tools=["Bash", "Read"] if mode != "ask" else ["Read"],
            can_use_tool=cb if mode == "ask" else None,
            permission_mode="default",
            max_turns=len(COMMANDS) + 1,
            cwd="/tmp/w",
            setting_sources=[],
            settings=json.dumps(
                {
                    **kimi.SETTINGS,
                    **(isolated_shell.RUNTIME_SETTINGS if mode == "ask" else {}),
                }
            ),
            env={
                "ANTHROPIC_API_KEY": "dummy",
                "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            },
        )
        with JsonlWriter(Path("/tmp/" + mode + ".jsonl")) as log:
            async with ClaudeSDKClient(
                options=opts, transport=recording_transport(opts, log)
            ) as client:
                await client.query("test")
                async for msg in client.receive_response():
                    if getattr(msg, "subtype", None) == "init":
                        inventory = msg.data["tools"]
        assert server.bodies and inventory and "Bash" in inventory
        Path("/records/" + mode + ".json").write_text(
            json.dumps([json.loads(r) for r in server.bodies], indent=2)
        )
        if mode == "stock":
            stock = server.initial, inventory, server.output
        assert stock == (server.initial, inventory, server.output)
        Path("/records/" + mode + ".initial").write_bytes(server.initial)
        Path("/records/" + mode + ".output").write_bytes(server.output)
        print(
            mode,
            hashlib.sha256(server.initial).hexdigest(),
            inventory,
            len(server.bodies),
        )
    assert calls == [c for c in COMMANDS if c], calls
    Path("/records/calls.json").write_text(json.dumps(calls))
    server.shutdown()


asyncio.run(main())
