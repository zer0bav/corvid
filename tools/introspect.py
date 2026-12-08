#!/usr/bin/env python3
"""Fetch a GraphQL introspection result and print it as SDL. Usage: introspect.py URL [out.json]"""
import json, sys, urllib.request

Q = """query I { __schema { queryType{name} mutationType{name} subscriptionType{name}
 types { kind name description fields(includeDeprecated:true){ name description args{...IV} type{...TR} isDeprecated deprecationReason }
 inputFields{...IV} interfaces{...TR} enumValues(includeDeprecated:true){name description isDeprecated deprecationReason} possibleTypes{...TR} }
 directives{ name description locations args{...IV} } } }
fragment IV on __InputValue { name description type{...TR} defaultValue }
fragment TR on __Type { kind name ofType{ kind name ofType{ kind name ofType{ kind name ofType{ kind name ofType{ kind name ofType{ kind name }}}}}}}"""

def fetch(url):
    req = urllib.request.Request(url, json.dumps({"query": Q}).encode(), {"content-type": "application/json"})
    return json.load(urllib.request.urlopen(req, timeout=30))["data"]["__schema"]

def tref(t):
    if t["kind"] == "NON_NULL": return tref(t["ofType"]) + "!"
    if t["kind"] == "LIST": return "[" + tref(t["ofType"]) + "]"
    return t["name"]

def desc(d, ind=""):
    if not d: return ""
    return f'{ind}"""{d}"""\n'

def args(a):
    if not a: return ""
    return "(" + ", ".join(f'{x["name"]}: {tref(x["type"])}' + (f' = {x["defaultValue"]}' if x["defaultValue"] is not None else "") for x in a) + ")"

def dep(x):
    return f' @deprecated(reason: {json.dumps(x["deprecationReason"])})' if x.get("isDeprecated") else ""

def sdl(s):
    out = [f'schema {{ query: {s["queryType"]["name"]}' +
           (f' mutation: {s["mutationType"]["name"]}' if s["mutationType"] else "") +
           (f' subscription: {s["subscriptionType"]["name"]}' if s["subscriptionType"] else "") + " }\n"]
    for t in sorted(s["types"], key=lambda t: t["name"]):
        n = t["name"]
        if n.startswith("__"): continue
        k = t["kind"]; d = desc(t["description"])
        if k == "SCALAR":
            if n in ("String", "Int", "Float", "Boolean", "ID"): continue
            out.append(f"{d}scalar {n}\n")
        elif k in ("OBJECT", "INTERFACE"):
            impl = " implements " + " & ".join(i["name"] for i in t["interfaces"]) if t.get("interfaces") else ""
            body = "".join(desc(f["description"], "  ") + f'  {f["name"]}{args(f["args"])}: {tref(f["type"])}{dep(f)}\n' for f in t["fields"])
            out.append(f'{d}{"type" if k=="OBJECT" else "interface"} {n}{impl} {{\n{body}}}\n')
        elif k == "UNION":
            out.append(f'{d}union {n} = ' + " | ".join(p["name"] for p in t["possibleTypes"]) + "\n")
        elif k == "ENUM":
            out.append(f'{d}enum {n} {{\n' + "".join(f'  {v["name"]}{dep(v)}\n' for v in t["enumValues"]) + "}\n")
        elif k == "INPUT_OBJECT":
            body = "".join(f'  {f["name"]}: {tref(f["type"])}' + (f' = {f["defaultValue"]}' if f["defaultValue"] is not None else "") + "\n" for f in t["inputFields"])
            out.append(f'{d}input {n} {{\n{body}}}\n')
    return "\n".join(out)

if __name__ == "__main__":
    s = fetch(sys.argv[1])
    if len(sys.argv) > 2: json.dump({"__schema": s}, open(sys.argv[2], "w"), indent=1)
    print(sdl(s))
