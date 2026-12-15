#!/usr/bin/env python3
"""Check for existing MCP registrations without changing configuration."""

import json
import os
import re
import sys


TOKEN = re.compile(r'"(?:\\.|[^"\\])*"|//[^\r\n]*|/\*[\s\S]*?\*/')
TRAILING = re.compile(r'"(?:\\.|[^"\\])*"|,(?=\s*[}\]])')


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate key in configuration")
        result[key] = value
    return result


def parse_jsonc(text):
    text = TOKEN.sub(lambda match: match.group() if match.group().startswith('"') else ' ', text)
    text = TRAILING.sub(lambda match: '' if match.group() == ',' else match.group(), text)
    return json.loads(text, object_pairs_hook=unique_object)


def opencode_has_entry(directory):
    if not os.path.isabs(directory):
        raise ValueError("invalid OpenCode config directory")
    try:
        os.stat(directory)
    except FileNotFoundError:
        if os.path.lexists(directory):
            raise
        return False
    if not os.path.isdir(directory):
        raise ValueError("invalid OpenCode config directory")
    found = False
    for name in ('opencode.json', 'opencode.jsonc'):
        path = os.path.join(directory, name)
        try:
            with open(path, encoding='utf-8') as config:
                root = parse_jsonc(config.read())
        except FileNotFoundError:
            if os.path.lexists(path):
                raise
            continue
        if not isinstance(root, dict):
            raise ValueError("invalid OpenCode config")
        mcp = root.get('mcp', {})
        if not isinstance(mcp, dict):
            raise ValueError("invalid MCP config")
        servers = mcp.get('servers', {})
        if not isinstance(servers, dict):
            raise ValueError("invalid MCP servers")
        found |= 'ghbrief' in servers or 'ghbrief' in mcp
    return found


def codex_has_entry():
    servers = json.load(sys.stdin, object_pairs_hook=unique_object)
    if not isinstance(servers, list):
        raise ValueError("invalid Codex server list")
    if any(not isinstance(server, dict) or not isinstance(server.get('name'), str) for server in servers):
        raise ValueError("invalid Codex server entry")
    return any(server['name'] == 'ghbrief' for server in servers)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == 'opencode':
        found = opencode_has_entry(sys.argv[2])
    elif len(sys.argv) == 2 and sys.argv[1] == 'codex':
        found = codex_has_entry()
    else:
        raise ValueError("invalid arguments")
    return 3 if found else 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, UnicodeError) as error:
        print(f"Cannot inspect registration: {error}", file=sys.stderr)
        sys.exit(1)
