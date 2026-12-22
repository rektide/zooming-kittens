#!/usr/bin/env bash
# harness: outputs=2
set -euo pipefail
: "${ZK_TEST_BIN:?absolute path to built zk}" "${UMBRIEL_RUNTIME_DIR:?run via native check.sh}"
r=$UMBRIEL_RUNTIME_DIR
if [[ ( $r != /tmp/umv.???????? && $r != "$HOME"/.cache/opencode/tmp/umv.???????? ) || ${XDG_RUNTIME_DIR:-} != "$r" || ${WAYLAND_DISPLAY:-} != wayland-0 ||
      ${UMBRIEL_SOCKET:-} != "$r/umbriel-wayland-0.sock" || ! -S $UMBRIEL_SOCKET ||
      ${UMBRIEL_CONFIG:-} != "$r/config.toml" || ! -f $r/check.pgid || ! -f $r/instance.pgid ]]; then
  echo 'refusing to drive a compositor outside the isolated Umbriel harness' >&2; exit 1
fi
[[ $ZK_TEST_BIN == /* && -x $ZK_TEST_BIN && -x ${UMBRIEL_UNMAP_CLIENT:?build harness-clients} ]]
unset WAYLAND_SOCKET DISPLAY DBUS_SESSION_BUS_ADDRESS NIRI_SOCKET UMBRIEL_LAUNCH_TOKEN
cat >> "$UMBRIEL_CONFIG" <<'CONFIG'

[animation]
enabled = false
[input.focus]
follows_mouse = false
[output.HEADLESS-1]
workspaces = ["ALPHA", "BETA", "GAMMA", "DELTA"]
[output.HEADLESS-2]
workspaces = "dynamic"
CONFIG
"$UMBRIEL" msg config-reload

python3 -I -u - <<'PY'
import json
import os
import subprocess as sp
import time
from contextlib import ExitStack

def ctl(*args):
    return sp.check_output([os.environ['UMBRIEL'], *args], timeout=8)

def zk(*args):
    return json.loads(sp.check_output([os.environ['ZK_TEST_BIN'], 'rows', '--socket',
                                       os.environ['UMBRIEL_SOCKET'], *args], timeout=8))

def rows():
    return sorted(json.loads(ctl('workspaces', '--json')), key=lambda r: (r['output'], r['index']))

def windows():
    return json.loads(ctl('windows', '--json'))

def stop(p):
    p.terminate()
    try:
        p.wait(timeout=2)
    except sp.TimeoutExpired:
        p.kill()
        p.wait()

with ExitStack() as cleanup:
    for name, switch_args in [('OTHER', ('--index', '1', '--output', 'HEADLESS-2')),
                              ('OTHER-B', ('--index', '2', '--output', 'HEADLESS-2')),
                              ('OTHER-C', ('--index', '3', '--output', 'HEADLESS-2')),
                              *((name, (name,)) for name in ['ALPHA', 'BETA', 'GAMMA'])]:
        ctl('msg', 'workspace-switch', *switch_args)
        for role in ([name, 'BETA-second', 'BETA-float'] if name == 'BETA' else [name]):
            p = sp.Popen([os.environ['UMBRIEL_UNMAP_CLIENT'], role, '240', '160'],
                         env=dict(os.environ, APP_ID='zk.rows.' + role, FOLLOW_CONFIGURES='1'))
            cleanup.callback(stop, p)
            deadline = time.monotonic() + 5
            while not any(w['app_id'] == 'zk.rows.' + role for w in windows()):
                assert p.poll() is None and time.monotonic() < deadline, role
                time.sleep(.02)
            if role == 'BETA-second':
                ctl('msg', 'window-consume-left')
            if role == 'BETA-float':
                ctl('msg', 'window-toggle-floating')
        ctl('settle')

    starting = rows()
    ids = {r['name']: r['id'] for r in starting if r['named']}
    home = [r['id'] for r in starting if r['output'] == 'HEADLESS-1']
    other = [r['id'] for r in starting if r['output'] == 'HEADLESS-2']
    assert home[:4] == [ids[k] for k in ['ALPHA', 'BETA', 'GAMMA', 'DELTA']], starting
    assert [r['id'] for r in zk('list')] == home + other

    def locations():
        return sorted((w['id'], w['workspace'], w['output'], w['column'], w['row'], w['floating']) for w in windows())

    membership = locations()
    beta = [w for w in membership if w[1] == ids['BETA']]
    assert sorted((w[3], w[4], w[5]) for w in beta) == [(-1, -1, True), (0, 0, False), (0, 1, False)], beta

    def check(expected, focused):
        ctl('settle')
        observed = rows()
        assert [r['id'] for r in observed if r['output'] == 'HEADLESS-1'] == expected, observed
        assert [r['id'] for r in observed if r['output'] == 'HEADLESS-2'] == other, observed
        assert [r['id'] for r in observed if r['focused']] == [ids[focused]], observed
        assert locations() == membership

    gamma = 'u:' + ids['GAMMA'].rsplit(':', 1)[-1]
    assert zk('3', '4', '-n', '-2', '--dry-run')['status'] == 'preview'
    check(home, 'GAMMA')
    assert zk('move', gamma, '2', '-n', '-2')['status'] == 'boundary'
    check(home, 'GAMMA')
    assert zk('3', 'u:' + ids['DELTA'], '-n', '-2')['status'] == 'moved'
    check(home[2:4] + home[:2] + home[4:], 'DELTA')
    assert zk('move', '2', gamma, '-n', '2')['status'] == 'moved'
    check(home, 'GAMMA')
    assert zk('move')['status'] == 'moved'
    home_after = [*home[:2], home[3], home[2], *home[4:]]
    check(home_after, 'GAMMA')

    assert len(other) == 4, starting
    end = next(r for r in starting if r['id'] == other[-1])
    assert not end['occupied'] and not end['named'], end
    target = 'u:' + other[0]
    moves = [{'id': other[0], 'output': 'HEADLESS-2', 'from': 1, 'to': 3}]
    assert zk(target, '-n', '12', '--dry-run') == {'status': 'preview', 'moves': moves}
    assert zk('id:' + other[0], '-n', '12', '--dry-run') == {'status': 'preview', 'moves': moves}
    check(home_after, 'GAMMA')
    assert zk(target, '-n', '12') == {'status': 'moved', 'moves': moves}
    ctl('settle')
    order = rows()
    assert [r['id'] for r in order if r['output'] == 'HEADLESS-1'] == home_after, order
    assert [r['id'] for r in order if r['output'] == 'HEADLESS-2'] == other[1:3] + other[:1] + other[3:], order
    assert [r['id'] for r in order if r['focused']] == [other[0]], order
    assert locations() == membership
    print('whole-workspace swaps, overshoot above the dynamic empty row, and unchanged membership verified')
PY
