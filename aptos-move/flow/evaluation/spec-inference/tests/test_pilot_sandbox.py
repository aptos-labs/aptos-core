from __future__ import annotations

import dataclasses
import json
import unittest
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch

from harness.pilot_sandbox import (
    AGENT_BOOGIE,
    BOOGIE_PROXY_SOCKET,
    _missing_parent_directories,
    _reject_development_options,
    _require_inside_round,
    _required_solver,
    _round_directory,
    _write_code_mode_host_wrapper,
    agent_landlock_paths,
    build_bwrap_command,
    build_bwrap_environment,
    Launch,
    preflight,
)


def _example_launch(root: Path) -> Launch:
    return Launch(
        command=(sys.executable, "-m", "harness.controller"),
        config=root / "config.json",
        run_manifest=root / "run.json",
        artifacts=root / "artifacts",
        run_id="test-run",
        shared_package=root / "snapshot",
        task_patch=root / "task.patch",
        plugin=root / "plugin",
        evaluation_root=root / "evaluation",
        python_root=None,
        move_flow=root / "move-flow",
        claude=root / "claude",
        boogie=root / "boogie",
        boogie_client=root / "boogie-proxy-client.py",
        mcp_client=root / "stdio-proxy-client.py",
        z3=root / "z3",
        landlock=root / "landlock-exec",
        feedback_level="acceptance",
    )


