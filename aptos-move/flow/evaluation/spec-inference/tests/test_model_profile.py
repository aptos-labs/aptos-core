from dataclasses import asdict, replace
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from harness.config import ExperimentConfig
from harness.credentials import redact, redact_tree, require_provider_auth
from harness.model_profile import (
    CODEX_CLI_VERSIONS,
    CODEX_CODE_MODE_HOST_SHA256,
    PROFILES,
    codex_code_mode_host_sha256,
    select_model,
    subscription_environment,
)


ROOT = Path(__file__).resolve().parent.parent


class ModelProfileTest(unittest.TestCase):
    def setUp(self) -> None:
        self.config = replace(
            ExperimentConfig.load(ROOT / "config/default.json"),
            model=PROFILES["opus"][0], provider_base_url=PROFILES["opus"][1],
            effort="xhigh", claude_code_version="2.1.358",
        )

    def test_select_preserves_limits_and_cannot_overwrite(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "config.json"
            select_model(ROOT / "config/default.json", output, "opus")
            self.assertEqual(ExperimentConfig.load(output), self.config)
            with self.assertRaises(FileExistsError):
                select_model(output, output, "glm")
            self.assertEqual(ExperimentConfig.load(output), self.config)

    def test_subscription_clears_competing_authentication(self) -> None:
        original = {
            "CLAUDE_CODE_OAUTH_TOKEN": "test-oauth-secret",
            "ANTHROPIC_API_KEY": "test-api-secret",
            "ANTHROPIC_AUTH_TOKEN": "test-glm-secret",
            "ANTHROPIC_BASE_URL": PROFILES["glm"][1],
            "ANTHROPIC_DEFAULT_OPUS_MODEL": PROFILES["glm"][0],
            "CLAUDE_CODE_USE_FOUNDRY": "1", "ZAI_API_KEY": "test-zai-secret",
        }
        env = subscription_environment(self.config, original)
        self.assertEqual(env["ANTHROPIC_MODEL"], "claude-opus-5")
        self.assertEqual(env["CLAUDE_CODE_EFFORT_LEVEL"], "xhigh")
        self.assertEqual(env["ANTHROPIC_BASE_URL"], PROFILES["opus"][1])
        for name in ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_DEFAULT_OPUS_MODEL", "CLAUDE_CODE_USE_FOUNDRY", "ZAI_API_KEY"):
            self.assertNotIn(name, env)
        with patch.dict(os.environ, env, clear=True):
            require_provider_auth(self.config.model, self.config.provider_base_url)

    def test_select_glm_restores_max_effort(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            opus = Path(directory) / "opus.json"
            glm = Path(directory) / "glm.json"
            select_model(ROOT / "config/default.json", opus, "opus")
            select_model(opus, glm, "glm")
            self.assertEqual(ExperimentConfig.load(glm).effort, "max")

    def test_select_sonnet_uses_subscription_and_xhigh_effort(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "sonnet.json"
            select_model(ROOT / "config/default.json", output, "sonnet")
            config = ExperimentConfig.load(output)
            self.assertEqual(config.model, "claude-sonnet-5")
            self.assertEqual(config.provider_base_url, "https://api.anthropic.com")
            self.assertEqual(config.effort, "xhigh")
            env = subscription_environment(config, {
                "CLAUDE_CODE_OAUTH_TOKEN": "test-oauth-secret",
            })
            self.assertEqual(env["ANTHROPIC_MODEL"], "claude-sonnet-5")
            self.assertEqual(env["CLAUDE_CODE_EFFORT_LEVEL"], "xhigh")

    def test_select_sol56_uses_codex_with_high_effort(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "sol56.json"
            select_model(ROOT / "config/default.json", output, "sol56")
            config = ExperimentConfig.load(output)
            self.assertEqual(config.model, "gpt-5.6-sol")
            self.assertEqual(config.provider_base_url, "https://chatgpt.com/backend-api")
            self.assertEqual(config.effort, "high")
            self.assertEqual(config.agent_runtime, "codex")
            self.assertEqual(config.codex_cli_version, "0.153.2")
            self.assertEqual(
                config.codex_code_mode_host_sha256, codex_code_mode_host_sha256("0.153.2")
            )

    def test_select_sol61_uses_codex_with_high_effort(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "sol61.json"
            select_model(ROOT / "config/default.json", output, "sol61")
            config = ExperimentConfig.load(output)
            self.assertEqual(config.model, "gpt-6.1-sol")
            self.assertEqual(config.provider_base_url, "https://chatgpt.com/backend-api")
            self.assertEqual(config.effort, "high")
            self.assertEqual(config.agent_runtime, "codex")
            self.assertEqual(config.codex_cli_version, "0.160.1")
            self.assertEqual(
                config.codex_code_mode_host_sha256, codex_code_mode_host_sha256("0.160.1")
            )

    def test_select_terra56_uses_codex_with_high_effort_and_no_retries(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "terra56.json"
            select_model(
                ROOT / "config/default.json",
                output,
                "terra56",
                infrastructure_retries=0,
            )
            config = ExperimentConfig.load(output)
            self.assertEqual(config.model, "gpt-5.6-terra")
            self.assertEqual(config.provider_base_url, "https://chatgpt.com/backend-api")
            self.assertEqual(config.effort, "high")
            self.assertEqual(config.agent_runtime, "codex")
            self.assertEqual(config.infrastructure_retries, 0)
            self.assertEqual(config.codex_cli_version, "0.153.2")
            self.assertEqual(
                config.codex_code_mode_host_sha256, codex_code_mode_host_sha256("0.153.2")
            )

    def test_code_mode_host_is_pinned_per_release_and_linux_machine(self) -> None:
        self.assertEqual(
            set(CODEX_CODE_MODE_HOST_SHA256), set(CODEX_CLI_VERSIONS.values())
        )
        for version, digests in CODEX_CODE_MODE_HOST_SHA256.items():
            self.assertEqual(set(digests), {"aarch64", "x86_64"})
            for machine, digest in digests.items():
                with patch("harness.model_profile.platform.machine", return_value=machine):
                    self.assertEqual(codex_code_mode_host_sha256(version), digest)
            with patch("harness.model_profile.platform.machine", return_value="riscv64"):
                with self.assertRaisesRegex(ValueError, "no pinned Codex code-mode host"):
                    codex_code_mode_host_sha256(version)

    def test_select_rejects_negative_infrastructure_retries(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "cannot be negative"):
                select_model(
                    ROOT / "config/default.json",
                    Path(directory) / "config.json",
                    "terra56",
                    infrastructure_retries=-1,
                )

    def test_effort_validation_preserves_history_and_rejects_glm_xhigh(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "config.json"
            path.write_text(json.dumps(asdict(replace(self.config, effort="max"))))
            self.assertEqual(ExperimentConfig.load(path).effort, "max")
            for model, effort in (
                ("glm-5.3[1m]", "xhigh"),
                ("claude-opus-5", "typo"),
                ("claude-sonnet-5", "typo"),
            ):
                path.write_text(json.dumps(asdict(replace(self.config, model=model, effort=effort))))
                with self.assertRaisesRegex(ValueError, "effort must"):
                    ExperimentConfig.load(path)

    def test_missing_subscription_never_falls_back_to_key(self) -> None:
        with self.assertRaisesRegex(ValueError, "subscription token missing"):
            subscription_environment(self.config, {"ANTHROPIC_API_KEY": "test-api"})

    def test_direct_launch_rejects_keys_even_with_oauth(self) -> None:
        for competing in ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"):
            with self.subTest(competing=competing), patch.dict(os.environ, {
                competing: "test-secret", "CLAUDE_CODE_OAUTH_TOKEN": "test-oauth",
            }, clear=True):
                with self.assertRaisesRegex(ValueError, "forbidden"):
                    require_provider_auth(self.config.model, self.config.provider_base_url)

    def test_direct_launch_requires_subscription_token(self) -> None:
        with patch.dict(os.environ, {}, clear=True):
            with self.assertRaisesRegex(ValueError, "no API fallback"):
                require_provider_auth(self.config.model, self.config.provider_base_url)

    def test_glm_does_not_accept_a_leftover_subscription_token(self) -> None:
        model, endpoint = PROFILES["glm"]
        with patch.dict(
            os.environ,
            {"CLAUDE_CODE_OAUTH_TOKEN": "leftover-subscription-token"},
            clear=True,
        ):
            with self.assertRaisesRegex(ValueError, "provider credential missing"):
                require_provider_auth(model, endpoint)

    def test_glm_accepts_its_provider_token(self) -> None:
        model, endpoint = PROFILES["glm"]
        with patch.dict(
            os.environ, {"ANTHROPIC_AUTH_TOKEN": "test-glm-token"}, clear=True
        ):
            require_provider_auth(model, endpoint)

    def test_token_file_and_artifact_redaction(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            token = Path(directory) / "token"
            token.write_text("test-oauth-secret\n")
            env = subscription_environment(self.config, {"MOVE_INFERENCE_CLAUDE_TOKEN_FILE": str(token)})
            self.assertNotIn("MOVE_INFERENCE_CLAUDE_TOKEN_FILE", env)
            self.assertEqual(env["CLAUDE_CODE_OAUTH_TOKEN"], "test-oauth-secret")
            with patch.dict(os.environ, env, clear=True):
                self.assertEqual(redact({"nested": ["test-oauth-secret"]}), {"nested": ["[REDACTED]"]})
                redact_tree(Path(directory))
                self.assertNotIn("test-oauth-secret", token.read_text())


if __name__ == "__main__":
    unittest.main()
