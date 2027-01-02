#!/usr/bin/env python3
"""Tests for gen-github-stable-index.py."""
from __future__ import annotations

import hashlib
import http.server
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "gen-github-stable-index.py"
spec = importlib.util.spec_from_file_location("gen_github_stable_index", SCRIPT)
generator = importlib.util.module_from_spec(spec)
spec.loader.exec_module(generator)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class FakeClient:
    def __init__(self, releases, assets):
        self._releases = releases
        self._assets = assets

    def releases(self, repo):
        return self._releases.get(repo, [])

    def latest_release(self, repo, product_name, track):
        return generator.select_latest_release(
            self._releases.get(repo, []), product_name, track
        )

    def asset_bytes(self, url):
        return self._assets[url]


def make_release(product, tag, files, binaries=None, repo="Test/demo"):
    assets = {}
    release_assets = []
    for name, data in files.items():
        url = f"https://assets.test/{name}"
        assets[url] = data
        release_assets.append(
            {
                "name": name,
                "browser_download_url": url,
                "digest": f"sha256:{sha256(data)}",
            }
        )
    return (
        {
            "repos": {repo: [{"tag_name": tag, "prerelease": False, "draft": False, "assets": release_assets}]},
            "assets": assets,
            "product": product,
            "repo": repo,
            "tag": tag,
        },
    )


def complete_files(name="demo"):
    bakery = f'''name = "{name}"
description = "Demo application"
binaries = ["demo", "demo-cli"]
system_deps = ["gtk4"]
optional_system_deps = ["hyprland"]
bread_deps = ["bread"]
post_install = []
license_file = "LICENSE"
desktop_file = "demo.desktop"
data_archive = "content.tar.gz"

[[service]]
unit = "demo.service"
enable = true

[config]
dir = "~/.config/demo"
example = "demo.example.toml"

[install]
post_install = ["echo installed"]
'''
    return {
        "bakery.toml": bakery.encode(),
        "demo-x86_64": b"demo binary\n",
        "demo-x86_64.sha256": (sha256(b"demo binary\n") + "\n").encode(),
        "demo-cli-x86_64": b"demo cli\n",
        "demo-cli-x86_64.sha256": (sha256(b"demo cli\n") + "\n").encode(),
        "demo.service": b"[Unit]\nDescription=demo\n",
        "demo.example.toml": b"key = 'value'\n",
        "LICENSE": b"MIT\n",
        "demo.desktop": b"[Desktop Entry]\nName=Demo\n",
        "content.tar.gz": b"fake archive\n",
    }