class PilotSandboxTest(unittest.TestCase):
    def test_parent_directories_do_not_recreate_system_mounts(self) -> None:
        directories = _missing_parent_directories(
            [Path("/home/test/study/harness"), Path("/etc/resolv.conf")]
        )
        self.assertIn(Path("/home/test/study"), directories)
        self.assertIn(Path("/etc"), directories)
        self.assertNotIn(Path("/usr"), directories)
        self.assertNotIn(Path("/lib"), directories)

    def test_the_agent_writes_only_its_workspace_and_telemetry(self) -> None:
        # The run directory holds the pristine baseline the judge compares
        # against and the run's own record. Write access there would let a
        # session rewrite the baseline to match an edited implementation, or
        # forge `run.json`; only the workspace and the telemetry file are the
        # agent's to write.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            launch = _example_launch(root)
            readable, writable = agent_landlock_paths(launch)
            run_dir = root / "artifacts" / "test-run"
            self.assertIn(run_dir / "workspace", writable)
            self.assertIn(run_dir / "flow-events.jsonl", writable)
            self.assertNotIn(run_dir, writable)
            for controller_owned in ("baseline", "run.json", "judge.json", "candidate-check.json"):
                self.assertNotIn(run_dir / controller_owned, writable)
            for needed in ("baseline", "candidate-check.json", "mcp.runtime.json", "plugin"):
                self.assertIn(run_dir / needed, readable)
            # A baseline cell is not given the task's criteria at all.
            baseline_launch = dataclasses.replace(launch, feedback_level="baseline")
            readable, _ = agent_landlock_paths(baseline_launch)
            self.assertNotIn(run_dir / "candidate-check.json", readable)

    def test_manifest_paths_may_not_escape_the_round(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            round_dir = root / "evaluation-artifacts" / "round-1"
            inside = round_dir / "schedule" / "snapshots" / "corpus"
            inside.mkdir(parents=True)
            # The scheduler writes these relative to the manifest, so the
            # legitimate shape climbs within the round and must be accepted.
            _require_inside_round(round_dir, (("shared_package", inside),))
            _require_inside_round(
                round_dir,
                (("shared_package", round_dir / "schedule" / "runs" / ".." / ".." / "plugins"),),
            )

            outside = root / "elsewhere"
            outside.mkdir()
            for escape in (
                outside,
                round_dir / "schedule" / ".." / ".." / "other-round",
            ):
                with self.assertRaises(SystemExit) as raised:
                    _require_inside_round(round_dir, (("task_patch", escape),))
                self.assertIn("escapes the round directory", str(raised.exception))

    def test_preflight_hides_host_paths_and_confines_the_agent_proc(self) -> None:
        # The security property, asserted unconditionally: this is the only
        # test that runs the real `landlock-exec`, and nothing in CI runs it.
        result = preflight()
        self.assertEqual(8, result["policy_version"])
        self.assertTrue(result["isolation"], result["detail"])
        self.assertIn(
            "host-path-agent-proc-and-all-protocol-network-isolation=passed",
            result["detail"],
        )

    def test_preflight_runs_the_prover_chain_as_an_agent_grandchild(self) -> None:
        # Whether this host can run the solver chain is a separate question,
        # and one a host without Boogie or Z3 cannot answer. A round still
        # needs both -- `passed` is their conjunction -- but reporting a
        # missing solver as a failing sandbox policy would be untrue.
        result = preflight()
        if result["prover_pipeline"] is None:
            self.skipTest(f"sandbox isolation probe did not run: {result['detail']}")
        try:
            _required_solver("BOOGIE_EXE", "boogie")
            _required_solver("Z3_EXE", "z3")
        except SystemExit as error:
            self.skipTest(f"no solver toolchain on this host: {error}")
        self.assertTrue(result["prover_pipeline"], result["detail"])
        self.assertTrue(result["passed"], result["detail"])
        self.assertIn("prover-pipeline-as-agent-grandchild=passed", result["detail"])

    def test_wrapper_keeps_credentials_out_of_process_arguments(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            evaluation_root = root / "evaluation"
            artifacts = root / "artifacts"
            staging = root / "staging"
            for directory in (
                evaluation_root / "harness",
                evaluation_root / "prompts",
                artifacts,
                staging,
                root / "snapshot",
                root / "plugin",
            ):
                directory.mkdir(parents=True, exist_ok=True)
            paths = {
                name: root / name
                for name in (
                    "config",
                    "run",
                    "move-flow",
                    "claude",
                    "boogie",
                    "boogie-proxy-client.py",
                    "stdio-proxy-client.py",
                    "z3",
                    "landlock",
                )
            }
            for path in paths.values():
                path.touch()
            launch = Launch(
                command=(sys.executable, "-m", "harness.controller"),
                config=paths["config"],
                run_manifest=paths["run"],
                artifacts=artifacts,
                run_id="test-run",
                shared_package=root / "snapshot",
                task_patch=paths["run"],
                plugin=root / "plugin",
                evaluation_root=evaluation_root,
                python_root=None,
                move_flow=paths["move-flow"],
                claude=paths["claude"],
                boogie=paths["boogie"],
                boogie_client=paths["boogie-proxy-client.py"],
                mcp_client=paths["stdio-proxy-client.py"],
                z3=paths["z3"],
                landlock=paths["landlock"],
                feedback_level="acceptance",
            )
            with (
                patch("harness.pilot_sandbox._required_executable", return_value=Path("/usr/bin/bwrap")),
                patch.dict(os.environ, {"MOVE_INFERENCE_EVAL_SANDBOXED": "host-value", "CLAUDE_CODE_OAUTH_TOKEN": "test-subscription-token"}),
            ):
                command = build_bwrap_command(launch, staging)
                environment = build_bwrap_environment(launch)

        self.assertNotIn("--clearenv", command)
        self.assertNotIn("--setenv", command)
        self.assertNotIn("test-subscription-token", command)
        self.assertNotIn("host-value", command)
        self.assertEqual("1", environment["MOVE_INFERENCE_EVAL_SANDBOXED"])
        self.assertEqual(
            "test-subscription-token", environment["CLAUDE_CODE_OAUTH_TOKEN"]
        )
        self.assertNotIn("host-value", environment.values())

    def test_kimi_gateway_has_private_network_and_no_host_auth(self):
        from dataclasses import replace
        from harness import kimi

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            launch = replace(_example_launch(root), kimi_gateway=True)
            with patch("harness.pilot_sandbox._required_executable", return_value=Path("/usr/bin/bwrap")):
                with self.assertRaises(ValueError):
                    build_bwrap_command(launch, root)
                command = build_bwrap_command(launch, root, root / "gateway.sock")
            with patch.dict(os.environ, {
                "ANTHROPIC_BASE_URL": "https://example.invalid", "ANTHROPIC_API_KEY": "secret",
                "ANTHROPIC_AUTH_TOKEN": "secret", "CLAUDE_CODE_OAUTH_TOKEN": "secret",
            }):
                env = build_bwrap_environment(launch)
            self.assertNotIn("secret", env.values())
            self.assertEqual(env["ANTHROPIC_BASE_URL"], kimi.LOCAL)
            self.assertEqual(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], kimi.MODEL)
            self.assertIn("--unshare-net", command)
            self.assertIn("harness.kimi", command)
            self.assertIn(kimi.SOCKET, command)
            self.assertEqual(set(kimi.SETTINGS), {"apiKeyHelper"})

    def test_codex_environment_excludes_other_provider_credentials(self) -> None:
        launch = dataclasses.replace(
            _example_launch(Path("/eval")),
            agent_runtime="codex",
            codex=Path("/eval/codex"),
        )
        inherited = {
            "ANTHROPIC_AUTH_TOKEN": "glm-secret",
            "ANTHROPIC_API_KEY": "api-secret",
            "CLAUDE_CODE_OAUTH_TOKEN": "oauth-secret",
            "ANTHROPIC_BASE_URL": "https://provider.invalid",
            "SSL_CERT_FILE": "/etc/ssl/cert.pem",
        }
        with patch.dict(os.environ, inherited, clear=True):
            environment = build_bwrap_environment(launch)
        for name in (
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
        ):
            self.assertNotIn(name, environment)
        self.assertEqual("/etc/ssl/cert.pem", environment["SSL_CERT_FILE"])

    def test_the_agent_is_confined_more_narrowly_than_the_sandbox(self) -> None:
        launch = _example_launch(Path("/eval"))
        readable, writable = agent_landlock_paths(launch)

        # The agent edits its workspace and reads its plugin and toolchain.
        self.assertIn(launch.plugin, readable)
        self.assertIn(launch.move_flow, readable)
        self.assertIn(launch.artifacts / launch.run_id / "workspace", writable)
        # The apparatus it is measured against is mounted for the controller
        # and stays out of the agent's reach.
        self.assertNotIn(launch.evaluation_root / "harness", readable + writable)
        self.assertNotIn(launch.evaluation_root / "prompts", readable + writable)
        self.assertNotIn(launch.shared_package, readable + writable)
        self.assertNotIn(launch.task_patch, readable + writable)
        self.assertNotIn(launch.config, readable + writable)
        # Boogie runs on the controller's side of the proxy: the agent gets the
        # client under `/opt`, never the executable. Z3 it needs itself, for
        # `move-flow`'s version probe.
        self.assertNotIn(launch.boogie, readable + writable)
        self.assertIn(launch.z3, readable)
        self.assertIn(Path("/opt"), readable)

    def test_codex_gets_only_the_mcp_bridge_not_move_flow(self) -> None:
        launch = dataclasses.replace(
            _example_launch(Path("/eval")),
            agent_runtime="codex",
            codex=Path("/eval/codex"),
        )
        readable, writable = agent_landlock_paths(launch)
        run_dir = launch.artifacts / launch.run_id
        self.assertNotIn(launch.move_flow, readable)
        self.assertNotIn(launch.z3, readable)
        self.assertIn(launch.artifacts / launch.run_id / "plugin", readable)
        self.assertNotIn(run_dir / "mcp.runtime.json", readable)
        self.assertNotIn(run_dir / "baseline", readable)
        self.assertNotIn(run_dir / "flow-events.jsonl", writable)
        self.assertIn(Path("/opt"), readable)

    def test_codex_code_mode_host_cannot_read_the_private_auth_home(self) -> None:
        launch = dataclasses.replace(
            _example_launch(Path("/eval")),
            agent_runtime="codex",
            codex=Path("/eval/codex"),
        )
        with tempfile.TemporaryDirectory() as temporary:
            wrapper = _write_code_mode_host_wrapper(launch, Path(temporary))
            command = wrapper.read_text()
        private_home = str(launch.artifacts / ".sandbox-home")
        self.assertNotIn(f"--rw {private_home}", command)
        self.assertIn(str(launch.artifacts / launch.run_id / "workspace"), command)

    def test_the_agent_boogie_is_the_proxy_client(self) -> None:
        launch = _example_launch(Path("/eval"))
        with (
            tempfile.TemporaryDirectory() as staging,
            patch("harness.pilot_sandbox._required_executable", return_value=Path("/usr/bin/bwrap")),
        ):
            command = build_bwrap_command(launch, Path(staging))
            environment = build_bwrap_environment(launch)
        client = command.index(str(launch.boogie_client))
        self.assertEqual("--ro-bind", command[client - 1])
        self.assertEqual(str(AGENT_BOOGIE), command[client + 1])
        for name, value in (
            ("BOOGIE_EXE", str(launch.boogie)),
            ("MOVE_INFERENCE_BOOGIE_REAL", str(launch.boogie)),
            ("MOVE_INFERENCE_BOOGIE_AGENT", str(AGENT_BOOGIE)),
            ("MOVE_INFERENCE_BOOGIE_PROXY", str(BOOGIE_PROXY_SOCKET)),
        ):
            self.assertEqual(value, environment[name])

    def test_production_wrapper_rejects_fake_agent(self) -> None:
        with self.assertRaises(SystemExit) as raised:
            _reject_development_options(
                [sys.executable, "-m", "harness.controller", "--agent", "fake"]
            )
        self.assertIn("permits only --agent claude or codex", str(raised.exception))

    def test_production_wrapper_accepts_codex_agent(self) -> None:
        _reject_development_options(
            [sys.executable, "-m", "harness.controller", "--agent", "codex"]
        )

    def test_production_wrapper_rejects_development_options(self) -> None:
        for option in ("--fake-script", "--allow-unsandboxed"):
            with self.assertRaises(SystemExit) as raised:
                _reject_development_options(
                    [sys.executable, "-m", "harness.controller", option]
                )
            self.assertIn("rejects development option", str(raised.exception))


class StagingCleanupTest(unittest.TestCase):
    """An abandoned cell must not leave the agent's workspace on disk.

    The dispatcher stops a cell with SIGTERM. Ending on the default
    disposition would skip the staging cleanup, leaving whatever the agent
    wrote -- including a credential it can read from its own `/proc/self` --
    in a tree that outlives the run and never reaches the redaction sweep.
    """

    def test_a_terminating_signal_unwinds_instead_of_killing(self) -> None:
        import os
        import signal as signal_module

        from harness.pilot_sandbox import _cleanup_on_termination

        cleaned = []
        with self.assertRaises(SystemExit) as raised:
            with _cleanup_on_termination():
                try:
                    os.kill(os.getpid(), signal_module.SIGTERM)
                finally:
                    cleaned.append("staging removed")
        self.assertEqual(["staging removed"], cleaned)
        self.assertEqual(128 + signal_module.SIGTERM, raised.exception.code)

    def test_the_previous_handler_is_restored(self) -> None:
        import signal as signal_module

        from harness.pilot_sandbox import _cleanup_on_termination

        before = signal_module.getsignal(signal_module.SIGTERM)
        with _cleanup_on_termination():
            pass
        self.assertIs(before, signal_module.getsignal(signal_module.SIGTERM))


if __name__ == "__main__":
    unittest.main()


class RoundDirectoryTest(unittest.TestCase):
    """Every mounted path must belong to one round under evaluation-artifacts."""

    ROOT = Path("/eval")

    def test_a_round_path_resolves_to_its_round(self) -> None:
        self.assertEqual(
            Path("/eval/evaluation-artifacts/round-002"),
            _round_directory(
                self.ROOT,
                Path("/eval/evaluation-artifacts/round-002/schedule/runs/a.json"),
            ),
        )

    def test_a_path_outside_evaluation_artifacts_has_no_round(self) -> None:
        self.assertIsNone(_round_directory(self.ROOT, Path("/eval/config/default.json")))
        self.assertIsNone(_round_directory(self.ROOT, Path("/etc/passwd")))

    def test_the_artifacts_root_itself_is_not_a_round(self) -> None:
        self.assertIsNone(
            _round_directory(self.ROOT, Path("/eval/evaluation-artifacts"))
        )


class InterruptedEvidenceTest(unittest.TestCase):
    def test_retains_redacted_partial_evidence_without_publishing_outcome(self):
        import os
        from unittest.mock import patch
        from harness.pilot_sandbox import preserve_interrupted_run
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = root / 'staging' / 'cell-1'
            run.mkdir(parents=True)
            (run / 'workspace').mkdir()
            (run / 'workspace/source.move').write_text('test-secret-value')
            (run / 'unsafe-link').symlink_to('/etc/passwd')
            outside = root / 'outside'
            outside.mkdir()
            (outside / 'source.move').write_text('test-secret-value')
            (run / 'unsafe-directory-link').symlink_to(outside, target_is_directory=True)
            events = run / 'claude-events.jsonl'
            events.write_bytes(b'{"event":"sdk_query_start","received_monotonic_ns":0}\n{"unfinished":"\xe2')
            original = events.read_bytes()
            with (
                patch.dict(os.environ, {'CLAUDE_CODE_OAUTH_TOKEN': 'test-secret-value'}),
                patch.object(Path, 'rglob', side_effect=AssertionError('recursive glob is unsafe here')),
            ):
                archived = preserve_interrupted_run(run, root/'runs', 'SystemExit')
            self.assertEqual('[REDACTED]', (archived/'workspace/source.move').read_text())
            self.assertFalse((archived/'unsafe-link').exists())
            self.assertFalse((archived/'unsafe-directory-link').exists())
            self.assertEqual('test-secret-value', (outside/'source.move').read_text())
            self.assertEqual(original, (archived/'claude-events.jsonl').read_bytes())
            self.assertFalse((root/'runs/cell-1').exists())
            self.assertFalse((archived/'judge.json').exists())
            metrics = json.loads((archived/'sdk-metrics.json').read_text())
            self.assertFalse(metrics['totals_complete'])
            self.assertGreater(metrics['truncated_tail_bytes'], 0)


    def test_kimi_signal_retains_hidden_response_without_judge(self):
        import contextlib
        import signal
        from types import SimpleNamespace
        from harness.pilot_sandbox import run_isolated

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            launch = dataclasses.replace(_example_launch(root), kimi_gateway=True)
            server = SimpleNamespace(attempts=[{"http_status": 200, "model": "other", "id": "hidden"}],
                                     wrong_model=True, efforts=["max"])

            def interrupt(_launch, staging, socket):
                (staging / launch.run_id).mkdir()
                os.kill(os.getpid(), signal.SIGTERM)

            with patch("harness.pilot_sandbox.kimi.broker", return_value=contextlib.nullcontext(
                (root / "gateway.sock", server)
            )), patch("harness.pilot_sandbox.build_bwrap_command", side_effect=interrupt):
                with self.assertRaises(SystemExit):
                    run_isolated(launch)
            evidence = next((launch.artifacts.parent / "interrupted-runs").glob(
                "*/test-run/gateway-interruption.json"))
            self.assertTrue(json.loads(evidence.read_text())["wrong_model"])
            self.assertFalse((evidence.parent / "judge.json").exists())

    def test_signal_archives_evidence_and_cleans_private_staging(self):
        import signal
        from harness.pilot_sandbox import run_isolated

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            launch = _example_launch(root)

            def interrupted_command(_launch, staging):
                run = staging / launch.run_id
                run.mkdir()
                (run / "claude-events.jsonl").write_text(
                    '{"event":"sdk_query_start","received_monotonic_ns":0}\n'
                )
                (staging / ".sandbox-home" / "private").write_text("private")
                os.kill(os.getpid(), signal.SIGTERM)
                raise AssertionError("signal did not unwind")

            with patch("harness.pilot_sandbox.build_bwrap_command", side_effect=interrupted_command):
                with self.assertRaises(SystemExit):
                    run_isolated(launch)
            archived = list((root / "interrupted-runs").glob("*/test-run"))
            self.assertEqual(1, len(archived))
            self.assertTrue((archived[0] / "interruption.json").is_file())
            self.assertFalse((launch.artifacts / launch.run_id).exists())
            self.assertFalse((launch.artifacts / ".sandbox-staging").exists())
            self.assertFalse(list(root.rglob("private")))
