"""Access-only Codex login for isolated harness attempts."""

import base64
import json
import os
import time
import tomllib
from pathlib import Path

import toml


def codex_login(timeout):
    home = Path(os.getenv("CODEX_HOME") or Path.home() / ".codex")
    try:
        record = json.loads((home / "auth.json").read_bytes())
        tokens = record["tokens"]
        token = tokens["access_token"]
        account = tokens["account_id"]
        # Check expiry locally. The inference service authenticates the token.
        _, payload, _ = token.split(".")
        expires = json.loads(base64.urlsafe_b64decode(payload + "=="))["exp"]
        if (
            record.get("auth_mode", "chatgpt") != "chatgpt"
            or not isinstance(account, str)
            or not account
            or not isinstance(record.get("last_refresh"), str)
            or type(expires) is not int
        ):
            raise ValueError
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        raise ValueError(
            "A current Codex ChatGPT login in CODEX_HOME/auth.json is required"
        ) from None

    if expires <= time.time() + timeout:
        raise ValueError(
            "Codex login expires before the attempt can finish. Sign in again."
        )

    # Match AuthDotJson::from_external_access_token. Derive claims from the
    # access JWT, not the original ID token. Never export the refresh token.
    return {
        "auth_mode": "chatgptAuthTokens",
        "tokens": {
            "id_token": token,
            "access_token": token,
            "refresh_token": "",
            "account_id": account,
        },
        "last_refresh": record["last_refresh"],
    }, expires


def decision_config(cfg):
    # OPENAI_API_KEY activates automatic API fallback for ChatGPT inference.
    # Give only the selector a key, under a name the billing client ignores.
    policy = cfg["system1"]
    profiles = policy.setdefault("profiles", {})
    profile = profiles.setdefault(
        policy["profile"], {"protocol": "openai", "model": "gpt-6-luna"}
    )
    profile["api_key_env"] = "SEN_EVAL_DECISIONS_KEY"
    cfg["shell_environment_policy"]["exclude"].append("SEN_EVAL_DECISIONS_KEY")
    text = toml.dumps(cfg)
    if tomllib.loads(text) != cfg:
        raise ValueError("Cannot preserve OAuth System1 configuration")
    return text.encode()
