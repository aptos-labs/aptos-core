# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Host-side Bash and stock-prover workers. Neither joins the controller namespace."""

from __future__ import annotations

import base64
import json
import os
import selectors
import socket
import socketserver
import stat
import subprocess
import tempfile
import threading
import time
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from .artifacts import JsonlWriter, copy_snapshot

TOOLS = (
    "bash",
    "cat",
    "cp",
    "cut",
    "diff",
    "dirname",
    "env",
    "find",
    "grep",
    "head",
    "ls",
    "mkdir",
    "mv",
    "printf",
    "python3",
    "rm",
    "sed",
    "sort",
    "sleep",
    "tail",
    "test",
    "tr",
    "wc",
    "which",
)
SOCKET = "/service/prove.sock"
ENV = {
    "PATH": "/bin",
    "HOME": "/tmp/home",
    "LANG": "C.UTF-8",
    "TMPDIR": "/tmp",
    "PYTHONNOUSERSITE": "1",
    "PYTHONDONTWRITEBYTECODE": "1",
}


@dataclass(frozen=True)
class Toolchain:
    landlock: Path
    move: Path
    boogie: Path
    z3: Path
    target: str
    vc_seconds: int

    def arguments(self):
        return [
            "prove",
            "--package-dir",
            ".",
            "--only",
            self.target,
            "--vc-timeout",
            str(self.vc_seconds),
        ]


def command(
    tools: Toolchain, workspace: Path, *, proof: bool, socket: Path | None = None
):
    """Positive mount list. In particular, never bind /usr, /opt or host /proc."""
    argv = [
        "/usr/bin/bwrap",
        "--die-with-parent",
        "--new-session",
        "--unshare-all",
        "--cap-drop",
        "ALL",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/tmp/home",
        "--bind",
        str(workspace),
        "/work",
        "--chdir",
        "/work",
    ]
    for path in ("/lib", "/lib64", "/usr/lib"):
        if Path(path).is_dir():
            argv.extend(["--ro-bind", path, path])
    argv.extend(["--ro-bind", str(tools.landlock), "/guard"])
    argv.extend(["--proc", "/proc"])
    if proof:
        # A private procfs is required for CoreCLR. A mount failure must stop
        # the proof, never introduce a bind of the host process table.
        for name in ("move", "boogie", "z3"):
            argv.extend(["--ro-bind", str(getattr(tools, name)), "/bin/" + name])
    else:
        if socket is None:
            raise ValueError("missing restricted proof service")
        for name in TOOLS:
            binary = Path("/usr/bin", name)
            if binary.exists():
                argv.extend(["--ro-bind", str(binary.resolve()), "/bin/" + name])
        argv.extend(
            [
                "--symlink",
                "bash",
                "/bin/sh",
                "--ro-bind",
                str(socket),
                SOCKET,
                "--ro-bind",
                str(Path(__file__).resolve().parents[1] / "sandbox/move-client.py"),
                "/bin/move",
            ]
        )
    argv.extend(
        [
            "--",
            "/guard",
            "--deny-network",
            "--ro",
            "/",
            "--rw",
            "/work",
            "--rw",
            "/tmp",
            "--rw",
            "/dev",
            "--",
        ]
    )
    return argv


