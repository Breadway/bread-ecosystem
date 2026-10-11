#!/usr/bin/env python3
"""End-to-end tests against real Kitty and a private headless Hyprland.

Python is only a test harness. The deployed CLI/watcher is Rust.
Requires Weston (GL headless), Hyprland, Kitty, grim, and dbus-run-session.
"""
import argparse
import json
import os
from pathlib import Path
import signal
import socket
import stat
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--binary', type=Path, required=True)
args = parser.parse_args()
binary = args.binary.resolve()
root = Path(tempfile.mkdtemp(prefix='bs-test.', dir='/tmp'))
os.chmod(root, 0o700)
for name in ['run', 'home', 'cfg', 'state']:
    (root / name).mkdir(mode=0o700)
base = dict(os.environ)
for key in ['HYPRLAND_INSTANCE_SIGNATURE', 'HYPRLAND_CMD', 'WAYLAND_DISPLAY', 'DISPLAY', 'SWAYSOCK', 'DBUS_SESSION_BUS_ADDRESS', 'KITTY_LISTEN_ON', 'KITTY_PID', 'KITTY_WINDOW_ID']:
    base.pop(key, None)
base.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'cfg'),
            XDG_RUNTIME_DIR=str(root / 'run'), XDG_STATE_HOME=str(root / 'state'),
            BREAD_SESSION_STATE_DIR=str(root / 'kept'))
processes = []
installed_watchers = []
checks = []
env = None


