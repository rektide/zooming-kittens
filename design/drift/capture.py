#!/usr/bin/env python3
"""Read a rehearsal map from one Umbriel output. Stdout may contain private titles."""
import argparse
import json
import subprocess


def read(*args):
    return subprocess.check_output(args, text=True, timeout=15)


def history():
    # Do not read previous boots or use a stopped producer's last known state.
    def invocation():
        if read('systemctl', '--user', 'is-active', 'umbriel-activity.service').strip() != 'active':
            raise ValueError('activity service is not active')
        return read('systemctl', '--user', 'show', '-P', 'InvocationID', 'umbriel-activity.service').strip()

    unit = invocation()
    cmd = ('umbriel-activity', 'dump', '--boot', 'current')
    tail = read(*cmd, '--tail', '1').strip()
    if not tail:
        return {}
    run = json.loads(tail)['fields']['run_id']
    rows = [json.loads(line) for line in read(*cmd, '--run', run).splitlines()]
    if invocation() != unit or any(r['delivery']['invocation_id'] != unit for r in rows):
        return {}
    return idle_hours([row['fields'] for row in rows])


def idle_hours(rows):
    # Lower bound in producer monotonic time: the previous accepted identity is
    # known to have yielded by the NEXT acceptance, not when it was first accepted.
    # Stop the observation clock at the last retained record, not local wall time.
    left = {}
    active = epoch = None
    previous_seq = 0
    ready = False
    now = 0
    for row in rows:
        kind = row['event']
        continuous = row['seq'] == previous_seq + 1 and row.get('epoch') == epoch
        previous_seq, epoch = row['seq'], row.get('epoch')
        now = row['event_mono_ms']
        if not continuous or kind not in ('activity.accepted', 'activity.metadata'):
            left.clear()
            active = None
            ready = kind == 'source.ready'
        elif ready and kind == 'activity.accepted':
            wid = row.get('window_id')
            if active is not None and active != wid:
                left[active] = now
            left.pop(wid, None)
            active = wid
    return {wid: (now - end) / 3_600_000 for wid, end in left.items()}


def capture(output):
    def query(name):
        return json.loads(read('umbriel', name, '--json'))
    before = query('layout-state')
    spaces = sorted((s for s in query('workspaces') if s['output'] == output), key=lambda s: s['index'])
    if not spaces or any(s['layout'] != 'scrolling' for s in spaces):
        raise ValueError('select an output with scrolling workspaces')
    windows = query('windows')
    ages = history()
    layout = query('layout-state')
    if before != layout:
        raise ValueError('layout changed during capture; retry')
    cols = {s['id']: [] for s in spaces}
    meta = {w['id']: {'app': w['app_id'] or '', 'title': w['title'] or '', 'idle_hours': ages.get(w['id'])}
            for w in windows if w['output'] == output}
    for column in sorted((c['basis'] for c in layout['columns'] if c['basis']['output'] == output),
                         key=lambda c: c['column']):
        stacks = cols[column['workspace']]
        ids = [w['id'] for w in column['members']]
        if column['column'] != len(stacks) or not ids or any(w not in meta for w in ids):
            raise ValueError('incomplete column map')
        stacks.append(ids)
    return dict(instance=layout['instance'], focused=layout['active'], output=output,
                workspaces=cols, windows=meta)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', help='exact output name from umbriel workspaces')
    print(json.dumps(capture(parser.parse_args().output), indent=2))
