# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

from harness.artifacts import JsonlWriter
from harness.isolated_shell import (
    ProofService,
    Toolchain,
    bridge,
    command,
    snapshot,
)


class ShellTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.base, self.work = root / "baseline", root / "workspace"
        for path in (self.base, self.work):
            (path / "sources").mkdir(parents=True)
            (path / "sources/a.move").write_text("original")
            (path / "Move.toml").write_text("sealed")
        self.tools = Toolchain(
            Path("sandbox/landlock-exec").resolve(),
            Path("/bin/false"),
            Path("/bin/false"),
            Path("/bin/false"),
            "a::b",
            40,
        )

    def shell(self, script, endpoint=None, **options):
        from types import SimpleNamespace

        if endpoint is None:
            with bridge(self.work.parent, self.tools) as service:
                return self.shell(script, service, **options)
        with socket.socket(socket.AF_UNIX) as client:
            client.connect(str(endpoint))
            client.sendall(json.dumps(dict(command=script, **options)).encode() + b"\n")
            with client.makefile("rb") as stream:
                output = b""
                while True:
                    size = int(stream.readline())
                    if size <= 0:
                        return SimpleNamespace(returncode=-size, stdout=output.decode())
                    output += stream.read(size)

    def test_only_private_proc_and_separate_proof_mounts(self):
        for proof in (False, True):
            argv = command(
                self.tools, self.work, proof=proof, socket=Path("/tmp/test.sock")
            )
            self.assertNotIn("--proc", argv)
            self.assertIn("--unshare-all", argv)
            self.assertIn("--deny-network", argv)
            self.assertEqual(argv.count("/proc"), 2 if proof else 0)
            self.assertNotIn("/usr", argv)
            self.assertNotIn("/opt/gateway.sock", argv)
            self.assertEqual("/bin/boogie" in argv, proof)

    def test_state_background_and_deadline(self):
        with bridge(self.work.parent, self.tools) as endpoint:
            self.assertEqual(self.shell("cd sources", endpoint).returncode, 0)
            self.assertEqual(
                self.shell("pwd", endpoint).stdout, str(self.work / "sources") + "\n"
            )
            self.assertEqual(
                self.shell(
                    "cd ..; exit 7", endpoint, run_in_background=True
                ).returncode,
                7,
            )
            self.assertEqual(
                self.shell("pwd", endpoint).stdout, str(self.work / "sources") + "\n"
            )
            result = self.shell(
                "(sleep 0.4; echo leak > ../leak) & wait", endpoint, timeout=100
            )
            self.assertEqual(result.returncode, 124)
            time.sleep(0.5)
            self.assertFalse((self.work / "leak").exists())
        log = (self.work.parent / "shell-events.jsonl").read_text()
        self.assertEqual(log.count("bash_start"), 5)
        self.assertEqual(log.count("bash_end"), 5)

    def test_early_output_close_and_cancel(self):
        for disconnect in (True, False):
            started = time.monotonic()
            with bridge(self.work.parent, self.tools) as endpoint:
                client = socket.socket(socket.AF_UNIX)
                client.connect(str(endpoint))
                client.sendall(
                    json.dumps(
                        {
                            "command": "echo ready; exec >&- 2>&-; (sleep 0.5; echo late > leak) & wait"
                        }
                    ).encode()
                    + b"\n"
                )
                self.assertIn(b"ready", client.recv(100))
                time.sleep(0.05)
                if disconnect:
                    client.close()
                    time.sleep(0.1)
            client.close()
            self.assertLess(time.monotonic() - started, 1.5)
            time.sleep(0.55)
            self.assertFalse((self.work / "leak").exists())
            log = (self.work.parent / "shell-events.jsonl").read_text()
            self.assertIn("disconnected" if disconnect else "shutdown", log)

    def test_absolute_paths_and_temp(self):
        with bridge(self.work.parent, self.tools) as endpoint:
            first = self.shell(
                f"cat {self.work}/sources/a.move; echo ok > /tmp/session; export FOO=bar",
                endpoint,
            )
            self.assertEqual(first.stdout, "original")
            self.assertEqual(
                self.shell("cat /tmp/session; echo ${FOO-unset}", endpoint).stdout,
                "ok\nunset\n",
            )

    def test_proof_cancellation_with_queued_input_and_shutdown(self):
        for stop in (True, False):
            with (
                self.subTest(stop=stop),
                JsonlWriter(self.work.parent / "proof.log") as log,
                ProofService(
                    self.work.parent / f"proof-{stop}",
                    self.tools,
                    self.work,
                    self.base,
                    log,
                ) as service,
            ):
                child = MagicMock(returncode=-9)
                child.__enter__.return_value = child
                child.communicate.side_effect = [
                    subprocess.TimeoutExpired("move", 0.1),
                    ("", None),
                ]
                reader, writer = socket.socketpair()
                with (
                    reader,
                    writer,
                    patch(
                        "harness.isolated_shell.subprocess.Popen",
                        return_value=child,
                    ),
                ):
                    if stop:
                        service.stopping.set()
                    else:
                        writer.sendall(b"extra queued bytes")
                        writer.close()
                    service.prove(reader)
                    child.kill.assert_called_once()

    def test_mounts_and_descendants(self):
        result = self.shell(
            """set -eu
test "$PWD" = WORKSPACE
test -z "${ANTHROPIC_API_KEY-}"
test ! -e /proc
for p in /proc/HOST_PID/cmdline /proc/HOST_PID/environ /opt/gateway.sock /tmp/move-inference-boogie.sock /tmp/move-inference-mcp.sock /usr/local/cargo/bin/move-flow /bin/boogie /bin/z3 /home/wrw; do
    test ! -e "$p"
done
! command -v move-flow
! command -v move-prover
bash -c 'python3 -I -c "import socket; socket.socket(socket.AF_INET)"' && exit 7
bash -c 'python3 -I -c "import socket; socket.socket(socket.AF_INET6)"' && exit 8
echo edited > sources/a.move
echo done""".replace("HOST_PID", str(os.getpid())).replace("WORKSPACE", str(self.work))
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(
            result.stdout.count("Operation not permitted"), 2, result.stdout
        )
        self.assertEqual((self.work / "sources/a.move").read_text(), "edited\n")

    def test_no_custom_proof_flags(self):
        result = self.shell("move prove --vc-timeout 999 --infer")
        self.assertEqual(result.returncode, 125, result.stdout)
        self.assertNotIn(
            "stock_move_start", (self.work.parent / "shell-events.jsonl").read_text()
        )

    def test_stock_move_proof_and_rejection(self):
        """The identity function returns x. Reject the specification requiring a different result."""
        from harness.pilot_sandbox import PROBE_MODULE

        binaries = []
        for name in ("move", "boogie", "z3"):
            executable = os.environ.get(name.upper() + "_EXE") or shutil.which(name)
            self.assertTrue(executable, f"worker lacks stock {name}")
            binaries.append(Path(executable).resolve(strict=True))
        self.tools = Toolchain(self.tools.landlock, *binaries, "probe::identity", 40)
        for package in (self.work, self.base):
            (package / "Move.toml").write_text(
                '[package]\nname = "probe"\nversion = "0.0.0"\n'
            )
            (package / "sources/a.move").write_text(PROBE_MODULE)
        script = "move prove --package-dir . --only probe::identity --vc-timeout 40"
        with bridge(self.work.parent, self.tools) as endpoint:
            good = self.shell(script, endpoint)
            self.assertEqual(good.returncode, 0, good.stdout)
            (self.work / "sources/a.move").write_text(
                PROBE_MODULE.replace("result == x", "result != x")
            )
            bad = self.shell(script, endpoint)
            self.assertNotEqual(bad.returncode, 0, bad.stdout)
            self.assertIn("post-condition does not hold", bad.stdout.lower())
        records = [
            json.loads(line)
            for line in (self.work.parent / "shell-events.jsonl")
            .read_text()
            .splitlines()
        ]
        self.assertEqual(sum(r["event"] == "stock_move_result" for r in records), 2)

    def test_snapshot(self):
        (self.work / "Prover.toml").write_text("unsafe")
        (self.work / "Move.toml").write_text("modified")
        dest = self.work.parent / "copy"
        snapshot(self.base, self.work, dest)
        self.assertFalse((dest / "Prover.toml").exists())
        self.assertEqual((dest / "Move.toml").read_text(), "sealed")
        source = self.work / "sources/a.move"
        source.unlink()
        source.symlink_to("/etc/hosts")
        with self.assertRaises(OSError):
            snapshot(self.base, self.work, self.work.parent / "copy2")
