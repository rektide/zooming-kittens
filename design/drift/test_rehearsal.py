import itertools
import json
from pathlib import Path
import tomllib
import unittest
from copy import deepcopy

from capture import idle_hours
from rehearse import simulate, undo


class Rehearsal(unittest.TestCase):
    def setUp(self):
        folder = Path(__file__).parent
        self.map = json.loads((folder/'desktop.json').read_text())
        self.rules = tomllib.loads((folder/'rules.toml').read_text())

    def test_permutations_converge_and_undo(self):
        for cols in itertools.permutations(self.map['workspaces']['desk']):
            self.map['workspaces']['desk'] = list(cols)
            receipt = simulate(self.map, self.rules)
            self.assertEqual(undo(receipt, receipt['after']), self.map)
            self.assertEqual(simulate(receipt['after'], self.rules)['moves'], [])
            self.assertEqual(receipt['after']['workspaces']['later'], [['paper']])
            self.assertEqual(receipt['after']['workspaces']['manual'], [['parked']])
            self.assertEqual(receipt['after']['workspaces']['desk'][-2:],
                             [s for s in cols if s[0] in ('news', 'notes')])

    def test_undo_with_new_column_and_missing_anchor(self):
        self.rules['rule'] = [dict(self.rules['rule'][1], include=['^browser$'])]
        receipt = simulate(self.map, self.rules)
        changed = deepcopy(receipt['after'])
        desk = changed['workspaces']['desk']
        desk.remove(['paper'])  # original left neighbor disappeared
        desk.insert(0, ['new'])
        restored = undo(receipt, changed)['workspaces']['desk']
        self.assertEqual(restored, [['new'], ['notes','shell'], ['editor'], ['news'], ['call']])
        desk.remove(['news'])
        with self.assertRaises(ValueError):
            undo(receipt, changed)

    def test_unknown_member_and_identity_barrier(self):
        self.map['windows']['shell']['idle_hours'] = None
        self.rules['protected_workspaces'] = ['reference']
        receipt = simulate(self.map, self.rules)
        self.assertNotIn(['notes', 'shell'], [m['stack'] for m in receipt['moves']])
        self.assertEqual(receipt['after']['workspaces']['later'], [])

    def test_long_focus_is_not_idle_time(self):
        rows = [dict(event=kind, event_mono_ms=t*3_600_000, window_id=w, seq=i, epoch=1)
                for i, (kind,t,w) in enumerate([
                    ('source.ready',0,None), ('activity.accepted',0,'a'),
                    ('activity.accepted',10,'b'), ('activity.metadata',11,'b')], 1)]
        self.assertEqual(idle_hours(rows), {'a': 1})
        self.assertEqual(idle_hours(rows + [dict(rows[-1], seq=6)]), {})