class PackageEntryTests(unittest.TestCase):
    def build(self, files=None, name="demo"):
        files = files or complete_files()
        release = make_release(name, "v1.2.3", files)[0]
        rel = release["repos"]["Test/demo"][0]
        client = FakeClient(release["repos"], release["assets"])
        return generator.build_package_entry(name, "Test/demo", rel, client, "https://github.com")

    def test_complete_release_becomes_github_entry(self):
        files = complete_files()
        entry = self.build(files)
        self.assertEqual(entry["name"], "demo")
        self.assertEqual(entry["version"], "1.2.3")
        self.assertEqual(entry["description"], "Demo application")
        self.assertEqual(entry["system_deps"], ["gtk4"])
        self.assertEqual(entry["optional_system_deps"], ["hyprland"])
        self.assertEqual(entry["bread_deps"], ["bread"])
        self.assertEqual(entry["post_install"], ["echo installed"])
        self.assertEqual(entry["services"], [
            {
                "unit": "demo.service",
                "enable": True,
                "sha256": sha256(files["demo.service"]),
            }
        ])
        self.assertEqual(entry["config"]["dir"], "~/.config/demo")
        self.assertEqual(entry["config"]["example"], "demo.example.toml")
        self.assertEqual(entry["config"]["example_sha256"], sha256(files["demo.example.toml"]))
        self.assertEqual(entry["license_file"], "LICENSE")
        self.assertEqual(entry["license_file_sha256"], sha256(files["LICENSE"]))
        self.assertEqual(entry["desktop_file"], "demo.desktop")
        self.assertEqual(entry["desktop_file_sha256"], sha256(files["demo.desktop"]))
        self.assertEqual(entry["data_archive"], "content.tar.gz")
        self.assertEqual(entry["data_archive_sha256"], sha256(files["content.tar.gz"]))
        self.assertEqual([b["name"] for b in entry["binaries"]], ["demo-cli-x86_64", "demo-x86_64"])
        for binary in entry["binaries"]:
            expected_url = (
                "https://github.com/Test/demo/releases/download/v1.2.3/"
                + binary["name"]
            )
            self.assertEqual(binary["dl_url"], expected_url)
            self.assertEqual(binary["github_url"], expected_url)
            self.assertEqual(binary["sha256"], sha256(files[binary["name"]]))

    def test_missing_declared_artifact_rejects(self):
        files = complete_files()
        del files["demo.service"]
        with self.assertRaisesRegex(generator.IncompleteRelease, "missing release asset demo.service"):
            self.build(files)

    def test_missing_binary_sidecar_rejects(self):
        files = complete_files()
        del files["demo-x86_64.sha256"]
        with self.assertRaisesRegex(generator.IncompleteRelease, "missing sha256 sidecar"):
            self.build(files)

    def test_declared_sidecar_mismatch_rejects(self):
        files = complete_files()
        files["demo.service.sha256"] = (sha256(b"other") + "\n").encode()
        with self.assertRaisesRegex(generator.IncompleteRelease, "sidecar mismatch"):
            self.build(files)

    def test_binary_sidecar_must_match_github_asset_digest(self):
        files = complete_files()
        files["demo-x86_64.sha256"] = (sha256(b"other") + "\n").encode()
        with self.assertRaisesRegex(
            generator.IncompleteRelease, "sidecar mismatch for demo-x86_64"
        ):
            self.build(files)

    def test_binary_hashed_when_github_digest_is_absent(self):
        files = complete_files()
        release = make_release("demo", "v1.2.3", files)[0]
        for asset in release["repos"]["Test/demo"][0]["assets"]:
            asset.pop("digest", None)
        client = FakeClient(release["repos"], release["assets"])
        entry = generator.build_package_entry(
            "demo", "Test/demo", release["repos"]["Test/demo"][0], client, "https://github.com"
        )
        self.assertEqual(entry["binaries"][0]["sha256"], sha256(files["demo-cli-x86_64"]))
        files["demo-x86_64.sha256"] = (sha256(b"other") + "\n").encode()
        release = make_release("demo", "v1.2.3", files)[0]
        for asset in release["repos"]["Test/demo"][0]["assets"]:
            asset.pop("digest", None)
        client = FakeClient(release["repos"], release["assets"])
        with self.assertRaisesRegex(generator.IncompleteRelease, "sidecar mismatch"):
            generator.build_package_entry(
                "demo", "Test/demo", release["repos"]["Test/demo"][0], client, "https://github.com"
            )

    def test_wrong_package_name_rejects(self):
        with self.assertRaisesRegex(generator.IncompleteRelease, "names 'other'"):
            self.build(complete_files(name="other"), name="demo")

    def test_beta_release_uses_per_package_tag_and_version(self):
        files = complete_files()
        release = make_release("demo", "demo-beta-1.2.3-rc.1", files)[0]
        rel = release["repos"]["Test/demo"][0]
        rel["prerelease"] = True
        client = FakeClient(release["repos"], release["assets"])
        entry = generator.build_package_entry(
            "demo", "Test/demo", rel, client, "https://github.com", "beta"
        )
        self.assertEqual(entry["version"], "1.2.3-rc.1")
        self.assertEqual(
            entry["binaries"][0]["dl_url"],
            "https://github.com/Test/demo/releases/download/demo-beta-1.2.3-rc.1/demo-cli-x86_64",
        )

    def test_dev_selection_picks_newest_timestamp_for_the_product(self):
        old = make_release("demo", "demo-dev-1.2.3-dev.20260101000000+aaaaaaa", complete_files())[0]
        new = make_release("demo", "demo-dev-1.2.3-dev.20260102000000+bbbbbbb", complete_files())[0]
        other = make_release("other", "other-dev-9.9.9-dev.20990101000000+ccccccc", complete_files(name="other"))[0]
        for release in (old, new, other):
            release["repos"]["Test/demo"][0]["prerelease"] = True
        releases = old["repos"]["Test/demo"] + new["repos"]["Test/demo"] + other["repos"]["Test/demo"]
        selected = generator.select_latest_release(releases, "demo", "dev")
        self.assertEqual(
            selected["tag_name"], "demo-dev-1.2.3-dev.20260102000000+bbbbbbb"
        )
        assets = dict(old["assets"])
        assets.update(new["assets"])
        client = FakeClient({"Test/demo": releases}, assets)
        index, migrated, skipped = generator.build_index(
            [{"name": "demo", "repo": "Test/demo"}],
            {"version": "1", "packages": {}},
            client,
            "https://github.com",
            "dev",
        )
        self.assertEqual(migrated, ["demo"])
        self.assertEqual(index["packages"]["demo"]["version"], "1.2.3-dev.20260102000000+bbbbbbb")
        self.assertEqual(skipped, [])

    def test_beta_index_skips_release_older_than_published_base(self):
        release = make_release("demo", "demo-beta-1.2.3-rc.1", complete_files())[0]
        rel = release["repos"]["Test/demo"][0]
        rel["prerelease"] = True
        client = FakeClient(release["repos"], release["assets"])
        base = {
            "version": "1",
            "packages": {"demo": {"name": "demo", "version": "1.2.3-rc.2", "binaries": []}},
        }
        index, migrated, skipped = generator.build_index(
            [{"name": "demo", "repo": "Test/demo"}],
            base,
            client,
            "https://github.com",
            "beta",
        )
        self.assertEqual(migrated, [])
        self.assertEqual(index["packages"]["demo"]["version"], "1.2.3-rc.2")
        self.assertIn("older than published 1.2.3-rc.2", dict(skipped)["demo"])

    def test_build_index_preserves_unmigrated_entries(self):
        demo_release = make_release("demo", "v1.2.3", complete_files())[0]
        new_release = make_release("new", "v1.2.3", complete_files(name="new"))[0]
        legacy_release = {
            "tag_name": "v0.1.0",
            "prerelease": False,
            "draft": False,
            "assets": [
                {"name": "legacy-x86_64", "browser_download_url": "https://assets.test/legacy"}
            ],
        }
        assets = dict(demo_release["assets"])
        assets.update(new_release["assets"])
        client = FakeClient(
            {
                "Test/demo": demo_release["repos"]["Test/demo"],
                "Test/legacy": [legacy_release],
                "Test/new": new_release["repos"]["Test/demo"],
            },
            assets,
        )
        products = [
            {"name": "demo", "repo": "Test/demo"},
            {"name": "legacy", "repo": "Test/legacy"},
            {"name": "new", "repo": "Test/new"},
        ]
        base = {
            "version": "1",
            "packages": {
                "demo": {"name": "demo", "version": "2.0.0", "binaries": [{"dl_url": "https://dl.test/demo"}]},
                "legacy": {"name": "legacy", "version": "0.1.0", "binaries": [{"dl_url": "https://dl.test/legacy"}]},
            },
        }
        index, migrated, skipped = generator.build_index(products, base, client, "https://github.com")
        self.assertEqual(migrated, ["new"])
        self.assertEqual(index["packages"]["demo"], base["packages"]["demo"])
        self.assertEqual(index["packages"]["legacy"], base["packages"]["legacy"])
        self.assertEqual(
            index["packages"]["new"]["binaries"][0]["dl_url"],
            "https://github.com/Test/new/releases/download/v1.2.3/demo-cli-x86_64",
        )
        reasons = dict(skipped)
        self.assertIn("older than published 2.0.0", reasons["demo"])
        self.assertIn("no bakery.toml", reasons["legacy"])


