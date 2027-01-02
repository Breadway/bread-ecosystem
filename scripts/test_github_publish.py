#!/usr/bin/env python3
"""Tests for github_publish.py."""
from __future__ import annotations

import base64
import importlib.util
import io
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "github_publish.py"
spec = importlib.util.spec_from_file_location("github_publish", SCRIPT)
publisher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publisher)


class PublisherTests(unittest.TestCase):
    def test_repo_files_override_existing_assets_from_tag(self):
        old_gh_get = publisher.gh_get
        seen = []

        def fake_gh_get(path, token):
            seen.append((path, token))
            return {"content": base64.b64encode(path.encode()).decode()}

        publisher.gh_get = fake_gh_get
        try:
            with tempfile.TemporaryDirectory() as tmp:
                stage = Path(tmp)
                (stage / "bakery.toml").write_text("from-asset")
                (stage / "LICENSE").write_text("from-asset")
                publisher.fetch_repo_files(
                    "Breadway/bread-ecosystem",
                    "v0.8.3",
                    stage,
                    {
                        "bakery.toml": "bread-auth/bakery.toml",
                        "LICENSE": "bread-auth/LICENSE",
                    },
                    "token",
                )
                self.assertEqual(
                    (stage / "bakery.toml").read_text(),
                    "/repos/Breadway/bread-ecosystem/contents/bread-auth/bakery.toml?ref=v0.8.3",
                )
                self.assertEqual(
                    (stage / "LICENSE").read_text(),
                    "/repos/Breadway/bread-ecosystem/contents/bread-auth/LICENSE?ref=v0.8.3",
                )
        finally:
            publisher.gh_get = old_gh_get
        self.assertEqual(len(seen), 2)

    def test_release_tags_are_per_package_for_beta_and_dev(self):
        self.assertEqual(
            publisher.release_tag_for("breadpad", "dev", "0.8.0-dev.20260102030405+abc1234"),
            "breadpad-dev-0.8.0-dev.20260102030405+abc1234",
        )
        self.assertEqual(
            publisher.release_tag_for("breadpad", "beta", "0.8.0-rc.1"),
            "breadpad-beta-0.8.0-rc.1",
        )
        self.assertEqual(publisher.release_tag_for("breadpad", "stable", "0.8.0"), "v0.8.0")

    def test_dev_version_uses_latest_stable_tag_and_run_timestamp(self):
        original = publisher.gh_get
        publisher.gh_get = lambda path: [
            {"name": "v0.8.2"},
            {"name": "v0.9.0-rc.1"},
            {"name": "something-else"},
        ]
        try:
            version = publisher.dev_version(
                "Breadway/demo", "abcdef1234567890", "2026-01-02T03:04:05Z"
            )
        finally:
            publisher.gh_get = original
        self.assertEqual(version, "0.8.3-dev.20260102030405+abcdef1")

    def test_group_version_requires_matching_product_dirs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for product in ("breadboard-cli", "breadboard-desktop"):
                (root / product / "1.2.3-dev.1").mkdir(parents=True)
            entry = {"products": ["breadboard-cli", "breadboard-desktop"]}
            self.assertEqual(publisher.group_version(entry, root), "1.2.3-dev.1")
            (root / "breadboard-desktop" / "9.9.9").mkdir()
            with self.assertRaisesRegex(ValueError, "exactly one version dir"):
                publisher.group_version(entry, root)

    def test_publish_dl_payload_omits_binary_signatures(self):
        old_run = publisher.run
        old_dry = publisher.DRY_RUN
        old_hmac = os.environ.get("DL_SYNC_HMAC_KEY")
        old_key = os.environ.get("MINISIGN_SEC_KEY")
        seen = {}

        def fake_run(cmd, **kwargs):
            stage = Path(cmd[cmd.index("--stage-dir") + 1])
            seen["files"] = sorted(path.name for path in stage.iterdir())
            seen["track"] = cmd[cmd.index("--track") + 1]
            return subprocess.CompletedProcess(cmd, 0, "", "")

        publisher.DRY_RUN = False
        publisher.run = fake_run
        os.environ["DL_SYNC_HMAC_KEY"] = "test-hmac"
        os.environ["MINISIGN_SEC_KEY"] = "test-key"
        try:
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "bakery.toml").write_text('name = "demo"\n')
                (root / "demo-x86_64").write_bytes(b"bin")
                (root / "demo-x86_64.minisig").write_text("sig")
                publisher.publish_dl("demo", "1.2.3-rc.1", "beta", root)
        finally:
            publisher.run = old_run
            publisher.DRY_RUN = old_dry
            if old_hmac is None:
                os.environ.pop("DL_SYNC_HMAC_KEY", None)
            else:
                os.environ["DL_SYNC_HMAC_KEY"] = old_hmac
            if old_key is None:
                os.environ.pop("MINISIGN_SEC_KEY", None)
            else:
                os.environ["MINISIGN_SEC_KEY"] = old_key
        self.assertEqual(seen["files"], ["bakery.toml", "demo-x86_64"])
        self.assertEqual(seen["track"], "beta")

    def test_dev_publish_targets_per_package_github_release_and_dl(self):
        old = (
            publisher.sign_binaries,
            publisher.publish_github_release,
            publisher.publish_dl,
        )
        releases = []
        dl_calls = []
        publisher.sign_binaries = lambda entry, files_dir: None
        publisher.publish_github_release = lambda repo, tag, title, files, **kw: releases.append(
            (repo, tag, title, kw)
        )
        publisher.publish_dl = lambda pkg, version, track, files: dl_calls.append(
            (pkg, version, track)
        )
        try:
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "bakery.toml").write_text('name = "demo"\n')
                (root / "demo-x86_64").write_bytes(b"bin")
                entry = {"repo": "Breadway/demo", "pkg": "demo", "track": "dev"}
                publisher.publish_package(
                    entry,
                    "demo",
                    "1.2.3-dev.20260102030405+abc1234",
                    root,
                    commit="a" * 40,
                    run_id=77,
                )
        finally:
            (
                publisher.sign_binaries,
                publisher.publish_github_release,
                publisher.publish_dl,
            ) = old
        self.assertEqual(len(releases), 1)
        self.assertEqual(
            releases[0][:3],
            (
                "Breadway/demo",
                "demo-dev-1.2.3-dev.20260102030405+abc1234",
                "demo 1.2.3-dev.20260102030405+abc1234 (dev)",
            ),
        )
        self.assertTrue(releases[0][3]["prerelease"])
        self.assertEqual(releases[0][3]["commit"], "a" * 40)
        self.assertEqual(
            dl_calls, [("demo", "1.2.3-dev.20260102030405+abc1234", "dev")]
        )

    def test_stable_promotion_false_skips_gate(self):
        old = (publisher.promotion_gate, publisher.publish_dl, publisher.upload_release_asset)
        calls = []
        publisher.promotion_gate = lambda *args: calls.append("gate")
        publisher.publish_dl = lambda *args: calls.append("dl")
        publisher.upload_release_asset = lambda *args: calls.append("upload")
        try:
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "bakery.toml").write_text('name = "demo"\n')
                (root / "demo-x86_64").write_bytes(b"bin")
                entry = {
                    "repo": "Breadway/demo",
                    "pkg": "demo",
                    "promotion": False,
                    "track": "stable",
                }
                publisher.publish_package(entry, "demo", "1.2.3", root, commit="b" * 40)
        finally:
            (
                publisher.promotion_gate,
                publisher.publish_dl,
                publisher.upload_release_asset,
            ) = old
        self.assertEqual(calls, ["dl"])

    def test_upload_symbol_uses_sharded_release_tag(self):
        old_ensure = publisher.ensure_release
        old_upload = publisher.upload_release_asset
        old_dry = publisher.DRY_RUN
        captured = []
        publisher.ensure_release = lambda repo, tag, **kw: captured.append(
            (repo, tag, kw)
        ) or {"tag_name": tag, "assets": []}
        publisher.upload_release_asset = lambda repo, release, path: captured.append(
            (repo, release["tag_name"], path.name)
        )
        publisher.DRY_RUN = False
        try:
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "abcdef1234.debug"
                path.write_bytes(b"debug")
                publisher.upload_symbol(path)
        finally:
            publisher.ensure_release = old_ensure
            publisher.upload_release_asset = old_upload
            publisher.DRY_RUN = old_dry
        self.assertEqual(captured[0][0], "Breadway/breadbug-symbols")
        self.assertEqual(captured[0][1], "symbols-ab")
        self.assertEqual(captured[1], ("Breadway/breadbug-symbols", "symbols-ab", "abcdef1234.debug"))

    def test_failed_entry_exits_nonzero_and_saves_state(self):
        old = (
            publisher.CONFIG_PATH,
            publisher.STATE_PATH,
            publisher.TOKEN,
            publisher.process_dev_beta,
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = root / "config.json"
            state = root / "state.json"
            config.write_text(
                json.dumps(
                    {
                        "entries": [
                            {"repo": "Breadway/demo", "pkg": "demo", "track": "dev"}
                        ]
                    }
                ),
                encoding="utf-8",
            )

            def boom(*args):
                raise RuntimeError("publish failed")

            publisher.CONFIG_PATH = config
            publisher.STATE_PATH = state
            publisher.TOKEN = "test-token"
            publisher.process_dev_beta = boom
            try:
                code = publisher.main()
            finally:
                (
                    publisher.CONFIG_PATH,
                    publisher.STATE_PATH,
                    publisher.TOKEN,
                    publisher.process_dev_beta,
                ) = old
            self.assertEqual(code, 1)
            self.assertTrue(state.exists())

    def test_config_has_expected_entries(self):
        config = json.loads((ROOT / "scripts" / "publish-config.json").read_text())
        entries = config["entries"]
        self.assertEqual(len(entries), 87)
        tracks = {entry["track"] for entry in entries}
        self.assertEqual(tracks, {"stable", "beta", "dev"})
        for entry in entries:
            self.assertIn("repo", entry)
            self.assertIn("track", entry)
            self.assertTrue(entry.get("pkg") or entry.get("products"))

    def test_safe_version_rejects_path_characters(self):
        publisher.safe_version("1.2.3-rc.1")
        for bad in ("../x", "a/b", "1.2.3;rm", ""):
            with self.assertRaises(ValueError):
                publisher.safe_version(bad)

    def test_publish_dl_encodes_plus_in_version_query(self):
        requests = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                pass

            def _send(self, body: bytes):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):  # noqa: N802
                self._send(b'{"packages": {}}')

            def do_POST(self):  # noqa: N802
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length)
                with tarfile.open(fileobj=io.BytesIO(body), mode="r:gz") as archive:
                    names = archive.getnames()
                requests.append(
                    (self.path, self.headers.get("X-Breadway-Signature"), names)
                )
                self._send(b'{"status": "PASS"}')

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                scripts = root / "scripts"
                scripts.mkdir()
                shutil.copy2(ROOT / "scripts" / "publish-dl.sh", scripts / "publish-dl.sh")
                gen = scripts / "gen-index.sh"
                gen.write_text(
                    "#!/usr/bin/env bash\n"
                    "set -euo pipefail\n"
                    "if [ \"${TRACK}\" = stable ]; then root=\"${DL_DIR}\"; else root=\"${DL_DIR}/${TRACK}\"; fi\n"
                    "version=\"$(basename \"$(readlink \"${root}/demo/latest\")\")\"\n"
                    "printf '{\\\"packages\\\":{\\\"demo\\\":{\\\"version\\\":\\\"%s\\\",\\\"binaries\\\":[{\\\"name\\\":\\\"demo-x86_64\\\"}]}}}\\n' \"${version}\" > \"${root}/index.json\"\n"
                    "echo sig > \"${root}/index.json.minisig\"\n",
                    encoding="utf-8",
                )
                gen.chmod(0o755)
                stage = root / "stage"
                stage.mkdir()
                (stage / "bakery.toml").write_text('name = "demo"\n')
                (stage / "demo-x86_64").write_bytes(b"bin")
                (stage / "demo-x86_64.sha256").write_text("0" * 64 + "  demo-x86_64\n")
                (stage / "LICENSE").write_text("license\n")
                env = dict(
                    os.environ,
                    DL_BASE=f"http://127.0.0.1:{server.server_port}",
                    DL_SYNC_HMAC_KEY="test-hmac",
                    MINISIGN_SEC_KEY=str(root / "unused-key"),
                )
                version = "1.2.3-dev.20260102030405+abc1234"
                result = subprocess.run(
                    [
                        "bash",
                        str(scripts / "publish-dl.sh"),
                        "--package",
                        "demo",
                        "--version",
                        version,
                        "--track",
                        "dev",
                        "--stage-dir",
                        str(stage),
                    ],
                    capture_output=True,
                    text=True,
                    env=env,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
        finally:
            server.shutdown()
            server.server_close()
        self.assertEqual(len(requests), 1)
        path, signature, names = requests[0]
        parsed = urlparse(path)
        self.assertEqual(parse_qs(parsed.query)["version"], ["1.2.3-dev.20260102030405+abc1234"])
        self.assertIn("version=1.2.3-dev.20260102030405%2Babc1234", parsed.query)
        self.assertTrue(signature and signature.startswith("t="))
        self.assertIn("demo/1.2.3-dev.20260102030405+abc1234/demo-x86_64", names)
        self.assertNotIn("demo/1.2.3-dev.20260102030405+abc1234/LICENSE", names)


if __name__ == "__main__":
    unittest.main()
