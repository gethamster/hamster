#!/usr/bin/env python3
"""Check contracts/interfaces.json: its shape, and that a change to it is expand/contract.

The file declares each interface one separately released component serves to another:

    {
      "schema_version": 1,
      "components": ["studio", ...],
      "interfaces": {
        "<interface>": {
          "summary": "what crosses this edge",
          "provider": "<component>",
          "serves": {"min": 1, "max": 1},
          "consumers": {"<component>": {"speaks": 1}}
        }
      }
    }

`components` names the components this repository builds: the file is their
declaration. `serves` is the range of levels the provider accepts and is present
exactly when the provider is one of them; another repository's provider declares its
own range. `speaks` is the one level a consumer sends. A release set is compatible
when every consumer's `speaks` is inside its provider's `serves`. Release assembly
(oss-sre `scripts/interfaces.py`) reads this file at each component's pinned source
commit, so a level describes the code of that commit.

A change (BASE to the working tree) must leave old and new builds able to run
together:

- levels never go down, and a provider never changes;
- one change does not raise both `min` and `max` of an interface;
- a `speaks` is never above the `max` BASE already declares (the provider goes first);
- a `min` is never above a `speaks` BASE already declares (the consumers go first);
- a new interface with a provider built here starts at level 1 without consumers.
"""
import argparse
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
DECLARATION = 'contracts/interfaces.json'
CATALOG = 'distribution/tracks.json'
# Published track components the repository's catalog snapshot does not list yet.
PUBLISHED_ONLY = {'delivery-threads'}
# The sandbox contract's older declarations, which oss-sre's thread image guard reads.
SANDBOX_CONTRACT = 'sandbox-contract'
LEGACY = {'serves': 'sandboxes/environments/contract', 'speaks': 'apps/agent/sandbox/contract'}
LEVEL_LIMIT = 9999


class Invalid(ValueError):
    """The declaration, or the change to it, breaks a rule."""


def require(condition, message):
    if not condition:
        raise Invalid(message)


def level(value, label):
    require(type(value) is int and 1 <= value <= LEVEL_LIMIT, label + ' must be a whole level from 1')
    return value


def name(value, label):
    require(isinstance(value, str) and value and value == value.lower()
            and all(part.isalnum() for part in value.split('-')), label + ' must be a lowercase-hyphen name')
    return value


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, 'Duplicate key ' + key)
        result[key] = value
    return result


def parse(text):
    """The declaration TEXT holds, with its exact shape checked."""
    try:
        value = json.loads(text, object_pairs_hook=unique)
    except json.JSONDecodeError as error:
        raise Invalid('Interface declaration is not JSON: ' + str(error)) from error
    require(isinstance(value, dict) and set(value) == {'schema_version', 'components', 'interfaces'}
            and type(value['schema_version']) is int and value['schema_version'] == 1,
            'Interface declaration needs schema_version 1, components and interfaces')
    components = value['components']
    require(isinstance(components, list) and components and len(components) == len(set(components))
            and components == sorted(components), 'components must be a sorted list without repeats')
    for component in components:
        name(component, 'Component')
    require(isinstance(value['interfaces'], dict) and value['interfaces'], 'interfaces must name at least one interface')
    for key, row in value['interfaces'].items():
        name(key, 'Interface ' + str(key))
        require(isinstance(row, dict) and {'summary', 'provider', 'consumers'} <= set(row)
                <= {'summary', 'provider', 'serves', 'consumers'},
                key + ' takes summary, provider, consumers and, for a provider built here, serves')
        require(isinstance(row['summary'], str) and 20 <= len(row['summary']) <= 400, key + ' needs a one-line summary')
        provider = name(row['provider'], key + ' provider')
        require(('serves' in row) == (provider in components),
                key + ': serves is declared exactly when ' + provider + ' is built from this repository')
        if 'serves' in row:
            serves = row['serves']
            require(isinstance(serves, dict) and set(serves) == {'min', 'max'}, key + ' serves takes min and max')
            require(level(serves['min'], key + ' min') <= level(serves['max'], key + ' max'),
                    key + ' serves min above max')
        require(isinstance(row['consumers'], dict), key + ' consumers must be an object')
        for consumer, spoken in row['consumers'].items():
            name(consumer, key + ' consumer')
            require(consumer in components, key + ': consumer ' + consumer + ' is not built from this repository')
            require(consumer != provider, key + ': ' + consumer + ' cannot consume its own interface')
            require(isinstance(spoken, dict) and set(spoken) == {'speaks'}, key + ' consumer ' + consumer + ' takes speaks')
            speaks = level(spoken['speaks'], key + ' ' + consumer + ' speaks')
            if 'serves' in row:
                require(row['serves']['min'] <= speaks <= row['serves']['max'],
                        f'{key}: {consumer} speaks {speaks}, outside the declared '
                        f'{row["serves"]["min"]} to {row["serves"]["max"]}')
    return value


