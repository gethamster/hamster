"""Whether an installation can roll a Studio release back to the Studio before it.

The same rules as the release build's copy in oss-sre (scripts/studio_rollback.py); the
migration guard applies them before a migration merges.

An update can fail after the new Studio has migrated the database; the updater then
starts the previous Studio again over that database. The release build decides from
source, never from a person, whether that is safe, and signs the answer as the
release's `backward_compatible`:

- No new Studio migration: safe.
- New migrations, but the previous Studio refuses a database a newer Studio migrated
  (it predates TOLERANT_COMMIT): not safe.
- New migrations that are not all additive: not safe. A migration that drops, renames
  or narrows a table, column, constraint, type or enum value an older Studio still
  reads breaks it. Only statements recognised as additive pass; anything else counts
  as not safe.
"""
import re
import subprocess

MIGRATIONS = 'apps/studio/server/crates/studio-db/migrations'
# Studio's auto mode starts over a database a newer Studio migrated from this commit on.
TOLERANT_COMMIT = '28522be1eb6b45265661212d888bc33a307bbfb4'

_IDENT = r'(?:"[^"]+"|[A-Za-z_][\w$]*)(?:\.(?:"[^"]+"|[A-Za-z_][\w$]*))?'
_ADDITIVE = [
    re.compile(r'CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?' + _IDENT + r'\s*\(', re.I | re.S),
    re.compile(r'CREATE\s+(?:UNIQUE\s+)?INDEX\s+(?:CONCURRENTLY\s+)?(?:IF\s+NOT\s+EXISTS\s+)?' + _IDENT
               + r'\s+ON\s', re.I | re.S),
    re.compile(r'CREATE\s+TYPE\s+' + _IDENT + r'\s+AS\s+ENUM\s*\(', re.I | re.S),
    re.compile(r'CREATE\s+SEQUENCE\s', re.I),
    re.compile(r'ALTER\s+TYPE\s+' + _IDENT + r'\s+ADD\s+VALUE\s', re.I | re.S),
    re.compile(r'COMMENT\s+ON\s', re.I),
    re.compile(r'INSERT\s+INTO\s', re.I),
]
# One ALTER TABLE action that adds a column an older Studio can ignore: nullable, or
# with a default, so the older Studio's inserts still succeed.
_ADD_COLUMN = re.compile(r'ADD\s+(?:COLUMN\s+)?(?:IF\s+NOT\s+EXISTS\s+)?' + _IDENT + r'\s+(?P<rest>.*)', re.I | re.S)


def statements(sql):
    """SQL statements without comments, split on semicolons outside quotes and dollar quotes."""
    out, current, i = [], [], 0
    while i < len(sql):
        if sql.startswith('--', i):
            i = sql.find('\n', i)
            i = len(sql) if i < 0 else i
            continue
        if sql.startswith('/*', i):
            end = sql.find('*/', i + 2)
            i = len(sql) if end < 0 else end + 2
            continue
        char = sql[i]
        if char in "'\"":
            end = i + 1
            while end < len(sql) and not (sql[end] == char and sql[end + 1:end + 2] != char):
                end += 2 if sql[end] == char else 1
            current.append(sql[i:end + 1])
            i = end + 1
            continue
        dollar = re.match(r'\$[A-Za-z_]*\$', sql[i:])
        if dollar:
            end = sql.find(dollar.group(0), i + len(dollar.group(0)))
            end = len(sql) if end < 0 else end + len(dollar.group(0))
            current.append(sql[i:end])
            i = end
            continue
        if char == ';':
            out.append(''.join(current).strip())
            current = []
        else:
            current.append(char)
        i += 1
    out.append(''.join(current).strip())
    return [statement for statement in out if statement]


def _add_column_is_additive(action):
    match = _ADD_COLUMN.fullmatch(action.strip())
    if not match or re.match(r'(?:CONSTRAINT|PRIMARY|UNIQUE|FOREIGN|CHECK|EXCLUDE)\b',
                             action.strip()[3:].strip(), re.I):
        return False
    rest = match.group('rest')
    return not re.search(r'\bNOT\s+NULL\b', rest, re.I) or re.search(r'\bDEFAULT\b', rest, re.I) is not None


def _top_level_commas(text):
    parts, depth, current = [], 0, []
    for char in text:
        depth += char == '('
        depth -= char == ')'
        if char == ',' and depth == 0:
            parts.append(''.join(current))
            current = []
        else:
            current.append(char)
    parts.append(''.join(current))
    return parts


def unsafe_statement(statement):
    """Why STATEMENT can break an older Studio reading the database, or None when additive."""
    if any(pattern.match(statement) for pattern in _ADDITIVE):
        return None
    alter = re.match(r'ALTER\s+TABLE\s+(?:IF\s+EXISTS\s+)?(?:ONLY\s+)?' + _IDENT + r'\s+(?P<actions>.*)',
                     statement, re.I | re.S)
    if alter and all(_add_column_is_additive(action) for action in _top_level_commas(alter.group('actions'))):
        return None
    return 'not recognised as additive: ' + ' '.join(statement.split())[:160]


def _git(repository, *args):
    return subprocess.run(['git', '-C', str(repository), *args], check=True, capture_output=True, text=True).stdout


def _is_ancestor(repository, ancestor, commit):
    return subprocess.run(['git', '-C', str(repository), 'merge-base', '--is-ancestor', ancestor, commit],
                          capture_output=True).returncode == 0


def migrations(repository, commit):
    listing = _git(repository, 'ls-tree', '--name-only', commit + ':' + MIGRATIONS)
    return {name for name in listing.split() if name.endswith('.sql')}


