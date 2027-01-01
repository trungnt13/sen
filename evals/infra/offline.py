"""Prepared Harbor Docker environments for local tasks (Linux, Docker Compose)."""

import asyncio
import hashlib
import json
import os
import shlex
import socket
import subprocess
import sys
import time
import tomllib
from importlib.metadata import distributions
from pathlib import Path

from harbor.environments.docker.docker import DockerEnvironment
from harbor.models.task.config import NetworkMode
from sources import prepare_sources

INFRA = Path(__file__).parent
STAMP = Path("results/prepared.json")
SIDECAR = "sen-eval-egress:locked"
REPAIR = "Run evals/harness/run --prepare"


def validate_profile(cfg, parser):
    """Allow tuning without opening other providers, role files or command hooks."""
    baseline = tomllib.loads(Path("fixed-medium.toml").read_text())
    features = cfg.get("features", {})
    policy = cfg.get("system1", {})
    keys = {"CODEX_API_KEY", "OPENAI_API_KEY"}
    if policy.get("enabled"):
        profile = policy.get("profiles", {}).get(policy.get("profile"), {})
        key = {"typesafe": "JEV_API_KEY", "openai": "SEN_EVAL_DECISIONS_KEY"}.get(
            profile.get("protocol")
        )
        keys.add(key)
        if not key or "endpoint" in profile or profile.get("api_key_env") != key:
            parser.error(
                "use the selector from sen-optimized.toml or openai-decisions.toml"
            )
    if (
        cfg.keys()
        - baseline.keys()
        - {"diagnostic_log_capture", "developer_instructions"}
        or not isinstance(cfg.get("developer_instructions", ""), str)
        or cfg.get("model_provider", "openai") != "openai"
        or cfg.get("cli_auth_credentials_store", "file") != "file"
        or cfg.get("web_search") != "disabled"
        or features.get("apps") is not False
        or features.get("memories", False)
        or any(isinstance(v, dict) for v in cfg.get("agents", {}).values())
        or not keys.issubset(cfg.get("shell_environment_policy", {}).get("exclude", []))
        or cfg.get("shell_environment_policy", {}).keys() - {"exclude"}
    ):
        parser.error(
            "keep the isolation settings from the corresponding harness profile"
        )


def identity():
    files = [
        Path("tasks.toml"),
        Path("sources.sha256"),
        INFRA / "requirements.txt",
        INFRA / ".python-version",
    ]
    files.extend(sorted(p for p in Path("tasks").rglob("*") if p.is_file()))
    checksum = hashlib.sha256()
    for path in files:
        checksum.update(
            str(path.relative_to(INFRA) if path.is_absolute() else path).encode()
        )
        with path.open("rb") as f:
            checksum.update(hashlib.file_digest(f, "sha256").digest())
    return {
        "inputs": checksum.hexdigest(),
        "python": sys.version,
        "packages": sorted(f"{d.name}=={d.version}" for d in distributions()),
    }


def prepared(names, build):
    start = time.monotonic()
    if build:
        STAMP.parent.mkdir(exist_ok=True)
        STAMP.unlink(missing_ok=True)
        subprocess.run(["sha256sum", "--strict", "-c", "sources.sha256"], check=True)
    elif not STAMP.exists():
        raise SystemExit(REPAIR)
    images = {}
    for name in names:
        root = Path("tasks") / name
        config = tomllib.loads((root / "task.toml").read_text())
        if build:
            prepare_sources(root, config.get("metadata", {}))
        if config["verifier"]["environment_mode"] != "separate":
            raise SystemExit("Local tasks require separate verification")
        for phase, env in (
            ("environment", config["environment"]),
            ("tests", config["verifier"]["environment"]),
        ):
            if env.get("network_mode") != "no-network":
                raise SystemExit(f"Unsafe baseline: {name}/{phase}")
            tag = f"sen-eval-{name}:{phase}"
            if (
                env.get("docker_image") != tag
                or (root / phase / "docker-compose.yaml").exists()
            ):
                raise SystemExit(
                    f"Unexpected image or Compose override: {name}/{phase}"
                )
            images[tag] = root / phase
    images[SIDECAR] = DockerEnvironment._EGRESS_CONTROL_SIDECAR_CONTEXT_PATH
    stamp = identity()
    if build:
        for tag, context in images.items():
            subprocess.run(["docker", "build", "-t", tag, context], check=True)
    inspected = subprocess.run(
        ["docker", "image", "inspect", *images], capture_output=True, check=False
    )
    if inspected.returncode:
        raise SystemExit(f"Missing Docker images. {REPAIR}")
    info = json.loads(inspected.stdout)
    stamp["images"] = {tag: item["Id"] for tag, item in zip(images, info, strict=True)}
    if build:
        STAMP.write_text(json.dumps(stamp, indent=2))
        print(
            f"Prepared {len(images)} images in {time.monotonic() - start:.1f}s; summed size {sum(i['Size'] for i in info) / 1e9:.2f} GB before layer sharing"
        )
    elif stamp != json.loads(STAMP.read_text()):
        raise SystemExit(f"Stale inputs, runtime or images. {REPAIR}")
    return stamp


