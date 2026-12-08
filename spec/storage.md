# Storage concepts

Observed: a global config DB and one directory per project. Each project directory has
three SQLite files: config, metadata and raw blobs. Raw request/response bytes are kept apart
from indexed metadata so the history table stays small.

Entities per project: requests, responses, requests_metadata (color/annotation), scopes,
filter presets, findings, intercept entries, replay sessions/collections/entries/drafts,
automate sessions/entries/entry-requests, tamper rule collections/rules, workflows,
environments, sitemap entries, streams + websocket messages (+ edits), data exports,
hosted files.

Global entities: projects list, filter presets, workflows, upstream proxies (HTTP/SOCKS),
DNS upstreams/rewrites, user settings.

Corvid layout (our design):
```
<data>/config.sqlite              global
<data>/projects/<uuid>/meta.sqlite
<data>/projects/<uuid>/raw.sqlite   (blobs: id INTEGER PRIMARY KEY, data BLOB)
<data>/ca/ca.crt, ca.key
```