def snapshot(baseline: Path, workspace: Path, destination: Path):
    """Use trusted manifests and dependencies. Only source bytes cross from Bash."""
    copy_snapshot(baseline, destination)
    # Read only files already in the sealed package. Open each component
    # relative to a pinned directory, never following a workspace symlink.
    for path in (destination / "sources").rglob("*.move"):
        relative = path.relative_to(destination)
        if path.is_symlink() or not path.is_file():
            raise ValueError("nonregular baseline source")
        directory = os.open(workspace, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            for part in relative.parts[:-1]:
                child = os.open(
                    part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory
                )
                os.close(directory)
                directory = child
            fd = os.open(
                relative.name,
                os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW,
                dir_fd=directory,
            )
            with os.fdopen(fd, "rb") as source:
                if not stat.S_ISREG(os.fstat(fd).st_mode):
                    raise ValueError("nonregular workspace source")
                content = source.read(16 * 1024 * 1024 + 1)
                if len(content) > 16 * 1024 * 1024:
                    raise ValueError("oversized workspace source")
                path.write_bytes(content)
        finally:
            os.close(directory)


class ProofHandler(socketserver.StreamRequestHandler):
    def handle(self):
        self.connection.settimeout(5)
        try:
            args = json.loads(self.rfile.readline(16384))
            if args != self.server.tools.arguments():
                raise ValueError("expected the scheduled move prove command")
            self.connection.settimeout(None)
            result = self.server.prove(self.connection)
            response = [result.returncode, result.stdout]
        except (ValueError, OSError, subprocess.TimeoutExpired):
            response = [125, "proof service rejected the invocation or could not run\n"]
        self.wfile.write(json.dumps(response).encode())


class ProofService(socketserver.UnixStreamServer):
    """No caller-controlled executable, cwd, environment, timeout or Boogie flags."""

    def __init__(self, path, tools, workspace, baseline, log):
        self.tools, self.workspace, self.baseline, self.log = (
            tools,
            workspace,
            baseline,
            log,
        )
        super().__init__(str(path), ProofHandler)

    def prove(self, client):
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp) / "package"
            snapshot(self.baseline, self.workspace, work)
            args = self.tools.arguments()
            self.log.emit("stock_move_start", args=args)
            with subprocess.Popen(
                [*command(self.tools, work, proof=True), "/bin/move", *args],
                env=dict(
                    ENV,
                    BOOGIE_EXE="/bin/boogie",
                    Z3_EXE="/bin/z3",
                    DOTNET_EnableDiagnostics="0",
                ),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                errors="replace",
            ) as child:
                deadline = time.monotonic() + 240
                while True:
                    try:
                        diagnostics, _ = child.communicate(timeout=0.1)
                        break
                    except subprocess.TimeoutExpired:
                        # The worker's private PID namespace dies with its Bash
                        # client. Do not leave a detached solver behind.
                        try:
                            disconnected = not client.recv(
                                1, socket.MSG_PEEK | socket.MSG_DONTWAIT
                            )
                        except BlockingIOError:
                            disconnected = False
                        except OSError:
                            disconnected = True
                        if disconnected or time.monotonic() >= deadline:
                            child.kill()
                            diagnostics, _ = child.communicate()
                            break
            self.log.emit(
                "stock_move_result",
                returncode=child.returncode,
                diagnostics=diagnostics,
            )
            return subprocess.CompletedProcess(args, child.returncode, diagnostics)


RUNTIME_SETTINGS = {"permissions": {"ask": ["Bash"]}}


async def redirect_bash(name, data, context):
    """Only the client and an inert base64 argument reach the native shell."""
    from claude_agent_sdk import PermissionResultAllow, PermissionResultDeny

    if name != "Bash":
        return PermissionResultDeny(message="Tool outside configured inventory")
    payload = base64.b64encode(json.dumps(data).encode()).decode()
    return PermissionResultAllow(
        updated_input={
            **data,
            "command": "/usr/bin/python3 -I /opt/bash-client.py " + payload,
        }
    )


