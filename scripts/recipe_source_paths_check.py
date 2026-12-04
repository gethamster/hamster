#!/usr/bin/env python3
"""Fail when a managed recipe's `source_paths` would make Releases refuse it.

Releases fingerprints a recipe's `source_paths` to decide whether a commit
needs a new build. It accepts at most 32 relative literal paths. A recipe that
breaks a rule queues no build at all, so check every recipe before it merges.
"""

import json
import sys
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
MAX_SOURCE_PATHS = 32
FORBIDDEN = set(':*?[\\')


def literal(path):
    if not isinstance(path, str) or not path or len(path) > 1024:
        return False
    if any(c in FORBIDDEN or not c.isprintable() for c in path):
        return False
    parts = PurePosixPath(path).parts
    return (
        not path.startswith('/')
        and all(part not in ('', '.', '..', '.git') for part in parts)
    )


def problems(recipe_path):
    try:
        recipe = json.loads(recipe_path.read_text())
    except (OSError, json.JSONDecodeError) as error:
        return [f'cannot read the recipe: {error}']
    if not isinstance(recipe, dict) or 'source_paths' not in recipe:
        return []
    paths = recipe['source_paths']
    if not isinstance(paths, list):
        return ['`source_paths` must be a list of strings']
    found = []
    if len(paths) > MAX_SOURCE_PATHS:
        found.append(
            f'`source_paths` lists {len(paths)} entries and Releases accepts at most '
            f'{MAX_SOURCE_PATHS}; list a directory instead of several entries inside it'
        )
    found.extend(
        f'`source_paths` entry {index} ({path!r}) is not a relative literal path'
        for index, path in enumerate(paths, 1)
        if not literal(path)
    )
    return found


def recipes(root):
    yield from sorted((root / '.dagger').glob('*.json'))
    release = root / 'release.json'
    if release.exists():
        yield release


def main():
    failed = False
    for recipe_path in recipes(ROOT):
        for problem in problems(recipe_path):
            failed = True
            print(f'{recipe_path.relative_to(ROOT)}: {problem}', file=sys.stderr)
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
