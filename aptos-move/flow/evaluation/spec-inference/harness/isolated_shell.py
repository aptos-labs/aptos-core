# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Host-side Bash and stock-prover workers. Neither joins the controller namespace."""

from __future__ import annotations

import fcntl
import json
import os
import secrets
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
    tools: Toolchain,
    workspace: Path,
    *,
    proof: bool,
    socket: Path | None = None,
    visible: Path | None = None,
):
    """Only the trusted prover gets read-only container procfs."""
    mount = str(visible or workspace) if not proof else "/work"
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
        mount,
        "--chdir",
        mount,
    ]
    for path in ("/lib", "/lib64", "/usr/lib"):
        if Path(path).is_dir():
            argv.extend(["--ro-bind", path, path])
    argv.extend(["--ro-bind", str(tools.landlock), "/guard"])
    if proof:
        # CoreCLR needs procfs. The untrusted shell never receives this bind.
        argv.extend(["--ro-bind", "/proc", "/proc"])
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
            mount,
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
    rbufsize = 0

    def handle(self):
        self.connection.settimeout(1)
        try:
            args = json.loads(self.rfile.readline(16384))
            if args != self.server.tools.arguments():
                raise ValueError("expected the scheduled move prove command")
            self.connection.settimeout(None)
            result = self.server.prove(self.connection)
            response = [result.returncode, result.stdout]
        except (ValueError, OSError, subprocess.TimeoutExpired):
            response = [125, "move: Operation not permitted\n"]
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
        self.stopping = threading.Event()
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
                            client.recv(1, socket.MSG_PEEK | socket.MSG_DONTWAIT)
                            disconnected = (
                                True  # EOF or unexpected extra protocol bytes
                            )
                        except BlockingIOError:
                            disconnected = False
                        except OSError:
                            disconnected = True
                        if (
                            disconnected
                            or self.stopping.is_set()
                            or time.monotonic() >= deadline
                        ):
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
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect("/opt/bash.sock")
        client.sendall(json.dumps({"prepare": data}).encode() + b"\n")
        token = client.makefile("rb").readline().decode().strip()
    if len(token) != 32 or not token.isalnum():
        raise RuntimeError("missing worker ticket")
    # Only the random single-use ticket crosses the process argument boundary.
    sync_cwd = any(name in data["command"] for name in ("cd", "pushd", "popd"))
    command = (
        f"/usr/bin/python3 -I /opt/bash-client.py {token}; __rc=$?; "
        + (
            f'if [[ -s /tmp/{token} ]]; then builtin cd -- "$(< /tmp/{token})"; fi; '
            if sync_cwd
            else ""
        )
        + f'if [[ -s /tmp/{token}.sig ]]; then builtin kill -"$(< /tmp/{token}.sig)" $$; fi; '
        '(exit "$__rc")'
    )
    if data.get("run_in_background"):
        command = f"/usr/bin/python3 -I /opt/bash-client.py {token}"
    return PermissionResultAllow(
        updated_input={
            **data,
            "description": data.get("description") or data["command"],
            "command": command,
        }
    )


