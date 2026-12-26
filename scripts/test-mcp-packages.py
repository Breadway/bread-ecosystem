"""Smoke-test staged executables in a fresh HOME without invoking any tools."""

import json
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib

stage = Path(sys.argv[1]).resolve()
request = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "bakery-test", "version": "1"},
    },
}
with tempfile.TemporaryDirectory() as home:
    prefix = Path(home) / ".local"
    (prefix / "bin").mkdir(parents=True)
    env = dict(
        HOME=home,
        PATH=os.environ["PATH"],
        FORGEJO_TOKEN="fixture",
        FORGEJO_URL="https://example.invalid",
        BREADBOARD_SERVER="https://example.invalid",
        BREADBOARD_TOKEN="fixture",
        UV_CACHE_DIR=os.environ.get("UV_CACHE_DIR", str(Path.home() / ".cache/uv")),
    )
    for pkg in sorted(stage.iterdir()):
        name = pkg.name
        metadata = tomllib.loads((pkg / "bakery.toml").read_text())
        assert metadata["name"] == name and metadata["binaries"] == [name]
        payload = (pkg / f"{name}-x86_64").read_bytes()
        assert (
            hashlib.sha256(payload).hexdigest()
            == (pkg / f"{name}-x86_64.sha256").read_text().strip()
        )
        exe = prefix / "bin" / name
        exe.write_bytes(payload)
        exe.chmod(0o755)
        if "data_archive" in metadata:
            with tarfile.open(pkg / metadata["data_archive"]) as archive:
                archive.extractall(prefix / "share" / name, filter="data")
        result = subprocess.run(
            [exe],
            cwd=home,
            env=env,
            input=json.dumps(request) + "\n",
            text=True,
            capture_output=True,
            timeout=300,
        )
        if name in ("mcp-agent", "klipper-mcp"):
            assert result.returncode and "TOKEN" in result.stderr, result.stderr
        elif name == "nextcloud-mcp":
            assert result.returncode and "NEXTCLOUD_HOST" in result.stderr, result.stderr
        else:
            assert result.returncode == 0 and result.stdout, result.stderr[-1000:]
            assert (
                "tools"
                in json.loads(result.stdout.splitlines()[0])["result"]["capabilities"]
            )
        print("PASS", name, flush=True)
