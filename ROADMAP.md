# Roadmap

Status of the milestones. "Tier-1" = the 74 GraphQL documents in `spec/mcp-operations.graphql`;
`tools/compat_check.py` reports how many validate.

| Milestone | Scope | Status |
|-----------|-------|--------|
| M0 Spec | `spec/`: GraphQL schema, HTTPQL, proxy, storage, compat | ✅ done |
| M1 Proxy core | CA + leaf minting, HTTP/1.1, CONNECT MITM, keep-alive, chunked, upgrade relay, history storage | ✅ done |
| M2 API + History | GraphQL (requests, request, projects, runtime, auth tokens, `createdRequest`/`updatedRequest`), HTTPQL filtering, GraphiQL, CA download | ✅ done (API + web UI: shell, HTTP History, Projects, Settings) |
| D (desktop) | Native gpui app `apps/corvid-desktop` (embedded backend), `corvid-service` domain layer, `ServiceEvent` bus, proxy hooks | ✅ done |
| M3 | Replay, Intercept, Scope, Sitemap, filter presets | ✅ done (service + API + desktop pages) |
| M4 | Automate, Match & Replace (tamper), Findings, Search, Exports | ✅ done (service + API + desktop pages) |
| X1 | Decoder (codec chains, JWT, smart-decode), Comparer (line diff), passive scanner → Findings | ✅ done |
| M5 | HTTP/2 (both sides), WebSocket history, upstream HTTP/SOCKS proxies, invisible proxying, DNS upstreams/rewrites | ✅ (HTTP/2 both sides ✅; WebSocket history ✅; upstream HTTP/SOCKS5 proxies ✅; invisible/transparent proxying ✅; **DNS overrides ✅** — `corvid_proxy::set_dns_overrides`/`DnsRule` pins hosts to addresses in `connect_tcp` [curl `--resolve` semantics: SNI/Host keep the original host], exact + `*.suffix` wildcard; `corvid_service::dns` config in global kv, applied at startup; GraphQL `dnsOverrides`/`setDnsOverrides`; Settings "DNS overrides" section. E2E-verified; compat 74/74) |
| M6 | Workflows (pure-Rust transform chain), Environments, Hosted files | ✅ (Convert workflows: pure-Rust node chain. Active workflows: `runActiveWorkflow` runs a background `WorkflowTask` over a stored request using the DSL nodes `header`, `send`, `expect`/`expect-not` and `finding`. Environments ✅. Hosted files ✅. Passive workflows are stored but not yet run on proxied traffic.) |
| M7 | Plugin packages (manifest install, backend/frontend plugins, enable/disable, uninstall) | ✅ done — by design **no JS engine** (pure Rust): packages are managed (install/enable/disable/uninstall), not executed. A pure-Rust/declarative plugin model, not a JS runtime. Confirmed intentional 2026-12-08. |
| M8 | Packaging (`.desktop`, AUR, AppImage) | ✅ done (`packaging/`: desktop entry, SVG icon, AUR `PKGBUILD` for both binaries, `build-appimage.sh`, README; validated) |
| X2 | Notes per request, Sequencer (token entropy), Param discovery, OOB client, stats dashboard | ✅ done (Notes, Sequencer, stats Dashboard, Param discovery, and the OOB interaction client — `corvid_service::oob` self-hosted DNS+HTTP listeners with payload generation + correlation, store-persisted interactions, API `oobClient`/`oobInteractions`/`setOobConfig`/`generateOobPayload`/`clearOobInteractions`, desktop Testing "OOB Client" page, E2E verified) |
| M9 | WebSocket replay / intercept / StreamQL filtering (beyond recording) | ✅ (**StreamQL ✅** — `corvid_service::streamql` filter language [AND/OR/NOT/parens; `dir:`/`format:`/`len:`/`contains:`/`regex:`/bare-word], in-memory eval, wired into desktop WS History filter bar via `stream_messages_with_payloads` JOIN. **WS replay ✅** — `corvid_proxy::ws::encode_frame` [client→server frames masked] + per-stream injection channel `select!`ed into the relay pumps [never interleaved inside a fragmented message]; injected messages are recorded; Corvid GraphQL extension `replayStreamWsMessage(streamId, input:{direction, format, raw})`; desktop WS History "Send to stream" composer + real live/closed state. **WS intercept ✅** — `corvid_proxy::ws::Interceptor` is offered each complete text/binary message (fragments held as wire bytes until FIN, control frames pass at once, >8 MiB messages stream through un-held); Forward / Forward(edited, re-encoded + masked c2s) / Drop; edited messages are stored with alteration `MANUAL`. Service reuses the intercept queue (`Kind::StreamWs`), gated by intercept running + `streamWs.enabled` + intercept scope. GraphQL: `interceptOptions`/`setInterceptOptions`, `interceptMessages(kind)` [REQUEST, STREAM_WS; RESPONSE not listed yet], `forwardInterceptMessage(input:{streamWs:{updateRaw}})`. Desktop Intercept: WebSockets toggle + WS ▲/▼ rows.) |
| M10 (AI) | **AI-assisted proxy** — pure-Rust client to a configurable LLM endpoint; analyze requests/responses/findings, suggest payloads & attacks, triage findings, chat over selected traffic; desktop Assistant page + context actions. Off by default (no data leaves until the user configures an endpoint). | ✅ `corvid_service::ai` (OpenAI + Anthropic shapes over Corvid's own HTTP stack, never recorded); GraphQL `aiConfig`/`setAiConfig`/`aiChat`/`aiAnalyzeRequest`/`aiSuggestPayloads`/`aiAsk` (API key never returned); desktop **AI Assistant** page (config + chat + context actions) + History right-click "Analyze with AI". E2E-verified vs a mock endpoint; compat 74/74. |
| M11 | Verification — launch `corvid-desktop` on Hyprland, screenshot every page, confirm the UI renders | ✅ (2026-12-08: all 25 pages screenshotted with seeded traffic in a narrow, about 860 px window. Fixed editors collapsing to one line in Workflows, Plugins, Sequencer, Param Discovery, Comparer, Automate and Sitemap, and the Workflows toolbar clipping. 2026-12-15: Automate checked end to end with real runs (Sniper, Pitchfork, Stop) in narrow and wide windows.) |
| M12 (AI) | Rename to **Corvid**; local traffic model (`intel`: endpoint/param/flow prediction, bug-class tags, anomalies, similar requests) + desktop **Traffic Intel** page; native **MCP server** (`/mcp` + `corvid mcp` stdio bridge, 18 tools) | ✅ 2026-12-08 (6 unit tests, 22-check MCP E2E) |
| M13 (AI) | Assistant **agent mode**: tool-calling loop over Corvid's tools + external **MCP servers** (Streamable HTTP + stdio client), per-call approval cards, auto-run for read-only tools | ✅ 2026-12-08 (`corvid_service::agent`, `corvid_service::mcp_client`; unit tests + `corvid-server/tests/agent_e2e.rs`: OpenAI + Anthropic loops against a fake LLM, stdio and HTTP MCP) |
| M14 (polish) | Response intercept over GraphQL (`interceptMessages(kind: RESPONSE)` + forward edited), passive workflows on live traffic, WebSocket composer hex mode + wrapping toolbar, Traffic Intel IDOR evidence + per-endpoint grouping | ✅ 2026-12-08 (unit tests + live E2E for response intercept and passive workflows) |

Tier-1 compatibility: **74 / 74** documents validate.

## Direction (2026-12-08)
Corvid is evolving from a Caido-compatible proxy into an **AI-assisted, pure-Rust offensive proxy**:
keep everything Caido has, plus an AI layer that understands the captured traffic and helps drive
testing. Pure Rust throughout (no JS engine); the AI talks to a user-configured LLM endpoint over
Corvid's own HTTP stack. Build order: **M10 AI (flagship) ✅** → **M5 DNS ✅** → M9 WS active →
Small leftovers (see handoff): `interceptMessages(kind: RESPONSE)`, WS composer wrap, WS hex mode; passive workflows on live traffic. (M6 ✅, M9 ✅, M11 ✅.)

## Desktop app (`apps/corvid-desktop`, gpui / gpui-kit 0.13)

**UI polish pass (2026-12-08):** live Dashboard (stat cards, adaptive activity timeline from
`RequestStats.timeline`, status/method/source breakdowns, top hosts and endpoints, slowest responses
with one-click Replay, quick links); HTTP History quick-filter chips, colour-coded RTT/source cells;
Findings split view with search, reporter chips, "Open in Replay" and "Explain with AI"; Replay attempt
strip, collections, cURL copy, Ctrl+Enter send; Intercept switch chips, HTTPQL filter, held-queue panel;
Settings as a tabbed layout; AI Assistant provider presets, starter prompts, chat bubbles; Decoder
codec groups, live mode, chaining; Comparer swap, ignore whitespace/case, diff stats and similarity;
every list page uses the shared `ui::list_row` / `empty_state` / icon style.

Native, pure-Rust. Embeds the backend (proxy + storage + `corvid-service`) on an in-process
tokio runtime; the same port also serves the GraphQL/MCP API. Dark, opaque, square-corner theme.

Pages implemented: HTTP History, WS History, Sitemap, Scopes, Filters, Intercept, Replay, Automate,
Match & Replace, Decoder, Comparer, Search, Findings, Exports, Environment, Files, Projects, Settings.
Pages implemented also: Workflows (pure-Rust transform-chain editor + live Convert test panel),
Plugins (install from manifest JSON, per-plugin enable/disable, uninstall),
Dashboard, Sequencer, Param Discovery, and OOB Client (payload generation + live interaction log).
Every sidebar page is now implemented — no milestone placeholders remain.

HTTP History rows have a right-click menu: **Send to Replay / Comparer / Decoder · Copy as cURL / Copy raw**.

UX: **Ctrl/Cmd-K command palette** (fuzzy page jump), tabbed request/response detail
(**Raw · Pretty · Headers · Params · Cookies · Hex**) in History, Search, Sitemap and Replay.

Build: `CARGO_BUILD_JOBS=2 cargo build -p corvid-desktop`. Run:
`corvid-desktop --listen 127.0.0.1:PORT --data-path DIR`. `CORVID_PAGE=<name>` opens a given page
at startup (dev aid).

## Known gaps
- HTTP/2: the MITM negotiates `h2` with clients (CONNECT path) and speaks h2 upstream when the
  origin offers it, translating every stream to/from the byte-exact HTTP/1 model so hooks, HTTPQL,
  history and exports are unchanged. Not yet: h2 for the invisible-proxy listener (h1 only there),
  h2 upstream reuse/pooling (one upstream connection per stream), server push, trailers, and h2c
  (cleartext h2). Request/response bodies are buffered in memory (bounded by `MAX_BODY`).
- OOB interaction client (beyond Caido): a self-hosted DNS + HTTP listener (`corvid_service::oob`,
  config `oobClient`, mutations `setOobConfig`/`generateOobPayload`/`clearOobInteractions`,
  query `oobInteractions`, desktop Testing → "OOB Client"). Payloads are `<id>.<domain>`; the DNS
  server answers A = the configured public IP for every A/ANY query (records all types), the HTTP
  server logs every request; the correlation id is the label left of the configured domain. For
  real use the user delegates the domain to this host and runs it with DNS :53 / HTTP :80 bindable
  (privileged). No SMTP listener, no AAAA/TXT answers, no TLS on the HTTP listener yet.
- Invisible (transparent) proxying: a second listener (config `invisibleProxy`, mutation
  `setInvisibleProxy`, desktop Settings → "Invisible proxy") MITMs direct connections, taking
  the target host from the TLS SNI (TLS) or the `Host` header (plaintext) and the port from the
  configured `tlsPort`/`httpPort` (or the `Host` port). Needs SNI for TLS (no `SO_ORIGINAL_DST`
  fallback yet); for plaintext keep-alive the target is fixed from the first request's `Host`.
- `order` on `requests` is accepted but results are always ordered by id ascending.
- HTTP/2 is negotiated with clients (CONNECT MITM) and servers via ALPN; see the HTTP/2 note above.
- WebSocket frames are recorded (text/binary, both directions) into `streams`/`stream_messages`
  and served via `streams`/`streamWsMessages`; control frames (ping/pong/close) are relayed but
  not recorded. WebSocket messages can be filtered (StreamQL), replayed into live streams and intercepted.
- Notes per request (Corvid extension, beyond Caido): each request has a free-text `note`
  (GraphQL `Request.note` field + `setRequestNote(id, note)` mutation), stored in the existing
  `requests_metadata.annotation` column; the HTTP History detail has an inline note bar.
- Plugins: packages are managed (manifest parsed, plugins recorded, enable/disable + uninstall,
  `pluginPackages`/`installPluginPackage`/`togglePlugin`/`uninstallPluginPackage`), but backend
  plugin code is **not executed** — Corvid is pure-Rust/clean-room and embeds no JS engine, so
  `enabled` tracks lifecycle intent, and frontend plugin UI panels are declared, not rendered.
  Manifest format is Corvid's own (`PluginManifest` in `corvid-service::plugins`): a JSON object
  `{id, name, description, version, author{name,email,url}, sponsor, plugins:[{id,name,kind:"backend"|"frontend",runtime,entrypoint,style,assets,backend}]}`.