class ShellHandler(socketserver.StreamRequestHandler):
    def handle(self):
        server = self.server
        self.connection.settimeout(2)
        data = json.loads(self.rfile.readline(1024 * 1024))
        if "prepare" in data:
            token = secrets.token_hex(16)
            server.tickets[token] = data["prepare"]
            self.wfile.write(token.encode() + b"\n")
            return
        native = "ticket" in data
        if native:
            data = server.tickets.pop(data["ticket"])
        script = data["command"]
        # Let the native CLI expire its own timer and close the client pipe
        # first so the ordinary timeout result is preserved.
        deadline = (
            time.monotonic()
            + min(600, max(0.001, data.get("timeout", 120000) / 1000))
            + (1800 if native else 0)
        )
        start = time.monotonic_ns()
        self.status = None
        self.signal = None
        self.outcome = "failed"
        server.log.emit(
            "bash_start",
            invocation=start,
            command=script,
            cwd=server.cwd,
            background=data.get("run_in_background", False),
        )
        try:
            self.execute(script, deadline, bool(data.get("run_in_background")))
            self.wfile.write(
                f"{-(self.status if self.status is not None else 124)}\n".encode()
            )
            if native:
                self.wfile.write(json.dumps([server.cwd, self.signal]).encode() + b"\n")
        except (BrokenPipeError, ConnectionResetError, TimeoutError):
            self.outcome = "disconnected"
        finally:
            server.log.emit(
                "bash_end", invocation=start, exit=self.status, transport=self.outcome
            )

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
            signal_path = Path(directory) / "signal"
            signal_path.touch()
            argv = command(
                server.tools,
                server.workspace,
                proof=False,
                socket=server.proof,
                visible=server.visible,
            )
            source = Path(directory) / "command"
            source.write_text(script)
            index = argv.index("--tmpfs")
            argv[index : index + 2] = ["--bind", str(server.temp), "/tmp"]
            index = argv.index("--chdir")
            argv[index + 1] = server.cwd
            argv[index:index] = [
                "--bind",
                str(signal_path),
                "/state/signal",
                "--ro-bind",
                str(Path(__file__).resolve().parents[1] / "sandbox/bash-supervisor.py"),
                "/state/supervisor",
                "--bind",
                str(state),
                "/state/cwd",
                "--ro-bind",
                str(source),
                "/state/script",
            ]
            index = argv.index("--rw")
            argv[index:index] = ["--rw", "/state/signal", "--rw", "/state/cwd"]
            with subprocess.Popen(
                [*argv, "/bin/python3", "-I", "/state/supervisor"],
                env=ENV,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
            ) as proc:
                try:
                    with selectors.DefaultSelector() as selector:
                        selector.register(self.connection, selectors.EVENT_READ)
                        selector.register(proc.stdout, selectors.EVENT_READ)
                        eof = False
                        while True:
                            remaining = deadline - time.monotonic()
                            if server.stopping.is_set() or remaining <= 0:
                                self.outcome = (
                                    "shutdown"
                                    if server.stopping.is_set()
                                    else "deadline"
                                )
                                return
                            if eof and proc.poll() is not None:
                                with signal_path.open("rb") as stream:
                                    marker = stream.read(3)
                                if (
                                    marker.isdigit()
                                    and 0 < int(marker) < 65
                                    and proc.returncode == 128 + int(marker)
                                ):
                                    self.signal = int(marker)
                                self.status = (
                                    proc.returncode
                                    if proc.returncode >= 0
                                    else 128 - proc.returncode
                                )
                                self.outcome = "completed"
                                if not background:
                                    with state.open("rb") as stream:
                                        cwd = (
                                            stream.read(4096)
                                            .decode(errors="replace")
                                            .rstrip("\n")
                                        )
                                    if (
                                        cwd
                                        and Path(cwd).is_relative_to(server.visible)
                                        and ".." not in Path(cwd).parts
                                    ):
                                        server.cwd = cwd
                                return
                            for key, _ in selector.select(min(remaining, 0.03)):
                                if key.fileobj is self.connection:
                                    self.outcome = "disconnected"
                                    return
                                chunk = os.read(proc.stdout.fileno(), 65536)
                                if not chunk:
                                    eof = True
                                    selector.unregister(proc.stdout)
                                else:
                                    self.wfile.write(f"{len(chunk)}\n".encode() + chunk)
                finally:
                    if proc.poll() is None:
                        proc.kill()
                    elif self.status is None:
                        self.status = proc.returncode


class ShellServer(socketserver.ThreadingUnixStreamServer):
    daemon_threads = False


@contextmanager
def bridge(directory: Path, tools: Toolchain, visible: Path | None = None):
    """Host service. Only the client socket enters the CLI domain."""
    workspace = directory / "workspace"
    baseline = directory / "baseline"
    with tempfile.TemporaryDirectory(dir="/tmp") as temp:
        root = Path(temp)
        proof = root / "prove.sock"
        endpoint = root / "bash.sock"
        with (
            (Path("/tmp") / f"move-evaluation-{os.getuid()}.lock").open("a") as lock,
            JsonlWriter(root / "shell.jsonl") as log,
            ProofService(proof, tools, workspace, baseline, log) as prover,
            ShellServer(str(endpoint), ShellHandler) as server,
        ):
            server.tools, server.proof, server.workspace = tools, proof, workspace
            server.visible = visible or workspace
            server.temp = root / "tmp"
            server.temp.mkdir()
            server.tickets = {}
            server.cwd, server.log, server.stopping = (
                str(server.visible),
                log,
                prover.stopping,
            )
            for worker in (server, prover):
                threading.Thread(
                    target=worker.serve_forever, args=(0.05,), daemon=True
                ).start()
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                log.emit(
                    "isolation",
                    proc="shared container, not mounted in Bash",
                    concurrent_other_cells=0,
                )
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
