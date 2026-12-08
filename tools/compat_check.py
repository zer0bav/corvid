#!/usr/bin/env python3
"""Validate the Tier-1 operation documents against a running corvid.

Usage: compat_check.py [URL] [--docs spec/mcp-operations.graphql]

Each document is sent with no variables. Schema mismatches (unknown fields/types/arguments)
mean "unsupported"; anything else (e.g. missing required variables) means the document
validated against our schema.
"""
import json, re, sys, urllib.request

url = sys.argv[1] if len(sys.argv) > 1 and not sys.argv[1].startswith("--") else "http://127.0.0.1:8080/graphql"
docs_path = sys.argv[sys.argv.index("--docs") + 1] if "--docs" in sys.argv else "spec/mcp-operations.graphql"

def post(body, token=None):
    h = {"content-type": "application/json"}
    if token: h["authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, json.dumps(body).encode(), h)
    return json.load(urllib.request.urlopen(req, timeout=30))

token = post({"query": "mutation{loginAsGuest{token{accessToken}}}"})["data"]["loginAsGuest"]["token"]["accessToken"]
src = open(docs_path).read()
def balanced(start):
    i = src.index("{", start); depth = 0
    for j in range(i, len(src)):
        depth += {"{": 1, "}": -1}.get(src[j], 0)
        if depth == 0:
            return src[start:j + 1]
    raise ValueError("unbalanced document")

fragments = {m.group(1): balanced(m.start()) for m in re.finditer(r"^fragment (\w+) on \w+", src, re.M)}
ops = [(m.group(2), balanced(m.start())) for m in re.finditer(r"^(query|mutation|subscription) (\w+)", src, re.M)]

# "Variable $x is not defined/provided" only means we sent no variables: the document is valid.
MISMATCH = re.compile(r"Unknown (field|type|argument|fragment)|Cannot query field|Invalid value for argument|cannot be used|is not a possible type", re.I)
ok, bad = [], []
for name, doc in ops:
    used = set(re.findall(r"\.\.\.(\w+)", doc))
    full = doc + "".join("\n" + fragments[f] for f in used if f in fragments)
    errs = post({"query": full}, token).get("errors") or []
    mism = [e["message"] for e in errs if MISMATCH.search(e["message"])]
    (bad if mism else ok).append((name, mism))

print(f"{len(ok)}/{len(ops)} documents validate")
for name, mism in bad:
    print(f"  ✗ {name}: {mism[0][:110]}")
sys.exit(0 if not bad else 1)
