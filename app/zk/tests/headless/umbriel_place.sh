#!/usr/bin/env bash
# From the zk checkout, after building zk with the umbriel feature:
# u=$HOME/src/umbriel-working-stock-longcat
# env -u WAYLAND_SOCKET -u UMBRIEL_SOCKET PATH=/usr/bin:/bin:/usr/local/bin ZK_TEST_BIN="$PWD/target/debug/zk" \
#   CHECK_DIR="$PWD/app/zk/tests/headless" bash "$u/tests/harness/check.sh" \
#   "$u/build-debug/umbriel" umbriel_place -j 1 -v
set -euo pipefail
: "${ZK_TEST_BIN:?absolute path to built zk}" "${UMBRIEL_RUNTIME_DIR:?run via native check.sh}"
r=$UMBRIEL_RUNTIME_DIR
if [[ ( $r != /tmp/umv.???????? && $r != "$HOME"/.cache/opencode/tmp/umv.???????? ) || ${XDG_RUNTIME_DIR:-} != "$r" || ${WAYLAND_DISPLAY:-} != wayland-0 ||
      ${UMBRIEL_SOCKET:-} != "$r/umbriel-wayland-0.sock" || ! -S $UMBRIEL_SOCKET ||
      ${UMBRIEL_CONFIG:-} != "$r/config.toml" || ! -f $r/check.pgid || ! -f $r/instance.pgid ]]; then
  echo 'refusing to drive a compositor outside the isolated Umbriel harness' >&2; exit 1
