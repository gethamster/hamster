#!/usr/bin/env python3
"""Compatibility command for component-owned foundry account pool setup."""
import argparse
import json
from pathlib import Path
import local_stack


def activate(state: Path) -> dict:
    return local_stack.native_setup('foundry', state, 'account-pool')


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--state-dir', type=Path, required=True)
    print(json.dumps(activate(parser.parse_args().state_dir)))


if __name__ == '__main__':
    main()