_DROP_CONSTRAINT = re.compile(r'ALTER\s+TABLE\s+(?:IF\s+EXISTS\s+)?(?:ONLY\s+)?(?P<table>' + _IDENT
                              + r')\s+DROP\s+CONSTRAINT\s+(?:IF\s+EXISTS\s+)?(?P<name>' + _IDENT + r')\s*$', re.I | re.S)
_ADD_CHECK = re.compile(r'ALTER\s+TABLE\s+(?:IF\s+EXISTS\s+)?(?:ONLY\s+)?(?P<table>' + _IDENT
                        + r')\s+ADD\s+CONSTRAINT\s+(?P<name>' + _IDENT + r')\s+(?P<check>CHECK\s*\(.*\))'
                        + r'(?:\s+NOT\s+VALID)?\s*$', re.I | re.S)
_IN_LIST = re.compile(r"CHECK\s*\(\s*\(?\s*(?P<column>" + _IDENT + r")\s*\)?\s+IN\s*\((?P<values>\s*'[^']*'(?:\s*,\s*'[^']*')*\s*)\)\s*\)\s*$",
                      re.I | re.S)


def _allowed(check):
    """(column, allowed values) of a `CHECK (column IN ('a', 'b'))`, else None."""
    match = _IN_LIST.match(check.strip())
    if not match:
        return None
    return match.group('column').lower(), set(re.findall(r"'([^']*)'", match.group('values')))


def _previous_check(history, table, name):
    """The allowed values the previous Studio's schema gives constraint NAME on TABLE.

    Looks at the last definition in its migrations: a named `ADD CONSTRAINT`, or a column's
    inline check, which PostgreSQL names `<table>_<column>_check`.
    """
    found = None
    for statement in history:
        added = _ADD_CHECK.match(statement)
        if added and added.group('table').lower() == table and added.group('name').lower() == name:
            found = _allowed(added.group('check'))
        create = re.match(r'CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?(?P<table>' + _IDENT + r')\s*\((?P<body>.*)\)\s*$',
                          statement, re.I | re.S)
        if create and create.group('table').lower() == table:
            for column in _top_level_commas(create.group('body')):
                inline = re.match(r'\s*(?P<column>' + _IDENT + r')\s+.*?(?P<check>CHECK\s*\(.*\))\s*$', column, re.I | re.S)
                if inline and table + '_' + inline.group('column').lower() + '_check' == name:
                    found = _allowed(inline.group('check'))
    return found


# A new binding may extend an existing CHECK with a null-safe disjunction.
# Limit it to comparisons of columns and JSON fields with string literals.
_FIELD = r"[a-z_][a-z_0-9]*"
_LITERAL = r"'[a-zA-Z0-9_.-]+'"
_LEFT = rf"(?:{_FIELD}(?:->>{_LITERAL})?|jsonb_typeof\({_FIELD}->{_LITERAL}\))"
_EQUAL = rf"{_LEFT}\s*=\s*{_LITERAL}"
_EXTRA_CASE = re.compile(rf"\s+OR\s+COALESCE\(\({_EQUAL}(?:\s+AND\s+{_EQUAL})*\),\s*false\)\s*\)")


def _extends_check(history, table, name, after):
    """Keep the entire old expression byte for byte and add only an OR case."""
    for statement in reversed(history):
        prior = _ADD_CHECK.match(statement) or _DROP_CONSTRAINT.match(statement)
        if prior and (prior['table'].lower(), prior['name'].lower()) == (table, name):
            if 'check' not in prior.groupdict():
                return False
            prefix = prior['check'][:-1].rstrip()
            return after.startswith(prefix) and _EXTRA_CASE.fullmatch(after[len(prefix):]) is not None
    return False


def unsafe_statements(statements_, history):
    """Reasons the statements of one migration can break the previous Studio.

    A check constraint dropped and added again under its own name is additive when both are
    `column IN (...)` lists and the new list keeps every value the previous schema allowed:
    rows the previous Studio wrote, and anything it writes, still pass. A named CHECK
    that preserves its entire expression and adds one alternative also widens it.
    """
    reasons, index = [], 0
    while index < len(statements_):
        statement = statements_[index]
        drop = _DROP_CONSTRAINT.match(statement)
        add = _ADD_CHECK.match(statements_[index + 1]) if drop and index + 1 < len(statements_) else None
        if add and (add.group('table').lower(), add.group('name').lower()) == (drop.group('table').lower(), drop.group('name').lower()):
            before = _previous_check(history, drop.group('table').lower(), drop.group('name').lower())
            after = _allowed(add.group('check'))
            if ((before and after and before[0] == after[0] and before[1] <= after[1])
                    or _extends_check(history, drop['table'].lower(), drop['name'].lower(), add['check'])):
                index += 2
                continue
        reason = unsafe_statement(statement)
        if reason:
            reasons.append(reason)
        index += 1
    return reasons


def classify(repository, previous_commit, commit, tolerant_commit=TOLERANT_COMMIT):
    """(rollback_safe, reasons) for rolling Studio COMMIT back to PREVIOUS_COMMIT."""
    if previous_commit == commit:
        return True, []
    added = sorted(migrations(repository, commit) - migrations(repository, previous_commit))
    if not added:
        return True, []
    reasons = []
    if not _is_ancestor(repository, tolerant_commit, previous_commit):
        reasons.append('the previous Studio refuses a database with migrations it does not know')
    history = [statement for old in sorted(migrations(repository, previous_commit))
               for statement in statements(_git(repository, 'show', previous_commit + ':' + MIGRATIONS + '/' + old))]
    for name in added:
        sql = _git(repository, 'show', commit + ':' + MIGRATIONS + '/' + name)
        reasons.extend(name + ' ' + reason for reason in unsafe_statements(statements(sql), history))
    return not reasons, reasons
