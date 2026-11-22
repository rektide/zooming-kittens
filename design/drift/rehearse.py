#!/usr/bin/env python3
"""One-output, in-memory column drift experiment. No compositor command path."""
import argparse
from copy import deepcopy
import json
from pathlib import Path
import re
import tomllib


def classify(stack, desktop, rules):
    if desktop['focused'] in stack:
        return None
    members = [desktop['windows'][wid] for wid in stack]
    for rule in rules:
        def matches(patterns, window):
            return any(re.search(p, window[k]) for p in patterns for k in ('app', 'title'))
        if all(w['idle_hours'] is not None and w['idle_hours'] >= rule['after_hours']
               and (not rule['include'] or matches(rule['include'], w))
               and not matches(rule['exclude'], w) for w in members):
            return rule
    return None


def simulate(before, config):
    after = deepcopy(before)
    spaces = after['workspaces']
    names = list(spaces)
    limit = len(names) - config['reserve_bottom']
    # An explicitly parked workspace is a boundary, never something to cross.
    limit = min([limit] + [names.index(ws) for ws in config.get('protected_workspaces', []) if ws in names])
    if config['reserve_bottom'] < 0:
        raise ValueError('negative workspace reservation')
    for r in config['rule']:
        if r['direction'] not in ('left', 'right', 'up', 'down') or r['after_hours'] <= 0:
            raise ValueError(f'invalid rule {r}')
        if r['direction'] in ('up', 'down') and r['stop_at'] < 1:
            raise ValueError('stop_at is 1-based')
        for p in r['include'] + r['exclude']:
            re.compile(p)
    moves = []

    def relocate(stack, src, dst, target):
        cols = spaces[src]
        i = cols.index(stack)
        if src == dst and i == target:
            return
        moves.append(dict(stack=stack[:], source=src, destination=dst, ordinal=i,
                          left=cols[i-1][:] if i else None,
                          right=cols[i+1][:] if i+1 < len(cols) else None))
        cols.pop(i)
        spaces[dst].insert(target, stack)

    def rule(stack):
        return classify(stack, before, config['rule']) or {}

    allowed = names[:max(0, limit)]
    for idx, src in enumerate(allowed, 1):
        for stack in before['workspaces'][src]:
            r = rule(stack)
            direction = r.get('direction')
            if direction in ('up', 'down'):
                stop = min(r['stop_at'], limit)
                if (direction == 'down' and idx < stop) or (direction == 'up' and idx > stop):
                    dst = names[stop - 1]
                    relocate(stack, src, dst, len(spaces[dst]))
    for src in allowed:
        # Insert each candidate at its final index. Processing left candidates
        # forward and right candidates backward leaves each group's order intact.
        for direction in ('left', 'right'):
            cols = spaces[src]
            ordered = cols[:] if direction == 'left' else cols[::-1]
            for n, stack in enumerate(c for c in ordered if rule(c).get('direction') == direction):
                relocate(stack, src, src, n if direction == 'left' else len(cols)-1-n)
    return {'before': before, 'after': after, 'moves': moves}


def undo(receipt, current):
    """Reverse the recorded steps on a copy, preserving unrelated columns."""
    if current['instance'] != receipt['before']['instance'] or current['output'] != receipt['before']['output']:
        raise ValueError('desktop identity changed')
    restored = deepcopy(current)
    spaces = restored['workspaces']
    for m in reversed(receipt['moves']):
        stack, src, dst = m['stack'], m['source'], m['destination']
        if src not in spaces or stack not in spaces.get(dst, []):
            raise ValueError(f'cannot locate intact stack {stack} or original workspace')
        spaces[dst].remove(stack)
        cols = spaces[src]
        if m['left'] in cols:
            i = cols.index(m['left']) + 1
        elif m['right'] in cols:
            i = cols.index(m['right'])
        else:
            i = min(m['ordinal'], len(cols))
        cols.insert(i, stack)
    return restored


def main():
    here = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--desktop', type=Path, default=here/'desktop.json')
    parser.add_argument('--rules', type=Path, default=here/'rules.toml')
    parser.add_argument('--countdown', action='store_true', help='show the Wayland rehearsal overlay')
    parser.add_argument('--undo', metavar='RECEIPT', type=Path, help='use --desktop as the current map')
    args = parser.parse_args()
    desktop = json.loads(args.desktop.read_text())
    if args.undo:
        result = undo(json.loads(args.undo.read_text()), desktop)
    else:
        config = tomllib.loads(args.rules.read_text())
        result = simulate(desktop, config)
        if args.countdown and result['moves']:
            from countdown import confirm
            if not confirm(config.get('countdown_seconds', 3), len(result['moves'])):
                raise SystemExit('Rehearsal cancelled')
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
