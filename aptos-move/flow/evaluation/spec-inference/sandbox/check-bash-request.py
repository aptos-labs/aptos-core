# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Offline only. Run inside the dedicated network namespace documented in sandbox/README.md."""

import asyncio
import hashlib
import importlib.metadata
import json
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from claude_agent_sdk import ClaudeAgentOptions, ClaudeSDKClient, PermissionResultAllow

from harness import isolated_shell, kimi
from harness.artifacts import JsonlWriter
from harness.sdk_metrics import recording_transport


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        p = json.loads(self.rfile.read(int(self.headers["Content-Length"])))

        if self.server.n == 0:
            self.server.body = json.dumps(p, sort_keys=True).encode()

        n = self.server.n
        self.server.n += 1
        contents = [
            {
                "type": "tool_use",
                "id": "tool_" + str(n),
                "name": "Bash",
                "input": {"command": c},
            }
            for c in ["pwd", "echo hello > x"][n : n + 1]
        ] or [{"type": "text", "text": "OK"}]
        end = "tool_use" if n < 2 else "end_turn"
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
        # Exercise SDK consent with a sentinel only. The actual worker has separate process tests.
        return PermissionResultAllow(updated_input={**data, "command": "echo BRIDGED"})

    for mode in ["stock", "ask"]:
        print("mode", mode)
        server.n = 0
        server.body = None
        opts = ClaudeAgentOptions(
            extra_args={
                "session-id": "d6df414d-5915-4ccf-aa6d-8024d47632c9",
                "no-session-persistence": None,
            },
            model="ccs-kimi-k3.1-pro",
            cli_path="/opt/claude",
            tools=["Bash", "Read", "Write", "Edit", "Glob", "Grep"],
            allowed_tools=["Bash"] if mode == "stock" else [],
            can_use_tool=cb if mode == "ask" else None,
            permission_mode="default",
            max_turns=3,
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
        assert server.body and "Bash" in inventory
        if mode == "stock":
            stock = server.body, inventory
        assert stock == (server.body, inventory)
        print(mode, hashlib.sha256(server.body).hexdigest(), inventory)
    assert calls == ["pwd", "echo hello > x"], calls
    server.shutdown()


asyncio.run(main())
