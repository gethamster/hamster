"""Conservative production-prefix comparison for an existing Rust test footer."""
import re

FOOTER = re.compile(r'(?m)^#\[cfg\(test\)\]\s*mod tests\s*\{')
RAW = re.compile(r'(?:br|r)(#*)"')
CHAR = re.compile(r"'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'")


def skip_literal(source, index):
    if source.startswith('//', index):
        end = source.find('\n', index)
        return len(source) if end < 0 else end + 1
    if source.startswith('/*', index):
        depth, index = 1, index + 2
        while index < len(source) and depth:
            if source.startswith('/*', index):
                depth, index = depth + 1, index + 2
            elif source.startswith('*/', index):
                depth, index = depth - 1, index + 2
            else:
                index += 1
        if depth:
            raise ValueError('Unterminated Rust comment in test footer')
        return index
    raw = RAW.match(source, index)
    if raw:
        end = source.find('"' + raw[1], raw.end())
        if end < 0:
            raise ValueError('Unterminated Rust raw string in test footer')
        return end + 1 + len(raw[1])
    char = CHAR.match(source, index)
    if char:
        return char.end()
    if source[index] == '"':
        index += 1
        while index < len(source):
            if source[index] == '\\':
                index += 2
            elif source[index] == '"':
                return index + 1
            else:
                index += 1
        raise ValueError('Unterminated Rust string in test footer')
    return index


def production_prefix(source):
    """Exclude only a balanced final `cfg(test) mod tests`, never later code."""
    if len(source.encode()) > 2 * 1024**2:
        raise ValueError('Rust source exceeds the comparison bound')
    matches = list(FOOTER.finditer(source))
    if not matches:
        return source.strip()
    if len(matches) != 1:
        raise ValueError('Rust test footer is ambiguous')
    footer = matches[0]
    # An attribute-like line inside a comment, string, or function is not a
    # module boundary and cannot authorize excluding subsequent production.
    depth, index = 0, 0
    while index < footer.start():
        end = skip_literal(source, index)
        if end > footer.start():
            raise ValueError('Rust test footer is inside a literal or comment')
        if end != index:
            index = end
            continue
        if source[index] == '{':
            depth += 1
        elif source[index] == '}':
            depth -= 1
        index += 1
    if depth != 0:
        raise ValueError('Rust test footer is not a top-level module')
    depth, index = 1, footer.end()
    while index < len(source):
        end = skip_literal(source, index)
        if end != index:
            index = end
            continue
        if source[index] == '{':
            depth += 1
        elif source[index] == '}':
            depth -= 1
            if depth == 0:
                if source[index + 1:].strip():
                    raise ValueError('Production code follows the Rust test module')
                return source[:footer.start()].strip()
        index += 1
    raise ValueError('Rust test footer is unbalanced')