def start(argv, name, environment):
    log = (root / (name + '.log')).open('wb')
    p = subprocess.Popen([str(x) for x in argv], env=environment, stdin=subprocess.DEVNULL,
                         stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    log.close()
    processes.append(p)
    return p


def wait(check, label, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(.08)
    raise AssertionError('Timed out: ' + label)


def run(argv, environment=None, check=True):
    result = subprocess.run([str(x) for x in argv], env=environment or env, capture_output=True, text=True, timeout=30)
    if check and result.returncode:
        raise AssertionError(f'{argv}: {result.stdout}\n{result.stderr}')
    return result


def ipc(command, raw=False):
    assert env['HYPRLAND_INSTANCE_SIGNATURE'] != os.environ.get('HYPRLAND_INSTANCE_SIGNATURE')
    path = root / 'run/hypr' / env['HYPRLAND_INSTANCE_SIGNATURE'] / '.socket.sock'
    assert path.is_relative_to(root)
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(5)
        s.connect(str(path))
        s.sendall(command.encode())
        s.shutdown(socket.SHUT_WR)
        chunks = []
        while data := s.recv(65536):
            chunks.append(data)
    response = b''.join(chunks).decode()
    if raw:
        assert response.strip() == 'ok', response
        return response
    return json.loads(response)


def lua(code):
    return ipc('eval ' + code, raw=True)


def cli(*command, check=True):
    return run([binary, *command], check=check)


def records():
    return json.loads(cli('list', '--json').stdout)['records']


def ready_compositor(name):
    global env
    before = set((root / 'run/hypr').glob('*'))
    launch_env = dict(base, WAYLAND_DISPLAY='compat-test')
    p = start(['dbus-run-session', '--', 'Hyprland', '-c', root / 'nest.lua'], name, launch_env)
    candidates = wait(lambda: [x for x in (root / 'run/hypr').glob('*') if x not in before and (x / '.socket.sock').exists()], 'private Hyprland socket')
    directory = candidates[0]
    wait(lambda: (directory / 'hyprland.lock').exists(), 'compositor identity file')
    lock = (directory / 'hyprland.lock').read_text().splitlines()
    env = dict(base, HYPRLAND_INSTANCE_SIGNATURE=directory.name, WAYLAND_DISPLAY=lock[1])
    for pair in (Path('/proc') / lock[0] / 'environ').read_bytes().split(b'\0'):
        if pair.startswith(b'DBUS_SESSION_BUS_ADDRESS='):
            env['DBUS_SESSION_BUS_ADDRESS'] = pair.split(b'=', 1)[1].decode()
    ipc('output create headless TEST-1', raw=True)
    lua('hl.monitor({output="TEST-1",mode="1280x800@60",position="0x0",scale=1})')
    wait(lambda: ipc('j/monitors'), 'headless monitor')
    return p, int(lock[0])


def passed(name):
    checks.append(name)
    print('PASS ' + name, flush=True)


def cleanup():
    # This harness never uses broad process-name kills or the live compositor.
    for pid in installed_watchers:
        try:
            process = Path('/proc') / str(pid)
            if b'XDG_RUNTIME_DIR=' + str(root / 'run').encode() in (process / 'environ').read_bytes().split(b'\0'):
                os.kill(pid, signal.SIGTERM)
        except (FileNotFoundError, ProcessLookupError):
            pass
    for p in reversed(processes):
        try:
            os.killpg(p.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    for p in reversed(processes):
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            p.wait(timeout=3)


print('Artifacts: ' + str(root), flush=True)
try:
    (root / 'nest.lua').write_text('hl.config({misc={disable_hyprland_logo=true,disable_splash_rendering=true},animations={enabled=false}})\n')
    start(['weston', '--backend=headless', '--renderer=gl', '--width=1280', '--height=800',
           '--socket=weston-test', '--no-config', '--idle-time=0'], 'weston', base)
    wait(lambda: (root / 'run/weston-test').exists(), 'headless Weston')
    start(['python3', Path(__file__).with_name('wayland_compat.py'), root / 'run/compat-test', root / 'run/weston-test'], 'proxy', base)
    wait(lambda: (root / 'run/compat-test').exists(), 'protocol proxy')
    hypr, hypr_pid = ready_compositor('hypr-before')
    paths = [root / 'project one', root / "project 'two'", root / 'project-three']
    for i, path in enumerate(paths):
        path.mkdir()
        start(['kitty', '--config', 'NONE', '--override', 'allow_remote_control=socket-only',
               '--listen-on', 'unix:' + str(root / f'kitty-{i}.sock'), '--title', f'kept-{i}',
               '--directory', path, '/bin/sh', '-c', f'printf "capture-marker-{i}\\n"; exec /bin/sh'], f'kitty-{i}', env)
    wait(lambda: len(ipc('j/clients')) == 3, 'three terminal windows')
    for i in range(3):
        wait(lambda: (root / f'kitty-{i}.sock').exists(), 'terminal IPC ready')
    original = ipc('j/clients')
    selector = 'address:' + original[2]['address']
    lua(f'hl.dispatch(hl.dsp.window.float({{window="{selector}"}}))')
    lua(f'hl.dispatch(hl.dsp.window.resize({{window="{selector}",x=640,y=400,relative=false}}))')
    lua(f'hl.dispatch(hl.dsp.window.move({{window="{selector}",x=100,y=90,relative=false}}))')
    original = ipc('j/clients')
    # Exercise tabs and panes, not only one shell per OS window.
    rc = ['kitty', '@', '--to', 'unix:' + str(root / 'kitty-0.sock')]
    run([*rc, 'launch', '--type=window', '--cwd', paths[1], '/bin/sh'])
    run([*rc, 'launch', '--type=tab', '--tab-title', 'second tab', '--cwd', paths[2], '/bin/sh'])
    passed('three real terminals with additional panes and a tab')
    for i, w in enumerate(original):
        cli('keep', '--window', w['address'], '--name', f'terminal-{i}')
    saved = records()
    assert len(saved) == 3 and all(r['hidden'] for r in saved)
    assert all(w['workspace']['name'].startswith('special:bread-') for w in ipc('j/clients'))
    assert len({w['workspace']['name'] for w in ipc('j/clients')}) == 3
    assert any('capture-marker-' in p['scrollback'] for r in saved for t in r['tabs'] for p in t['panes'])
    passed('keep persists all three windows before hiding, including terminal text')
    ids = [r['id'] for r in saved]
    before = {w['address'] for w in ipc('j/clients')}
    cli('restore')
    cli('restore')
    assert before == {w['address'] for w in ipc('j/clients')}
    for r in saved:
        w = next(w for w in ipc('j/clients') if w['address'] == r['binding']['address'])
        assert w['floating'] == r['home']['floating']
    passed('repeated restore reuses live windows without duplicates')
    cli('show', ids[0])
    assert not records()[0]['hidden']
    assert any(w['workspace']['name'] == '1' for w in ipc('j/clients'))
    cli('checkpoint')
    cli('hide', ids[0])
    assert records()[0]['hidden']
    passed('show retains persistence and hide returns the window to its private workspace')
    cli('capture')
    assert len(json.loads((root / 'kept/desktop.json').read_text())['clients']) == 3
    old_watcher = start([binary, 'watch'], 'watcher-before', env)
    wait(lambda: (root / 'kept/watch.lock').exists() and (root / 'kept/watch.lock').read_text() == env['HYPRLAND_INSTANCE_SIGNATURE'], 'first login watcher')
    run(['grim', '-o', 'TEST-1', root / 'hidden-before.png'])
    old_pids = {w['pid'] for w in ipc('j/clients')}
    old_signature = env['HYPRLAND_INSTANCE_SIGNATURE']
    # Stop the actual compositor and its terminals, retaining only disk state.
    os.kill(hypr_pid, signal.SIGTERM)
    hypr.wait(timeout=10)
    for p in processes:
        if p.pid in old_pids:
            p.wait(timeout=10)
    assert not (root / 'run/hypr' / old_signature / '.socket.sock').exists()
    hypr, hypr_pid = ready_compositor('hypr-after')
    assert env['HYPRLAND_INSTANCE_SIGNATURE'] != old_signature
    # Start through the deployed watcher entry point, as at login.
    watcher = start([binary, 'watch'], 'watcher', env)
    wait(lambda: len(ipc('j/clients')) == 3, 'automatic restore after compositor restart')
    restored = wait(lambda: records() if all(r['binding']['instance'] == env['HYPRLAND_INSTANCE_SIGNATURE'] for r in records()) else None, 'saved bindings for new compositor')
    wait(lambda: (root / 'watcher.log').read_text().count('ready ') == 3, 'watcher restore operations complete')
    old_watcher.wait(timeout=5)
    clients = ipc('j/clients')
    assert not old_pids.intersection(w['pid'] for w in clients)
    assert all(w['workspace']['name'].startswith('special:bread-') for w in clients)
    assert ipc('j/monitors')[0]['specialWorkspace']['id'] == 0
    assert len({w['class'] for w in clients}) == 3
    for r in restored:
        w = next(w for w in clients if w['class'] == 'bread-session-' + r['id'])
        assert w['floating'] == r['home']['floating']
        if r['home']['floating']:
            assert w['size'] == r['home']['size'] and w['at'] == r['home']['at']
    passed('login watcher recreates three terminals after real compositor restart, still hidden')
    for r in restored:
        w = next(w for w in clients if w['class'] == 'bread-session-' + r['id'])
        sock = root / 'run/bread-session' / (r['id'] + '.sock')
        listing = json.loads(run(['kitty', '@', '--to', 'unix:' + str(sock), 'ls']).stdout)[0]
        actual_cwds = sorted(p['cwd'] for t in listing['tabs'] for p in t['windows'])
        expected_cwds = sorted(p['cwd'] for t in r['tabs'] for p in t['panes'])
        assert actual_cwds == expected_cwds, (actual_cwds, expected_cwds)
        assert len(listing['tabs']) == len(r['tabs'])
    passed('working directories with spaces/quotes, tabs and pane counts survive restart')
    assert len(list((root / 'kept/archives').glob('*/*.json'))) == 3
    passed('pre-restart terminal text remains archived after new checkpoints')
    current = {w['address'] for w in clients}
    # Concurrent restores serialize through a shared flock.
    a = subprocess.Popen([binary, 'restore'], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    b = subprocess.Popen([binary, 'restore'], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    for p in [a, b]:
        stdout, stderr = p.communicate(timeout=30)
        if p.returncode:
            (root / 'failed-clients.json').write_text(json.dumps(ipc('j/clients'), indent=2))
        assert p.returncode == 0, stderr
    assert current == {w['address'] for w in ipc('j/clients')}
    passed('concurrent restore requests do not duplicate terminals')
    duplicate = cli('watch', check=False)
    assert duplicate.returncode != 0 and 'watcher already' in duplicate.stderr
    passed('duplicate watcher is rejected')
    cli('forget', ids[0])
    assert len(records()) == 2
    assert len(ipc('j/clients')) == 3
    assert any(w['workspace']['name'] == '1' for w in ipc('j/clients'))
    cli('restore')
    assert len(ipc('j/clients')) == 3
    passed('forget reveals a hidden window without closing it or relaunching an extra copy')
    # Stale bindings must not attach to unrelated same-class windows.
    cli('show', ids[1])
    assert len(records()) == 2 and not next(r for r in records() if r['id'] == ids[1])['hidden']
    run(['grim', '-o', 'TEST-1', root / 'shown-after.png'])
    assert stat.S_IMODE((root / 'kept').stat().st_mode) == 0o700
    assert all(stat.S_IMODE(p.stat().st_mode) == 0o600 for p in (root / 'kept').rglob('*') if p.is_file())
    passed('state and archived content have private filesystem permissions')
    watcher.terminate()
    watcher.wait(timeout=5)
    config = root / 'home/.config/hypr'
    config.mkdir(parents=True)
    (config / 'binds.json').write_text(json.dumps({'default_mods': ['SUPER'], 'bindings': []}))
    (config / 'autostart.json').write_text(json.dumps({'extra': []}))
    installer = Path(__file__).resolve().parents[1] / 'contrib/install-user.sh'
    installed = root / 'home/.local/bin/bread-session'

    def installed_pids():
        found = []
        for process in Path('/proc').iterdir():
            if not process.name.isdigit():
                continue
            try:
                command = (process / 'cmdline').read_bytes().split(b'\0')
                if command[:2] == [str(installed).encode(), b'watch']:
                    assert b'XDG_RUNTIME_DIR=' + str(root / 'run').encode() in (process / 'environ').read_bytes().split(b'\0')
                    found.append(int(process.name))
            except (FileNotFoundError, PermissionError, ProcessLookupError):
                pass
        return found

    run(['bash', installer, binary])
    installed_watchers.extend(wait(installed_pids, 'installer watcher survives installer exit'))
    time.sleep(.3)
    run(['bash', installer, binary])
    time.sleep(.3)
    assert installed_pids() == installed_watchers
    bindings = [b for b in ipc('j/binds') if b.get('description', '').startswith('bread-session:')]
    assert len(bindings) == 2 and {b['modmask'] for b in bindings} == {68, 69}
    assert len(ipc('j/clients')) == 3
    passed('active installation starts a persistent watcher and repeat installation keeps exactly two shortcuts')
    (root / 'result.json').write_text(json.dumps({'passed': checks, 'artifacts': str(root)}, indent=2))
    print(f'All {len(checks)} integration checks passed. Artifacts: {root}', flush=True)
finally:
    cleanup()
