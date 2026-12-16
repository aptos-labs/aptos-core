from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

import main as replay


class ReplayCleanupTest(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.label_file = Path(tmp.name) / "run-label"
        self.get_credentials = self.start_patch(replay, "get_kubectl_credentials")
        self.start_patch(replay.KubernetesConfig, "load_kube_config")
        self.api = Mock()
        self.start_patch(replay.client, "CoreV1Api", return_value=self.api)

    def start_patch(self, obj, name, **kwargs):
        patcher = patch.object(obj, name, **kwargs)
        self.addCleanup(patcher.stop)
        return patcher.start()

    def run_cli(self, *args):
        with patch.object(sys, "argv", ["main.py", "--network", "mainnet", *args]):
            replay.main()

    def test_cancelled_run_uses_label_written_before_creating_pvcs(self):
        label_args = ("--run-label-file", str(self.label_file))

        def interrupt_start(scheduler):
            self.assertEqual(self.label_file.read_text(), scheduler.get_label())
            raise KeyboardInterrupt

        with (
            patch.object(replay, "read_skip_ranges", return_value=(10, 20, [])),
            patch.object(replay, "get_image", return_value="image:abcde"),
            patch.object(
                replay.ReplayScheduler, "start_pvc_creation_pipeline", interrupt_start
            ),
            self.assertRaises(KeyboardInterrupt),
        ):
            self.run_cli(*label_args)

        scope = {
            "namespace": "replay-verify",
            "label_selector": f"run={self.label_file.read_text()}",
        }
        self.api.delete_collection_namespaced_pod.assert_called_once_with(**scope)
        self.api.delete_collection_namespaced_persistent_volume_claim.assert_called_once_with(
            **scope
        )
        self.api.reset_mock()
        with (
            patch.object(replay, "read_skip_ranges", side_effect=AssertionError),
            patch.object(replay, "get_image", side_effect=AssertionError),
        ):
            self.run_cli("--cleanup", *label_args)

        self.api.delete_collection_namespaced_pod.assert_called_once_with(**scope)
        self.api.delete_collection_namespaced_persistent_volume_claim.assert_called_once_with(
            **scope
        )

    def test_simultaneous_runs_of_same_image_use_different_labels(self):
        with (
            patch.object(replay.datetime, "datetime") as clock,
            patch.object(replay, "read_skip_ranges", return_value=(10, 20, [])),
            patch.object(replay, "get_image", return_value="image:abcde"),
            patch.object(replay.ReplayScheduler, "start_pvc_creation_pipeline"),
            patch.object(replay.ReplayScheduler, "schedule", return_value=([], [])),
        ):
            clock.now.return_value.strftime.return_value = "20261210-193443"
            args = ("--run-label-file", str(self.label_file))
            self.run_cli(*args)
            first_label = self.label_file.read_text()
            self.run_cli(*args)
            self.assertNotEqual(first_label, self.label_file.read_text())

    def test_cleanup_without_label_file_argument_fails_closed(self):
        with self.assertRaises(SystemExit) as result:
            self.run_cli("--cleanup")
        self.assertEqual(result.exception.code, 2)
        self.get_credentials.assert_not_called()
        self.assertEqual(self.api.mock_calls, [])

    def test_invalid_or_missing_label_fails_before_connecting(self):
        args = ("--cleanup", "--run-label-file", str(self.label_file))
        with self.assertRaises(FileNotFoundError):
            self.run_cli(*args)
        for invalid in (
            "",
            "old-run-testnet",
            "run in (foo)-mainnet",
            "a" * 64 + "-mainnet",
        ):
            with self.subTest(label=invalid):
                self.label_file.write_text(invalid)
                with self.assertRaises(ValueError):
                    self.run_cli(*args)
        self.get_credentials.assert_not_called()
        self.assertEqual(self.api.mock_calls, [])