class EndToEndTests(unittest.TestCase):
    def setUp(self):
        if shutil.which("minisign") is None:
            self.skipTest("minisign is not installed")
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def run_minisign(self, *args):
        subprocess.run(["minisign", *args], check=True, capture_output=True, text=True, stdin=subprocess.DEVNULL)

    def test_builds_signed_index_from_http_sources(self):
        pub = self.root / "key.pub"
        sec = self.root / "key.sec"
        self.run_minisign("-G", "-W", "-p", str(pub), "-s", str(sec))
        pubkey = next(
            line.strip()
            for line in pub.read_text().splitlines()
            if line.strip() and not line.startswith("untrusted comment:")
        )

        base = self.root / "base.json"
        base.write_text(json.dumps({"version": "1", "packages": {"legacy": {"name": "legacy", "version": "0.1.0", "binaries": []}}}))
        self.run_minisign("-W", "-S", "-s", str(sec), "-m", str(base), "-x", str(base) + ".minisig")

        files = complete_files()
        routes = {
            "/base/index.json": base.read_bytes(),
            "/base/index.json.minisig": (Path(str(base) + ".minisig")).read_bytes(),
        }
        release_assets = []
        for name, data in files.items():
            asset_url = f"/assets/{name}"
            routes[asset_url] = data
            release_assets.append(
                {
                    "name": name,
                    "browser_download_url": f"http://127.0.0.1:{{port}}{asset_url}",
                }
            )

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format, *args):
                pass

            def do_GET(self):
                path = self.path.split("?", 1)[0]
                release = {
                    "tag_name": "v1.2.3",
                    "prerelease": False,
                    "draft": False,
                    "assets": release_assets,
                }
                if path == "/api/repos/Test/demo/releases":
                    payload = json.dumps([release]).encode()
                elif path == "/api/repos/Test/demo/releases/latest":
                    payload = json.dumps(release).encode()
                elif path in routes:
                    payload = routes[path]
                else:
                    self.send_response(404)
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        port = server.server_address[1]
        for asset in release_assets:
            asset["browser_download_url"] = asset["browser_download_url"].replace("{port}", str(port))
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.shutdown)
        self.addCleanup(server.server_close)

        registry = self.root / "registry.toml"
        registry.write_text('[[products]]\nname = "demo"\nrepo = "Test/demo"\n')
        out = self.root / "_site" / "index.json"
        env = dict(os.environ)
        env.pop("GITHUB_TOKEN", None)
        env["MINISIGN_SEC_KEY"] = str(sec)
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--registry", str(registry),
                "--out", str(out),
                "--base-index", f"http://127.0.0.1:{port}/base/index.json",
                "--base-pubkey", pubkey,
                "--api-url", f"http://127.0.0.1:{port}/api",
            ],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("migrated to GitHub Release assets (1): demo", result.stderr)
        index = json.loads(out.read_text())
        self.assertEqual(index["packages"]["legacy"]["version"], "0.1.0")
        self.assertEqual(
            index["packages"]["demo"]["binaries"][0]["dl_url"],
            "https://github.com/Test/demo/releases/download/v1.2.3/demo-cli-x86_64",
        )
        verify = subprocess.run(
            ["minisign", "-V", "-q", "-P", pubkey, "-m", str(out), "-x", str(out) + ".minisig"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(verify.returncode, 0, verify.stderr)

        tampered = self.root / "tampered.json"
        tampered.write_bytes(out.read_bytes() + b" ")
        bad = subprocess.run(
            ["minisign", "-V", "-q", "-P", pubkey, "-m", str(tampered), "-x", str(out) + ".minisig"],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(bad.returncode, 0)

    def test_invalid_base_signature_fails_before_writing(self):
        pub = self.root / "base.pub"
        sec = self.root / "base.sec"
        self.run_minisign("-G", "-W", "-p", str(pub), "-s", str(sec))
        pubkey = next(
            line.strip()
            for line in pub.read_text().splitlines()
            if line.strip() and not line.startswith("untrusted comment:")
        )
        base = self.root / "base.json"
        base.write_text('{"version":"1","packages":{}}')
        self.run_minisign("-W", "-S", "-s", str(sec), "-m", str(base), "-x", str(base) + ".minisig")
        base.write_text('{"version":"1","packages":{"tampered":{}}}')
        registry = self.root / "registry.toml"
        registry.write_text('[[products]]\nname = "demo"\nrepo = "Test/demo"\n')
        out = self.root / "bad-out" / "index.json"
        env = dict(os.environ)
        env.pop("GITHUB_TOKEN", None)
        env["MINISIGN_SEC_KEY"] = str(sec)
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--registry", str(registry),
                "--out", str(out),
                "--base-index", base.as_uri(),
                "--base-pubkey", pubkey,
                "--api-url", "http://127.0.0.1:1/api",
            ],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("base stable index signature verification failed", result.stderr)
        self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
