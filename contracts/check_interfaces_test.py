#!/usr/bin/env python3
"""The interface declaration's shape and its expand/contract change rules."""
import copy
import importlib.util
import json
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('check_interfaces', ROOT / 'contracts/check_interfaces.py')
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)

SUMMARY = 'Studio sends requests to the agent harness.'


def declaration(serves=(1, 1), speaks=1, consumers=True):
    return {'schema_version': 1, 'components': ['agent', 'studio'], 'interfaces': {
        'agent-harness': {'summary': SUMMARY, 'provider': 'agent', 'serves': {'min': serves[0], 'max': serves[1]},
                          'consumers': {'studio': {'speaks': speaks}} if consumers else {}},
        'signals-api': {'summary': SUMMARY, 'provider': 'signals', 'consumers': {'studio': {'speaks': 1}}}}}


def parsed(value):
    return checker.parse(json.dumps(value))


class DeclarationTests(unittest.TestCase):
    def test_the_repository_declaration_passes_every_rule(self):
        checker.check('HEAD')  # Raises on a broken rule; without git history only the shape is checked.

    def test_every_declared_interface_starts_or_stays_within_its_range(self):
        value = parsed(json.loads((ROOT / checker.DECLARATION).read_text()))
        for key, row in value['interfaces'].items():
            for consumer, spoken in row['consumers'].items():
                if 'serves' in row:
                    self.assertTrue(row['serves']['min'] <= spoken['speaks'] <= row['serves']['max'], key + ' ' + consumer)

    def test_shape_is_exact(self):
        cases = {
            'unknown field': lambda value: value['interfaces']['agent-harness'].update(extra=1),
            'speaks outside serves': lambda value: value['interfaces']['agent-harness']['consumers']['studio'].update(speaks=2),
            'min above max': lambda value: value['interfaces']['agent-harness'].update(serves={'min': 2, 'max': 1}),
            'level zero': lambda value: value['interfaces']['agent-harness'].update(serves={'min': 0, 'max': 1}),
            'boolean level': lambda value: value['interfaces']['agent-harness'].update(serves={'min': True, 'max': 1}),
            'local provider without serves': lambda value: value['interfaces']['agent-harness'].pop('serves'),
            'other repository provider with serves': lambda value: value['interfaces']['signals-api'].update(
                serves={'min': 1, 'max': 1}),
            'consumer built elsewhere': lambda value: value['interfaces']['agent-harness']['consumers'].update(
                signals={'speaks': 1}),
            'self consumer': lambda value: value['interfaces']['agent-harness']['consumers'].update(agent={'speaks': 1}),
            'unsorted components': lambda value: value.update(components=['studio', 'agent']),
        }
        for label, change in cases.items():
            value = declaration()
            change(value)
            with self.subTest(label), self.assertRaises(checker.Invalid):
                parsed(value)
        with self.assertRaisesRegex(checker.Invalid, 'Duplicate key'):
            checker.parse('{"schema_version": 1, "schema_version": 1, "components": ["a"], "interfaces": {}}')

    def test_components_are_published_track_components(self):
        known = {'agent', 'studio', 'signals'}
        checker.check_names(parsed(declaration()), known)
        with self.assertRaisesRegex(checker.Invalid, 'Not a track component.*signals'):
            checker.check_names(parsed(declaration()), known - {'signals'})

    def test_sandbox_contract_files_match_the_declaration(self):
        value = {'schema_version': 1, 'components': ['agent', 'delivery-threads'], 'interfaces': {
            'sandbox-contract': {'summary': SUMMARY, 'provider': 'delivery-threads', 'serves': {'min': 1, 'max': 2},
                                 'consumers': {'agent': {'speaks': 1}}}}}
        files = {checker.LEGACY['serves']: '2\n', checker.LEGACY['speaks']: '1\n'}
        checker.check_sandbox_contract(parsed(value), files.get)
        with self.assertRaisesRegex(checker.Invalid, 'apps/agent/sandbox/contract says 2'):
            checker.check_sandbox_contract(parsed(value), {**files, checker.LEGACY['speaks']: '2\n'}.get)
        with self.assertRaisesRegex(checker.Invalid, 'must hold the sandbox contract level'):
            checker.check_sandbox_contract(parsed(value), {}.get)


class ChangeTests(unittest.TestCase):
    def change(self, base, head):
        checker.check_change(None if base is None else parsed(base), parsed(head))

    def test_first_declaration_starts_every_interface_at_level_one(self):
        self.change(None, declaration())
        with self.assertRaisesRegex(checker.Invalid, 'starts at level 1'):
            self.change(None, declaration(serves=(1, 2), speaks=2))

    def test_expand_then_move_then_contract_is_three_changes(self):
        expanded, moved, contracted = declaration((1, 2)), declaration((1, 2), 2), declaration((2, 2), 2)
        self.change(declaration(), expanded)
        self.change(expanded, moved)
        self.change(moved, contracted)

    def test_min_and_max_never_rise_in_one_change(self):
        with self.assertRaisesRegex(checker.Invalid, 'never both'):
            self.change(declaration((1, 2), 2), declaration((2, 3), 2))

    def test_speaks_rises_only_after_the_max_landed(self):
        with self.assertRaisesRegex(checker.Invalid, 'raise max first'):
            self.change(declaration(), declaration((1, 2), 2))

    def test_min_rises_only_after_every_consumer_moved(self):
        with self.assertRaisesRegex(checker.Invalid, 'move every consumer first'):
            self.change(declaration((1, 2)), declaration((2, 2), 2))

    def test_levels_never_go_down_and_providers_never_change(self):
        with self.assertRaisesRegex(checker.Invalid, 'never go down'):
            self.change(declaration((1, 2)), declaration((1, 1)))
        with self.assertRaisesRegex(checker.Invalid, 'speaks never goes down'):
            self.change(declaration((1, 2), 2), declaration((1, 2), 1))
        moved = declaration()
        moved['interfaces']['signals-api']['provider'] = 'clickstack'
        with self.assertRaisesRegex(checker.Invalid, 'provider cannot change'):
            self.change(declaration(), moved)

    def test_a_new_interface_is_added_before_anything_speaks_it(self):
        base = declaration()
        added = copy.deepcopy(base)
        added['interfaces']['agent-tools'] = {'summary': SUMMARY, 'provider': 'agent',
                                              'serves': {'min': 1, 'max': 1}, 'consumers': {}}
        self.change(base, added)
        spoken = copy.deepcopy(added)
        spoken['interfaces']['agent-tools']['consumers'] = {'studio': {'speaks': 1}}
        self.change(added, spoken)
        with self.assertRaisesRegex(checker.Invalid, 'add the interface first'):
            self.change(base, spoken)

    def test_an_interface_is_removed_only_after_its_consumers(self):
        base = declaration()
        removed = copy.deepcopy(base)
        del removed['interfaces']['agent-harness']
        with self.assertRaisesRegex(checker.Invalid, 'remove its consumers first'):
            self.change(base, removed)
        self.change(declaration(consumers=False), removed)


if __name__ == '__main__':
    unittest.main()