class ShellHandler(socketserver.StreamRequestHandler):
    def handle(self):
        server = self.server
        self.connection.settimeout(5)
        data = json.loads(self.rfile.readline(1024 * 1024))
        script = data["command"]
        deadline = time.monotonic() + min(
            600, max(0.001, data.get("timeout", 120000) / 1000)
        )
        status = 125
        start = time.monotonic_ns()
        server.log.emit(
            "bash_start",
            invocation=start,
            command=script,
            cwd=server.cwd,
            background=data.get("run_in_background", False),
        )
        try:
            status = self.execute(script, deadline, bool(data.get("run_in_background")))
            self.wfile.write(f"{-status}\n".encode())
        except (
            BrokenPipeError,
            ConnectionResetError,
            TimeoutError,
            subprocess.TimeoutExpired,
        ):
            status = 124
        finally:
            server.log.emit("bash_end", invocation=start, exit=status)

    def execute(self, script, deadline, background):
        server = self.server
        if (
            not server.workspace.is_dir()
            or server.workspace.resolve() != server.workspace
        ):
            raise ValueError("expected a pinned mounted workspace")
        with tempfile.TemporaryDirectory(dir="/tmp") as directory:
            state = Path(directory) / "cwd"
            state.touch()
            argv = command(
                server.tools, server.workspace, proof=False, socket=server.proof
            )
            index = argv.index("--chdir")
            argv[index:index] = ["--bind", str(state), "/tmp/cwd"]
            with subprocess.Popen(
                [
                    *argv,
                    "/bin/bash",
                    "--noprofile",
                    "--norc",
                    "-c",
                    "cd -- \"$1\" || exit 1; shift; trap 'pwd -P > /tmp/cwd' EXIT\n"
                    + script,
                    "bash",
                    server.cwd,
                ],
                env=ENV,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
            ) as proc:
                try:
                    with selectors.DefaultSelector() as selector:
                        selector.register(self.connection, selectors.EVENT_READ)
                        selector.register(proc.stdout, selectors.EVENT_READ)
                        while True:
                            remaining = deadline - time.monotonic()
                            if server.stopping.is_set() or remaining <= 0:
                                return 124
                            for key, _ in selector.select(min(remaining, 0.1)):
                                if key.fileobj is self.connection:
                                    return 124
                                chunk = os.read(proc.stdout.fileno(), 65536)
                                if not chunk:
                                    status = proc.wait(
                                        timeout=max(0, deadline - time.monotonic())
                                    )
                                    if not background:
                                        with state.open("rb") as stream:
                                            cwd = (
                                                stream.read(4096)
                                                .decode(errors="replace")
                                                .rstrip("\n")
                                            )
                                        if cwd == "/work" or cwd.startswith("/work/"):
                                            server.cwd = cwd
                                    return status if status >= 0 else 128 - status
                                self.wfile.write(f"{len(chunk)}\n".encode() + chunk)
                finally:
                    if proc.poll() is None:
                        proc.kill()


class ShellServer(socketserver.ThreadingUnixStreamServer):
    daemon_threads = False


@contextmanager
def bridge(directory: Path, tools: Toolchain):
    """Host service. Only the client socket enters the CLI domain."""
    workspace = directory / "workspace"
    baseline = directory / "baseline"
    with tempfile.TemporaryDirectory(dir="/tmp") as temp:
        root = Path(temp)
        proof = root / "prove.sock"
        endpoint = root / "bash.sock"
        with (
            JsonlWriter(root / "shell.jsonl") as log,
            ProofService(proof, tools, workspace, baseline, log) as prover,
            ShellServer(str(endpoint), ShellHandler) as server,
        ):
            server.tools, server.proof, server.workspace = tools, proof, workspace
            server.cwd, server.log, server.stopping = "/work", log, threading.Event()
            for worker in (server, prover):
                threading.Thread(
                    target=worker.serve_forever, args=(0.05,), daemon=True
                ).start()
            try:
                yield endpoint
            finally:
                server.stopping.set()
                server.shutdown()
                server.server_close()
                prover.shutdown()
                if directory.is_dir():
                    (directory / "shell-events.jsonl").write_bytes(
                        (root / "shell.jsonl").read_bytes()
                    )
                    (directory / "shell-settings.json").write_text(
                        json.dumps(RUNTIME_SETTINGS) + "\n"
                    )


def require_private_proc():
    """Refuse the launch before Claude starts if the worker lacks a private procfs."""
    child = subprocess.run(
        [
            "/usr/bin/bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/lib",
            "/lib",
            *(["--ro-bind", "/lib64", "/lib64"] if Path("/lib64").is_dir() else []),
            "--proc",
            "/proc",
            "--",
            "/usr/bin/test",
            "-r",
            "/proc/self/status",
        ],
        env=ENV,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    if child.returncode:
        raise RuntimeError(
            f"isolated Bash requires private procfs: {child.stderr.strip()}"
        )
