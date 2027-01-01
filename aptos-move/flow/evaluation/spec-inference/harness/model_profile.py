"""Select a model before scheduling, and launch with its matching credentials."""

from __future__ import annotations

import argparse
from dataclasses import asdict, replace
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess

from . import kimi
from .config import ExperimentConfig
from .artifacts import sha256_file


PROFILES = {
    "kimi": kimi.PROFILE,
    "glm": ("glm-5.3[1m]", "https://api.z.ai/api/anthropic"),
    "opus": ("claude-opus-5", "https://api.anthropic.com"),
    "sonnet": ("claude-sonnet-5", "https://api.anthropic.com"),
    "sol56": ("gpt-5.6-sol", "https://chatgpt.com/backend-api"),
    "sol61": ("gpt-6.1-sol", "https://chatgpt.com/backend-api"),
    "terra56": ("gpt-5.6-terra", "https://chatgpt.com/backend-api"),
}
SUBSCRIPTION_PROFILES = {PROFILES["opus"], PROFILES["sonnet"]}
#: The Codex CLI release each Codex profile runs with. A model released after a
#: pinned CLI needs a release which knows it; the others keep the release their
#: rounds used.
CODEX_CLI_VERSIONS = {"sol56": "0.153.2", "sol61": "0.160.1", "terra56": "0.153.2"}
CODEX_PROFILES = {PROFILES[name] for name in CODEX_CLI_VERSIONS}
#: The code-mode host published with each pinned CLI release, by machine: the
#: `codex-code-mode-host-<machine>-unknown-linux-musl` asset of `rust-v<version>`.
CODEX_CODE_MODE_HOST_SHA256 = {
    "0.153.2": {
        "aarch64": "bb157e504d1d192fdff345d8d67edc3cb44507e92cf6e8435e1f930661b7286c",
        "x86_64": "f9dc99ef253919b4b48b53a346b1ebec76589eb854a1ab1a64afb4ff51cfbb61",
    },
    "0.160.1": {
        "aarch64": "fbccde22982e3e679678e203a9c18eee8342fb04b096063d05159f1f80df4fd8",
        "x86_64": "b33e8a5283f3c65c2a0aca6d43a59cfe850f624d8fa16992e3cad4fcc27c14e1",
    },
}
ROOT = Path(__file__).resolve().parent.parent


def codex_code_mode_host_sha256(cli_version: str) -> str:
    """The pinned code-mode host digest of a CLI release for this machine."""
    machine = platform.machine()
    if machine not in CODEX_CODE_MODE_HOST_SHA256[cli_version]:
        raise ValueError(f"no pinned Codex code-mode host for machine `{machine}`")
    return CODEX_CODE_MODE_HOST_SHA256[cli_version][machine]


def select_model(
    base: Path,
    output: Path,
    model: str,
    source_commit: str | None = None,
    infrastructure_retries: int | None = None,
) -> None:
    if infrastructure_retries is not None and infrastructure_retries < 0:
        raise ValueError("infrastructure retries cannot be negative")
    base_config = ExperimentConfig.load(base)
    cli_version = CODEX_CLI_VERSIONS.get(model)
    codex_profile = cli_version is not None
    config = replace(
        base_config,
        model=PROFILES[model][0],
        claude_code_version=kimi.CLI if model in ("kimi", "opus") else base_config.claude_code_version,
        claude_agent_sdk_version=kimi.SDK if model in ("kimi", "opus") else base_config.claude_agent_sdk_version,
        provider_base_url=PROFILES[model][1],
        effort=(
            "xhigh" if model in ("opus", "sonnet") else
            "high" if codex_profile or model == "kimi" else "max"
        ),
        agent_runtime="codex" if codex_profile else "claude",
        codex_cli_version=cli_version,
        codex_code_mode_host_sha256=(
            codex_code_mode_host_sha256(cli_version) if codex_profile else None
        ),
        source_commit=source_commit or base_config.source_commit,
        infrastructure_retries=(
            infrastructure_retries
            if infrastructure_retries is not None
            else base_config.infrastructure_retries
        ),
        allowed_builtin_tools=(
            ["shell", "apply_patch"]
            if codex_profile
            else base_config.allowed_builtin_tools
        ),
        denied_builtin_tools=(
            ["web_search", "agents"]
            if codex_profile
            else base_config.denied_builtin_tools
        ),
    )
    output.parent.mkdir(parents=True, exist_ok=True)
    # A scheduled configuration is immutable; never overwrite an existing one.
    with output.open("x", encoding="utf-8") as stream:
        stream.write(json.dumps(asdict(config), indent=2) + "\n")


def subscription_environment(config: ExperimentConfig, environment: dict[str, str]) -> dict[str, str]:
    env = dict(environment)
    token = env.get("CLAUDE_CODE_OAUTH_TOKEN", "")
    if not token and (token_file := env.get("MOVE_INFERENCE_CLAUDE_TOKEN_FILE")):
        token = Path(token_file).read_text(encoding="utf-8").strip()
    if not token:
        raise ValueError(
            "subscription token missing: run `claude setup-token` locally and set "
            "CLAUDE_CODE_OAUTH_TOKEN or MOVE_INFERENCE_CLAUDE_TOKEN_FILE"
        )
    # API keys and alternate providers take precedence over subscription OAuth.
    for name in list(env):
        if name.startswith(("ANTHROPIC_", "CLAUDE_CODE_USE_")) or name in (
            "ZAI_API_KEY", "GLM_TOKEN", "GML_TOKEN", "MOONSHOT_API_KEY",
            "CLAUDE_CODE_SUBAGENT_MODEL", "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            "MOVE_INFERENCE_CLAUDE_TOKEN_FILE",
        ):
            env.pop(name)
    env.update({
        "CLAUDE_CODE_OAUTH_TOKEN": token,
        "ANTHROPIC_BASE_URL": config.provider_base_url,
        "ANTHROPIC_MODEL": config.model,
        "CLAUDE_CODE_EFFORT_LEVEL": config.effort,
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "ENABLE_TOOL_SEARCH": "false",
    })
    return env