class OfflineDocker(DockerEnvironment):
    """Use Docker none except during inference. Never let Compose fetch or build."""

    def __init__(self, *, network_policy, phase_network_policies, image_ids, **kwargs):
        if network_policy.network_mode != NetworkMode.NO_NETWORK:
            raise ValueError("Expected offline baseline")
        self.live = any(
            p.network_mode != NetworkMode.NO_NETWORK for p in phase_network_policies
        )
        self.role = kwargs["environment_dir"].name
        self.images = image_ids
        # Only the isolated verifier may bind its output directory. This also
        # preserves partial logs if Harbor cancels grading.
        kwargs["auto_mounting"] = self.role == "tests"
        if self.live and self.role != "environment":
            raise ValueError("Verifier cannot use network")
        super().__init__(
            network_policy=network_policy,
            phase_network_policies=phase_network_policies,
            **kwargs,
        )
        self.policy_file = self.trial_paths.trial_dir / f"{self.role}-network.jsonl"
        self.override = self.trial_paths.trial_dir / f"{self.role}-compose.json"
        main = {"pull_policy": "never", "cap_drop": ["NET_RAW", "NET_ADMIN"]}
        if not self.live:
            main["network_mode"] = "none"
        else:
            main["tmpfs"] = ["/tmp/sen/home:mode=0700"]
        self.override.write_text(json.dumps({"services": {"main": main}}))

    def _requires_egress_control(self, **kwargs):
        return self.live

    @property
    def capabilities(self):
        return super().capabilities.model_copy(update={"disable_internet": True})

    @classmethod
    def _egress_control_kernel_support(cls):
        # Harbor's default probe may pull Alpine. The sidecar healthcheck and
        # actual nft transaction below are mandatory instead.
        return True

    async def _ensure_egress_control_sidecar_image_built(self):
        self._env_vars.egress_control_sidecar_image_name = SIDECAR

    @property
    def _docker_compose_paths(self):
        return [*super()._docker_compose_paths, self.override]

    async def _run_docker_compose_command(self, command, *args, **kwargs):
        if command[0] == "build":
            raise RuntimeError(REPAIR)
        if command[0] == "up":
            command = ["up", "--no-build", "--pull", "never", *command[1:]]
        return await super()._run_docker_compose_command(command, *args, **kwargs)

    async def upload_dir(self, source_dir, target_dir):
        if self.role == "tests":
            # Verifiers may test as nobody. Harbor's staged copy has private directories under the
            # runner's umask, and keeps files that the agent left private.
            for root, _, files in os.walk(source_dir):
                os.chmod(root, 0o755)
                for path in (Path(root) / name for name in files):
                    if not path.is_symlink():
                        # Give everyone the owner's read and execute bits.
                        mode = path.stat().st_mode
                        path.chmod(mode | (mode & 0o500) >> 3 | (mode & 0o500) >> 6)
        await super().upload_dir(source_dir, target_dir)

    async def start(self, force_build):
        if force_build or not self.task_env_config.docker_image:
            raise ValueError(REPAIR)
        await super().start(False)
        services = {"main": self.task_env_config.docker_image}
        if self.live:
            services[self._EGRESS_CONTROL_SERVICE_NAME] = SIDECAR
        for service, tag in services.items():
            container = await self._run_docker_compose_command(["ps", "-q", service])
            image = await asyncio.to_thread(
                subprocess.check_output,
                ["docker", "inspect", "-f", "{{.Image}}", container.stdout.strip()],
                text=True,
            )
            if image.strip() != self.images[tag]:
                raise RuntimeError(f"Image changed: {tag}. {REPAIR}")
        if self.live:
            await self.restrict(())
        else:
            await self.probe(())

    async def run_sen(self, command, agent, receive):
        # Send only the credentials required by this attempt, over stdin.
        policy = self.network_policy
        hosts = set()
        if "CODEX_API_KEY" in agent.env or "SEN_EVAL_DECISIONS_KEY" in agent.env:
            hosts.add("api.openai.com")
        if "JEV_API_KEY" in agent.env:
            hosts.add("api.typesafe.ai")
        lines = []
        script = "set -e; unset CODEX_API_KEY OPENAI_API_KEY JEV_API_KEY SEN_EVAL_DECISIONS_KEY; "
        if agent.login:
            hosts.add("chatgpt.com")
            lines.append(json.dumps(agent.login))
            script += (
                "trap 'rm -f /tmp/sen/home/auth.json' EXIT; "
                # Keep the private umask off the agent: the verifier's unprivileged user must read its new files.
                "( umask 077; IFS= read -r login; printf '%s' \"$login\" > /tmp/sen/home/auth.json ); "
            )
        if (
            policy.network_mode != NetworkMode.ALLOWLIST
            or set(policy.allowed_hosts) != hosts
        ):
            raise RuntimeError("Model endpoint isolation is not active")
        for name, value in agent.env.items():
            lines.append(value)
            script += f"IFS= read -r {name}; export {name}; "
        script += f"( {command} )"
        return await self._run_docker_compose_command(
            ["exec", "-T", "main", "bash", "-c", script],
            on_output=receive,
            stdin_data=("\n".join(lines) + "\n").encode(),
            check=False,
        )

    async def probe(self, hosts):
        script = """
import socket, ssl, sys
hosts = sys.argv[1:]
if not hosts and len(socket.if_nameindex()) != 1:
    raise SystemExit('non-loopback interface')
for ip in ('1.1.1.1','8.8.8.8'):
    with socket.socket() as s:
        s.settimeout(1)
        if s.connect_ex((ip,443)) == 0:
            raise SystemExit('external route open')
for host in hosts:
    with socket.create_connection((host,443),5) as s:
        ssl.create_default_context().wrap_socket(s,server_hostname=host).close()
"""
        result = await self.exec(shlex.join(["python3", "-I", "-c", script, *hosts]))
        with self.policy_file.open("a") as out:
            print(
                json.dumps(
                    {"phase": self.role, "https": hosts, "probe": result.return_code}
                ),
                file=out,
            )
        if result.return_code:
            raise RuntimeError(f"Network check failed: {result.stdout[:300]}")

    async def restrict(self, hosts):
        # Harbor filters hostnames, but allows DNS and ICMP. Gate packets before
        # DNS DNAT and Harbor's transparent proxy. Only the sidecar has NET_ADMIN.
        service = self._EGRESS_CONTROL_SERVICE_NAME
        command = ["exec", "-T", service]
        allow = ""
        for host in hosts:
            ip = await asyncio.to_thread(socket.gethostbyname, host)
            allow += f"ip daddr {ip} tcp dport 443 accept\n"
            entry = shlex.quote(f"{ip} {host}")
            await self._run_docker_compose_command(
                [*command, "sh", "-c", f"echo {entry} >> /etc/hosts"]
            )
        rules = f"""
add table inet sen
flush table inet sen
table inet sen {{
  chain gate {{
    type filter hook output priority raw; policy drop;
    ip daddr 127.0.0.11 drop
    oifname "lo" accept
    ip6 daddr ::1 accept
    {allow}
  }}
}}
"""
        await self._run_docker_compose_command(
            [*command, "nft", "-f", "-"], stdin_data=rules.encode()
        )
        with self.policy_file.open("a") as out:
            print(json.dumps({"gate": rules}), file=out)

    async def _apply_network_policy(self, network_policy):
        if network_policy.network_mode == NetworkMode.NO_NETWORK:
            await self.restrict(())
            await super()._apply_network_policy(network_policy)
            return
        hosts = network_policy.allowed_hosts
        if (
            not self.live
            or network_policy.network_mode != NetworkMode.ALLOWLIST
            or not hosts
            or not set(hosts) <= {"chatgpt.com", "api.openai.com", "api.typesafe.ai"}
        ):
            raise ValueError("Unexpected model endpoint or network policy")
        try:
            await super()._apply_network_policy(network_policy)
            await self.restrict(hosts)
            await self.probe(hosts)
        except (Exception, asyncio.CancelledError):
            # Harbor restores baseline only after entry into the agent phase succeeds.
            await self.restrict(())
            raise
