#!/usr/bin/env python3
"""Extract GraphQL operation documents (balanced braces) from a binary. Usage: extract_ops.py BIN > ops.graphql"""
import re, sys
data = open(sys.argv[1], "rb").read().decode("latin-1")
seen = {}
for m in re.finditer(r'(query|mutation|subscription) ([A-Z][A-Za-z_]+)\s*[({]', data):
    i = data.index("{", m.start()); depth = 0; j = i
    while j < len(data) and j - i < 20000:
        c = data[j]
        if c == "{": depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0: break
        elif ord(c) < 9: break
        j += 1
    if depth == 0:
        doc = data[m.start():j+1]
        seen.setdefault(m.group(2), doc)
# append fragments referenced
for m in re.finditer(r'fragment ([A-Za-z_]+) on [A-Za-z_]+\s*\{', data):
    i = data.index("{", m.start()); depth = 0; j = i
    while j < len(data):
        c = data[j]
        if c == "{": depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0: break
        j += 1
    seen.setdefault("fragment " + m.group(1), data[m.start():j+1])
for k in sorted(seen): print(seen[k] + "\n")