fi
[[ $ZK_TEST_BIN == /* && -x $ZK_TEST_BIN && -x ${UMBRIEL_UNMAP_CLIENT:?build harness-clients} ]] || {
  echo 'need built zk and native unmap-client executables' >&2; exit 1
}
unset WAYLAND_SOCKET DISPLAY DBUS_SESSION_BUS_ADDRESS NIRI_SOCKET UMBRIEL_LAUNCH_TOKEN
export XDG_CONFIG_HOME="$r/zk-config"
umask 077
cat >> "$UMBRIEL_CONFIG" <<'CONFIG'

[animation]
enabled = false
[input.focus]
follows_mouse = false
[output.HEADLESS-1]
workspaces = ["HOME", "AWAY"]
CONFIG
"$UMBRIEL" msg config-reload >/dev/null

python3 -I -u - <<'PY'
from collections import defaultdict
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import select
import signal
import socket
import socketserver
import struct
import subprocess as sp
import threading
import time

r = Path(os.environ['UMBRIEL_RUNTIME_DIR'])
zk, umbriel = os.environ['ZK_TEST_BIN'], os.environ['UMBRIEL']
native, rpc = r / 'place-native.sock', r / 'oracle.sock'
env = {k: v for k, v in os.environ.items() if not k.startswith('ZK_')}
# Explicit endpoint and environment fallback both land on the audited private socket.
zk_env = dict(env, UMBRIEL_SOCKET=str(native))


@contextmanager
def tap(path, destination):
    """Forward real bytes both ways. Record client bytes by Linux peer PID, before delivery."""
    traffic = defaultdict(list)

    class Relay(socketserver.BaseRequestHandler):
        def handle(self):
            client = self.request
            pid, _, _ = struct.unpack('3i', client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            sent = bytearray()
            traffic[pid].append(sent)
            with socket.socket(socket.AF_UNIX) as upstream:
                upstream.connect(str(destination))
                peers = {client: upstream, upstream: client}
                try:
                    while peers:
                        for src in select.select(list(peers), [], [])[0]:
                            buf = src.recv(65536)
                            if not buf:
                                peers.pop(src).shutdown(socket.SHUT_WR)
                                continue
                            if src is client:
                                sent.extend(buf)
                            peers[src].sendall(buf)
                except (ConnectionResetError, BrokenPipeError):
                    pass  # A short-lived caller may already have its answer.

    with socketserver.ThreadingUnixStreamServer(str(path), Relay) as server:
        path.chmod(0o600)
        server.daemon_threads = True
        thread = threading.Thread(target=server.serve_forever, args=(.05,), daemon=True)
        thread.start()
        try:
            yield traffic
        finally:
            server.shutdown()
            thread.join()
            path.unlink()


def read_commands(wire, pid):
    return [json.loads(line) for buf in wire[pid] for line in buf.splitlines()]


def assert_read_only(requests):
    reads = {'subscribe', 'windows', 'workspaces', 'outputs', 'focused-window'}
    assert all(q['cmd'] in reads for q in requests), ('unexpected native write', requests)


def until(test, label):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if result := test():
            return result
        time.sleep(.02)
    raise AssertionError('timed out: ' + label)


def ctl(*args):
    # Independent observations and fixture setup use the compositor socket directly.
    return sp.check_output([umbriel, *args], timeout=8)


def msg(*args):
    ctl('msg', *args)
    ctl('settle')


def windows():
    return sorted(json.loads(ctl('windows', '--json')), key=lambda w: w['id'])


def stop(p):
    if p.poll() is None:
        p.terminate()
        try:
            p.wait(timeout=2)
        except sp.TimeoutExpired:
            p.kill()
            p.wait()


# Each string is one column in native row order. The guard column between source
# and target and the other workspace are checked after each placement.
target, guard, source = 'head anchor tail', 'guard', 'first mover last'
home = [target, guard, source]
away = ['far foot', 'island']
workspaces = {w['id']: w['name'] for w in json.loads(ctl('workspaces', '--json'))}


def scenario(mode, stack, wire):
    assert not windows() and not rpc.exists()
    ids = {}
    for ws, columns in [('AWAY', away), ('HOME', home)]:
        msg('workspace-switch', ws)
        for column in columns:
            for row, role in enumerate(column.split()):
                # Two titles deliberately coincide. --title + --app-id must select head.
                title = 'zk-place-' + ('head' if role == 'guard' else role)
                with (r / f'{mode}-{role}.log').open('w') as log:
                    p = sp.Popen([os.environ['UMBRIEL_UNMAP_CLIENT'], title, '240', '160'],
                                 env=dict(env, APP_ID='zk.' + role, FOLLOW_CONFIGURES='1'),
                                 stdout=log, stderr=sp.STDOUT)
                stack.callback(stop, p)
                def mapped():
                    assert p.poll() is None, (role, p.returncode)
                    return next((w['id'] for w in windows() if w['app_id'] == 'zk.' + role), None)
                ids[role] = until(mapped, 'map ' + role)
                if row:
                    msg('window-consume-left')
    msg('window-focus', ids['mover'])
    print(mode, 'native IDs:', ids, 'workspaces:', workspaces)

    def check(label, home_cols, away_cols, floating=False):
        rows = windows()
        roles = {id_: name for name, id_ in ids.items()}
        actual = sorted((workspaces[w['workspace']], w['column'], w['row'], w['floating'], roles[w['id']])
                        for w in rows)
        expected = [(ws, col, row, False, role) for ws, cols in [('HOME', home_cols), ('AWAY', away_cols)]
                    for col, members in enumerate(cols) for row, role in enumerate(members.split())]
        if floating:
            expected.append(('AWAY', -1, -1, True, 'mover'))
        print(f'{mode} {label}:', actual)
        assert actual == sorted(expected), ('expected', sorted(expected), 'observed', actual)
        assert all(w['output'] == 'HEADLESS-1' and not w['tabbed'] for w in rows)

    check('before', home, away)
    oracle = None
    if mode == 'oracle':
        with (r / 'oracle.log').open('w') as log:
            oracle = sp.Popen([zk, 'oracle', '--socket', native, '--oracle-socket', rpc],
                              env=zk_env, stdout=log, stderr=sp.STDOUT)
        stack.callback(stop, oracle)
        def listening():
            assert oracle.poll() is None, (r / 'oracle.log').read_text()
            return rpc.is_socket()
        until(listening, 'oracle socket')

    def place(*args, dry=False, noop=False):
        before = windows()
        assert [w['id'] for w in before if w['active']] == [ids['mover']], 'wrong seat source'
        cmd = [zk, 'place', '--socket', native, *(['--oracle-socket', rpc] if oracle else ['--oneshot'])]
        if dry:
            cmd.append('--dry-run')
        with sp.Popen([*cmd, *args], stdout=sp.PIPE, text=True, env=zk_env) as p:
            try:
                out, _ = p.communicate(timeout=12)
            except sp.TimeoutExpired:
                p.kill()
                raise
        assert p.returncode == 0, (args, p.returncode, out)
        if dry:
            print(mode, 'dry-run:', json.loads(out))
        requests = read_commands(wire, p.pid)
        if dry:
            assert [q['cmd'] for q in requests] == ([] if oracle else ['workspaces', 'windows']), requests
        if dry or noop:
            assert_read_only(requests)
            ctl('settle')
            assert windows() == before, ('dry-run/no-op changed native state', args)
        else:
            assert any(q['cmd'] == 'action' for q in requests), 'move was not executed by the client'
            ctl('settle')

    # Default below, by opaque native ID. Remove only the middle source member.
    place(ids['anchor'], dry=True)
    place(ids['anchor'])
    remainder = 'first last'
    check('cross-column below', ['head anchor mover tail', guard, remainder], away)
    place('--direction', 'below', ids['anchor'], noop=True)

    # More than one row crossing; match the anchor, not its same-title bystander.
    place('--direction', 'above', '--title', 'zk-place-head', '--app-id', 'zk.head')
    check('same-column above', ['mover head anchor tail', guard, remainder], away)

    place('--title', 'zk-place-far')
    stayed_home = [target, guard, remainder]
    check('cross-workspace below', stayed_home, ['far mover foot', 'island'])

    # Ordinary xdg toplevel, now outside the tiled layout. The dry-run must not
    # even toggle floating; execution must retile it AND land in the other column.
    msg('window-focus', ids['mover'])
    msg('window-toggle-floating')
    check('floating source', stayed_home, away, floating=True)
    place('--direction', 'above', ids['island'], dry=True)
    place('--direction', 'above', ids['island'])
    check('retiled above', stayed_home, ['far foot', 'mover island'])

    if oracle:
        assert oracle.poll() is None, (r / 'oracle.log').read_text()
        oracle.send_signal(signal.SIGINT)
        assert oracle.wait(timeout=5) == 0, (r / 'oracle.log').read_text()
        assert not rpc.exists(), 'oracle left its listening socket behind'
        requests = read_commands(wire, oracle.pid)
        assert_read_only(requests)  # Includes all RPCs, not just idle service startup.
        assert any(q['cmd'] == 'subscribe' and 'windows' in q['events'] for q in requests), requests
        print('oracle stopped; read-only native requests:', requests)


with tap(native, os.environ['UMBRIEL_SOCKET']) as wire:
    for mode in ('oracle', 'oneshot'):
        with ExitStack() as children:
            scenario(mode, children, wire)
        until(lambda: not windows(), 'all fixture clients gone')
PY
