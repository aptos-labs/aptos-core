"""The provider credential, and the one way this harness keeps it out of artifacts.

The evaluated agent holds its own credential -- the process it runs in needs it
-- so anything the agent influences can carry it: a response the SDK persists,
a comment in a source file that is copied and diffed, a compiler diagnostic
quoting that source back through the controller's stdout. Every artifact writer
that can receive agent-influenced bytes redacts through this module, so the set
of variables and the replacement are stated once.

This is best-effort by construction: it recognises the credential's exact
bytes, and an agent that splits or encodes the value defeats it. `sandbox/
README.md` records that limit and the design that would close it.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
from typing import Any

from . import kimi
from .artifacts import _walk


CREDENTIAL_VARIABLES = (
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
)
REPLACEMENT = "[REDACTED]"


def require_provider_auth(model: str, endpoint: str) -> None:
    """Fail closed before a real session can select paid API credentials."""
    if os.environ.get("ANTHROPIC_API_KEY"):
        raise ValueError("ANTHROPIC_API_KEY is forbidden for evaluation runs")
    if model == kimi.MODEL or endpoint == kimi.ENDPOINT:
        if ((model, endpoint) != kimi.PROFILE or os.environ.get("MOVE_INFERENCE_KIMI") != "1"
                or os.environ.get("CLAUDE_CODE_OAUTH_TOKEN") or os.environ.get("ANTHROPIC_AUTH_TOKEN")):
            raise ValueError("Kimi requires the isolated prod gateway")
        return
    if model.startswith("claude-") or endpoint == "https://api.anthropic.com":
        if endpoint != "https://api.anthropic.com":
            raise ValueError("Claude subscription requires the Anthropic endpoint")
        if os.environ.get("ANTHROPIC_AUTH_TOKEN"):
            raise ValueError("ANTHROPIC_AUTH_TOKEN is forbidden for Claude subscription runs")
        if not os.environ.get("CLAUDE_CODE_OAUTH_TOKEN"):
            raise ValueError("Claude subscription requires CLAUDE_CODE_OAUTH_TOKEN; no API fallback")
    elif not os.environ.get("ANTHROPIC_AUTH_TOKEN"):
        raise ValueError("provider credential missing")


def configured_credentials() -> list[str]:
    """Return the credential values present in this process's environment."""
    values = [
        value for value in (os.environ.get(name) for name in CREDENTIAL_VARIABLES) if value
    ]
    if auth_path := os.environ.get("MOVE_INFERENCE_CODEX_AUTH_FILE"):
        try:
            auth = json.loads(Path(auth_path).read_text(encoding="utf-8"))
        except (OSError, ValueError):
            auth = None

        def strings(value: Any) -> list[str]:
            if isinstance(value, str):
                return [value] if len(value) >= 20 else []
            if isinstance(value, dict):
                return [item for inner in value.values() for item in strings(inner)]
            if isinstance(value, list):
                return [item for inner in value for item in strings(inner)]
            return []

        values.extend(strings(auth))
    return list(dict.fromkeys(values))


def redact(value: Any) -> Any:
    """Replace the credential wherever it appears in a string, list or mapping."""
    secrets = configured_credentials()
    if not secrets:
        return value

    def walk(item: Any) -> Any:
        if isinstance(item, str):
            for secret in secrets:
                item = item.replace(secret, REPLACEMENT)
            return item
        if isinstance(item, dict):
            return {key: walk(inner) for key, inner in item.items()}
        if isinstance(item, list):
            return [walk(inner) for inner in item]
        return item

    return walk(value)


def redact_tree(root: Path) -> None:
    """Replace the credential wherever it landed in a written artifact tree.

    Swept once, after everything has been written: the writers cannot see a
    credential the agent placed in a file they merely copy or diff.
    """
    secrets = [secret.encode() for secret in configured_credentials()]
    if not secrets:
        return
    replacement = REPLACEMENT.encode()
    # Use the harness's explicit no-symlink traversal. Recursive glob behavior
    # changed across Python versions, and this loop writes every file it sees.
    for path in _walk(root):
        if path.is_symlink() or not path.is_file():
            continue
        data = path.read_bytes()
        if not any(secret in data for secret in secrets):
            continue
        for secret in secrets:
            data = data.replace(secret, replacement)
        path.write_bytes(data)
