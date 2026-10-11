#!/usr/bin/env python3
"""Installer smoke test using private configuration; never activates a desktop."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

parser = argparse.ArgumentParser()
parser.add_argument('--binary', type=Path, required=True)
args = parser.parse_args()
installer = Path(__file__).resolve().parents[1] / 'contrib/install-user.sh'
with tempfile.TemporaryDirectory(prefix="bread-session install 'quoted' ") as temporary:
    root = Path(temporary)
    config = root / '.config/hypr'
    config.mkdir(parents=True)
    binds = {'default_mods': ['SUPER'], 'bindings': [{'key': 'X', 'action': 'exec', 'command': 'existing-app'}]}
    autostart = {'extra': [{'label': 'Existing app', 'command': 'existing-app', 'enabled': False}]}
    (config / 'binds.json').write_text(json.dumps(binds))
    (config / 'autostart.json').write_text(json.dumps(autostart))
    env = dict(os.environ, HOME=str(root), XDG_STATE_HOME=str(root / 'state'))
    env.pop('BREAD_SESSION_STATE_DIR', None)
    for _ in range(2):
        result = subprocess.run(['bash', installer, args.binary.resolve(), '--no-activate'], env=env, capture_output=True, text=True)
        assert result.returncode == 0, result.stderr
    actual = json.loads((config / 'binds.json').read_text())
    assert actual['bindings'][0] == binds['bindings'][0]
    assert len(actual['bindings']) == 3
    actual = json.loads((config / 'autostart.json').read_text())
    assert actual['extra'][0] == autostart['extra'][0]
    assert len(actual['extra']) == 2
    assert len(list(config.glob('binds.json.before-bread-session-*'))) == 2
    binary = root / '.local/bin/bread-session'
    result = subprocess.run([binary, 'list', '--json'], env=env, capture_output=True, text=True)
    assert result.returncode == 0 and json.loads(result.stdout)['records'] == []
    # A shortcut conflict must fail before modifying any existing files.
    actual = json.loads((config / 'binds.json').read_text())
    actual['bindings'].append({'key': 'h', 'mods': ['SUPER', 'CTRL'], 'command': 'unrelated-app'})
    (config / 'binds.json').write_text(json.dumps(actual))
    paths = [config / 'binds.json', config / 'autostart.json', binary]
    before = [hashlib.sha256(p.read_bytes()).hexdigest() for p in paths]
    result = subprocess.run(['bash', installer, args.binary.resolve(), '--no-activate'], env=env, capture_output=True, text=True)
    assert result.returncode != 0 and 'already in use' in result.stderr
    assert before == [hashlib.sha256(p.read_bytes()).hexdigest() for p in paths]
print('PASS installer is repeatable, preserves existing configuration, handles quoted paths, and refuses shortcut conflicts')