def known_components(catalog):
    return {component for entry in catalog['tracks'].values() for component in entry['components']} | PUBLISHED_ONLY


def check_names(value, known):
    """Every component is one release tracks publish under that name."""
    named = set(value['components'])
    for row in value['interfaces'].values():
        named |= {row['provider'], *row['consumers']}
    unknown = sorted(named - known)
    require(not unknown, 'Not a track component in ' + CATALOG + ': ' + ', '.join(unknown))


def check_sandbox_contract(value, read):
    """The sandbox contract's two older files say the same as the declaration.

    oss-sre's thread image guard still reads them at a pinned commit, so they stay
    and must not drift from the levels declared here."""
    row = value['interfaces'].get(SANDBOX_CONTRACT)
    require(row is not None and 'serves' in row and 'agent' in row['consumers'],
            SANDBOX_CONTRACT + ' must declare what the images serve and the agent speaks')
    for field, path in LEGACY.items():
        text = read(path)
        require(text is not None and text.strip().isdigit(), path + ' must hold the sandbox contract level')
        declared = row['serves']['max'] if field == 'serves' else row['consumers']['agent']['speaks']
        require(int(text) == declared,
                f'{path} says {int(text)}, {DECLARATION} says {declared}: change both together')


def check_change(base, head):
    """HEAD follows expand/contract from BASE (None: the file is new)."""
    for key, row in head['interfaces'].items():
        before = base['interfaces'].get(key) if base else None
        if before is None:
            if 'serves' in row:
                require(row['serves'] == {'min': 1, 'max': 1}, key + ': a new interface starts at level 1')
                require(base is None or not row['consumers'],
                        key + ': add the interface first; a consumer speaks it in a later change, '
                        'after the provider is published')
            require(all(spoken['speaks'] == 1 for spoken in row['consumers'].values()),
                    key + ': a new interface starts at level 1')
            continue
        require(row['provider'] == before['provider'],
                key + ': the provider cannot change; declare a new interface instead')
        old, new = before.get('serves'), row.get('serves')
        if old and new:
            require(new['min'] >= old['min'] and new['max'] >= old['max'], key + ': levels never go down')
            require(not (new['min'] > old['min'] and new['max'] > old['max']),
                    key + ': raise max in one change and min in a later one, never both')
            for consumer, spoken in before['consumers'].items():
                require(new['min'] <= spoken['speaks'],
                        f'{key}: min {new["min"]} is above the level {consumer} speaks ({spoken["speaks"]}); '
                        'move every consumer first, then remove the old level one release later')
        for consumer, spoken in row['consumers'].items():
            prior = before['consumers'].get(consumer)
            require(prior is None or spoken['speaks'] >= prior['speaks'], f'{key}: {consumer} speaks never goes down')
            if old:
                require(spoken['speaks'] <= old['max'],
                        f'{key}: {consumer} speaks {spoken["speaks"]} but the provider max was {old["max"]}; '
                        'raise max first, and raise speaks only after that provider is published')
    for key, before in (base['interfaces'] if base else {}).items():
        require(key in head['interfaces'] or not before['consumers'],
                key + ': remove its consumers first, and the interface in a later change')


def git(*args):
    return subprocess.run(['git', '-C', str(ROOT), *args], capture_output=True, text=True)


def base_text(reference):
    """The declaration at REFERENCE's merge base with the working tree: (found, text or None)."""
    merge = git('merge-base', 'HEAD', reference)
    if merge.returncode != 0:
        return False, None
    shown = git('show', merge.stdout.strip() + ':' + DECLARATION)
    return True, shown.stdout if shown.returncode == 0 else None


def read_file(path):
    try:
        return (ROOT / path).read_text()
    except OSError:
        return None


def parse_base(text):
    """The base declaration; a base that breaks a text rule (such as a long summary) is still compared."""
    try:
        return parse(text)
    except Invalid:
        return json.loads(text)


def check(base_reference='origin/main'):
    """Every rule; returns a note when the change rules could not run."""
    head = parse((ROOT / DECLARATION).read_text())
    check_names(head, known_components(json.loads((ROOT / CATALOG).read_text())))
    check_sandbox_contract(head, read_file)
    found, text = base_text(base_reference)
    if not found:
        return 'Only the declaration was checked: no ' + base_reference + ' history to compare a change with'
    check_change(parse_base(text) if text is not None else None, head)
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--base', default='origin/main', help='the ref whose merge base the change is compared with')
    args = parser.parse_args(argv)
    try:
        note = check(args.base)
    except Invalid as error:
        print(f'{DECLARATION}: {error}', file=sys.stderr)
        print('See .agents/skills/interface-compatibility/SKILL.md', file=sys.stderr)
        return 1
    if note:
        print(note, file=sys.stderr)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