def launch(config_path: Path, command: list[str]) -> None:
    config = ExperimentConfig.load(config_path)
    pair = (config.model, config.provider_base_url)
    if config.agent_runtime == "codex":
        if pair not in CODEX_PROFILES:
            raise ValueError("no Codex credential profile for this model/endpoint pair")
        executable = os.environ.get("MOVE_INFERENCE_CODEX_EXECUTABLE") or shutil.which("codex")
        if not executable:
            raise ValueError("Codex executable not found")
        version_output = subprocess.run(
            [executable, "--version"], capture_output=True, text=True, timeout=15,
            check=True,
        ).stdout.strip()
        version = version_output.removeprefix("codex-cli ")
        if version != config.codex_cli_version:
            raise ValueError(
                f"expected Codex CLI {config.codex_cli_version}, found {version_output}"
            )
        code_mode_host = Path(
            os.environ.get(
                "MOVE_INFERENCE_CODE_MODE_HOST",
                str(Path(executable).resolve().with_name("codex-code-mode-host")),
            )
        ).resolve()
        if not code_mode_host.is_file():
            raise ValueError(f"Codex code-mode host not found: {code_mode_host}")
        host_sha256 = sha256_file(code_mode_host)
        if host_sha256 != config.codex_code_mode_host_sha256:
            raise ValueError(
                "Codex code-mode host digest mismatch: "
                f"expected {config.codex_code_mode_host_sha256}, found {host_sha256}"
            )
        auth_file = Path(
            os.environ.get("MOVE_INFERENCE_CODEX_AUTH_FILE", Path.home() / ".codex/auth.json")
        ).resolve()
        if not auth_file.is_file():
            raise ValueError(
                "Codex authentication missing: run `codex login` or set "
                "MOVE_INFERENCE_CODEX_AUTH_FILE"
            )
        env = dict(os.environ)
        env["MOVE_INFERENCE_CODEX_EXECUTABLE"] = str(Path(executable).resolve())
        env["MOVE_INFERENCE_CODEX_AUTH_FILE"] = str(auth_file)
        env["MOVE_INFERENCE_CODE_MODE_HOST"] = str(code_mode_host)
        if command == ["--preflight"]:
            print(
                f"Codex authentication resolved; Codex CLI {version}; "
                f"code-mode host {host_sha256[:16]}; model {config.model}"
            )
            return
        os.execvpe(command[0], command, env)
    if pair == PROFILES["glm"]:
        env = dict(os.environ)
        env.pop("CLAUDE_CODE_OAUTH_TOKEN", None)
        env["MOVE_INFERENCE_CLAUDE_VERSION"] = config.claude_code_version
        wrapper = str(ROOT / "sandbox/with-glm-env.sh")
        os.execve(wrapper, [wrapper, *command], env)
    if pair == kimi.PROFILE:
        if (config.claude_code_version, config.claude_agent_sdk_version) != (kimi.CLI, kimi.SDK):
            raise ValueError("Kimi requires pinned Claude Code and SDK")
        kimi.token()
        env = dict(os.environ)
        for key in ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"):
            env.pop(key, None)
        env["ANTHROPIC_BASE_URL"] = kimi.ENDPOINT
        env["MOVE_INFERENCE_KIMI"] = "1"
        # A native binary only. The host launcher reads unrelated user settings.
        env["MOVE_INFERENCE_CLAUDE_EXECUTABLE"] = str(
            env.get("MOVE_INFERENCE_CLAUDE_EXECUTABLE") or Path(env.get("TOOLS", "/home/wrw/work/tools")) / "claude-native/claude"
        )
    elif pair not in SUBSCRIPTION_PROFILES:
        raise ValueError("no credential profile for this model/endpoint pair")
    else:
        env = subscription_environment(config, dict(os.environ))
    versioned = Path.home() / ".local/share/claude/versions" / config.claude_code_version
    executable = env.get("MOVE_INFERENCE_CLAUDE_EXECUTABLE") or (
        str(versioned) if versioned.is_file() else shutil.which("claude")
    )
    if not executable:
        raise ValueError("Claude Code executable not found")
    version = subprocess.run(
        [executable, "--version"], capture_output=True, text=True, timeout=15,
        check=True, env=env,
    ).stdout.split()[0]
    if version != config.claude_code_version:
        raise ValueError(f"expected Claude Code {config.claude_code_version}, found {version}")
    env["CLAUDE_CODE_EXECUTABLE"] = executable
    if command == ["--preflight"]:
        print(f"provider authentication resolved; Claude Code {version}; model {config.model}")
        return
    os.execvpe(command[0], command, env)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    select = sub.add_parser("select")
    select.add_argument("--model", choices=PROFILES, required=True)
    select.add_argument("--config", type=Path, required=True)
    select.add_argument("--output", type=Path, required=True)
    select.add_argument("--source-commit")
    select.add_argument("--infrastructure-retries", type=int)
    run = sub.add_parser("exec")
    run.add_argument("--config", type=Path, required=True)
    run.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    try:
        if args.action == "select":
            select_model(
                args.config,
                args.output,
                args.model,
                source_commit=args.source_commit,
                infrastructure_retries=args.infrastructure_retries,
            )
        else:
            command = args.command[1:] if args.command[:1] == ["--"] else args.command
            if not command:
                parser.error("exec requires a command after --")
            launch(args.config, command)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"model profile: {error}\n")


if __name__ == "__main__":
    main()
