<p align="center">
  <img src="packaging/corvid.svg" width="112" alt="Corvid logo">
</p>

<h1 align="center">Corvid</h1>

<p align="center">
  An open-source web security proxy written in pure Rust, with a native desktop app,
  a Caido-compatible GraphQL API, a built-in MCP server and a local traffic model.
</p>

<p align="center">
  <img src="docs/screenshots/dashboard.png" width="860" alt="Corvid dashboard">
</p>

Corvid intercepts, inspects, replays and fuzzes HTTP(S) and WebSocket traffic. Its GraphQL API
follows Caido's public interface, so existing clients (for example Caido MCP servers) work against it
unchanged. On top of that it adds things the usual proxies do not ship with: an MCP server for AI
agents and a model that learns from your traffic to suggest endpoints, parameters and risky requests.

> Corvid is an independent project. It is not affiliated with or endorsed by Caido.
> It contains no Caido code: see [spec/README.md](spec/README.md) for the clean-room rules.

## Highlights

- **Native desktop app** (gpui, GPU-rendered, no Electron, no webview): 26 pages, including HTTP
  history, Intercept, Replay, Automate, Sitemap, Findings, Workflows, Match & Replace, Sequencer,
  Comparer, Decoder, Param Discovery, WebSocket history, OOB and an AI Assistant.
- **Automate** with Sniper, Battering ram, Pitchfork and Cluster bomb modes; list, number range,
  brute-force and empty payload sets per position; a sortable, filterable results table that marks
  responses unlike the typical one, flag and extract regexes, the full request and response of each
  row, Stop, and Ctrl Enter to start.
- **Web UI** embedded in the server binary, for headless or remote use.
- **Caido-compatible GraphQL API**: the 74 operations used by the Caido MCP client pass
  ([`tools/compat_check.py`](tools/compat_check.py), checked in CI).
- **Built-in MCP server** (`POST /mcp` or `corvid mcp` over stdio) with 18 tools.
- **AI agent** with your own LLM (OpenAI-compatible, Anthropic or local Ollama): calls Corvid's tools and
  tools from external MCP servers, with an approval card for every call that sends traffic or changes state.
- **Traffic Intel**: a local, deterministic model (no LLM, no network) for endpoint and parameter
  prediction, request flow, bug-class tags, anomalies and similar requests.
- **Passive workflows** run on every captured response (`expect <regex>` + `finding <title>`), next to
  the built-in passive scanner; active workflows rewrite, send and check requests.
- **HTTPQL** filtering compiled to SQL, byte-exact HTTP/1 handling, SQLite storage per project.
- **Pure Rust**, no embedded JS engine; dual MIT / Apache-2.0 licence.

## How it compares

A rough guide, not a benchmark. Corrections are welcome.

| | Corvid | Burp Suite | Caido | OWASP ZAP | mitmproxy |
|---|---|---|---|---|---|
| Licence | MIT / Apache-2.0 | Proprietary (free Community, paid Pro) | Proprietary (free tier, paid plans) | Apache-2.0 | MIT |
| Core language | Rust | Java | Rust | Java | Python |
| Desktop UI | Native (gpui) | Swing | Desktop app + web UI | Swing | Terminal / web |
| Headless + API | GraphQL (Caido-compatible) | REST (Pro) | GraphQL | REST | Python addons |
| MCP for AI agents | Built in (18 tools) | Official extension | Third-party servers | Third-party | Third-party |
| Traffic model (endpoint / param prediction) | Built in, local | — | — | — | — |
| AI agent | Tool-calling agent + MCP client, bring your own LLM | Burp AI (Pro) | Paid plans | — | — |
| Scripting | Workflows (no JS engine) | Java / Python extensions | JS / TS plugins | Many languages | Python |

Where Corvid is the better fit:

- You want an open-source tool you can read, patch and ship.
- You already have tooling built around Caido's API and want it to keep working on an open backend.
- You drive testing from an AI agent and want MCP without plugins or extra servers, in either direction:
  Corvid serves MCP to your agent, and its own agent uses your MCP servers.
- You want hints from your own traffic (missing endpoints, IDOR/SSRF candidates, outliers) that stay
  on your machine.

Where it is not (yet):

- No active vulnerability scanner like Burp Pro or ZAP. Findings come from you, the passive scanner,
  workflows and the model.
- Younger and less battle-tested than all of the above. h2c, server push and some protocol corners are
  still on the [roadmap](ROADMAP.md).
- The plugin ecosystems of Burp and ZAP are far larger.

## Architecture

```mermaid
flowchart LR
    B["Browser / tool"] -- "HTTP(S) / WS" --> P
    subgraph Corvid
        P[corvid-proxy<br/>MITM, CA, HTTP/1 reader] --> S[corvid-service<br/>intercept, replay, automate,<br/>workflows, intel]
        S <--> D[(corvid-store<br/>SQLite per project)]
        A[corvid-api<br/>GraphQL + MCP + web UI] --> S
        Q[corvid-httpql] --> D
    end
    P -- forwarded --> U["Target server"]
    G[Desktop app<br/>gpui] --> S
    W["Web UI / Caido clients"] -- GraphQL --> A
    M[AI agents] -- MCP --> A
```

The desktop app links the service crate directly and also serves the API, so the GUI, the web UI and
MCP clients all see the same project at the same time.

```mermaid
flowchart TD
    H[Project history] --> T["Path templates<br/>/users/{id}/orders"]
    T --> E[Endpoint stats]
    T --> PR["Parameters<br/>query, form, JSON, multipart"]
    T --> MK[Markov chain per host]
    H --> TF[TF-IDF index]
    E --> PE[Predicted endpoints]
    PR --> PP[Predicted parameters]
    MK --> NR[Next requests]
    H --> TG[Bug-class tags]
    E --> AN[Anomalies<br/>median + MAD]
    TF --> SI[Similar requests]
```

### Codebase

```mermaid
xychart-beta horizontal
    title "Lines of Rust per crate"
    x-axis [desktop, service, api, proxy, store, httpql, core, cli, server]
    y-axis "lines" 0 --> 12000
    bar [11056, 6943, 5858, 2677, 2407, 891, 711, 189, 88]
```

## Screenshots

| | |
|---|---|
| ![HTTP history](docs/screenshots/history.png) | ![Traffic Intel](docs/screenshots/intel.png) |
| **HTTP history** with HTTPQL and a request/response split | **Traffic Intel**: predicted endpoints and risky requests |
| ![Replay](docs/screenshots/replay.png) | ![Assistant](docs/screenshots/assistant.png) |
| **Replay** with sessions and collections | **AI agent**: read-only tools run, the rest wait for approval |
| ![Findings](docs/screenshots/findings.png) | |
| **Findings** from you, the passive scanner and MCP agents | |

## Quick start

```sh
# desktop app (Linux: needs the usual X11/Wayland, Vulkan and fontconfig dev packages)
cargo run -p corvid-desktop --release

# or headless server with the web UI
(cd web && npm install && npm run build)   # web UI, embedded into the binary
cargo run -p corvid-cli --release -- --listen 127.0.0.1:8080
```

On Linux, `packaging/corvid-desktop.desktop` and `packaging/corvid.svg` add Corvid to your launcher.

Open `http://127.0.0.1:8080/` for the UI. For UI development run `npm run dev` in `web/`
(it proxies the API to `CORVID_API`, default `http://127.0.0.1:8081`).

- Proxy **and** API on the same port: point your browser or tool at `127.0.0.1:8080`.
- Install the CA from `http://127.0.0.1:8080/ca.crt` to intercept HTTPS.
- GraphQL explorer: `http://127.0.0.1:8080/graphql`. Get a token with
  `mutation { loginAsGuest { token { accessToken } } }` and send it as
  `Authorization: Bearer <token>`.
- Data lives in `~/.local/share/corvid` (`--data-path` to change).

```sh
curl -x http://127.0.0.1:8080 --cacert ca.crt https://example.com/
```

### Using an existing Caido MCP server

Set the MCP server's URL to Corvid (for example `CAIDO_URL=http://127.0.0.1:8080`) and give it a
`loginAsGuest` token. Supported tools: see [ROADMAP.md](ROADMAP.md).

### Native MCP server

Corvid speaks the Model Context Protocol itself, so AI agents can drive the proxy directly:

- **HTTP:** `POST http://127.0.0.1:8080/mcp` with `Authorization: Bearer <token>` (get one with the
  `loginAsGuest` mutation).
- **stdio:** `corvid mcp --url http://127.0.0.1:8080` bridges stdio clients to a running instance
  and fetches a local guest token by itself. For example, in an MCP client config:
  `{"command": "corvid", "args": ["mcp"]}`.

Tools: `traffic_overview`, `list_requests` (HTTPQL), `get_request`, `send_request`, `resend_request`,
`intercept_status` / `intercept_set` / `intercept_forward` / `intercept_drop`, `list_findings`,
`create_finding`, `transform`, and the traffic-model tools `predict_endpoints`, `risky_requests`,
`find_anomalies`, `similar_requests`, `predict_params`, `next_requests`, plus `automate_create` /
`automate_start` / `automate_results`, `replay_sessions_list` / `replay_send`, `sitemap_tree`, `scopes_list` /
`scope_create`, `tamper_rules_list` / `tamper_rule_test` / `tamper_rule_create`, `oob_payload` /
`oob_interactions`, `workflows_list` / `workflow_run_convert` / `workflow_run_active`, `ws_streams` /
`ws_messages` and `diff_responses`.

### AI agent and MCP client

The **AI Assistant** page has an **Agent** mode. The model gets Corvid's 37 tools plus the tools of every
enabled MCP server you add under **MCP servers** (Streamable HTTP with optional headers, or a stdio command
with optional environment). Each tool call shows up as a card:

- read-only calls (traffic queries, the traffic model, codecs) run on their own unless you switch off
  **Auto-run read-only**;
- anything that sends traffic or changes state, and every external tool not annotated as read-only, waits
  for **Approve** / **Deny** (or **Approve all**); **Stop** ends the run.

The loop lives in `corvid_service::agent` (OpenAI `tool_calls` and Anthropic `tool_use` formats) and the
MCP client in `corvid_service::mcp_client`. Model and MCP traffic go out over Corvid's own HTTP stack and
are never recorded in history.

Guard rails and plumbing:

- **Scope guard.** Every tool that sends traffic (`send_request`, `resend_request`, `replay_send`,
  `automate_create`/`automate_start`, `workflow_run_active`) refuses targets outside the AI scopes: the scopes
  listed in the AI config, else every project scope. Scopes the AI creates get an `[AI] ` prefix and do not
  widen its own reach. With no scopes there is no restriction; *allow out-of-scope* turns the guard off.
- **Prompt-injection fencing.** Traffic and tool results reach the model inside
  `<untrusted_http_data>` blocks (closing tags inside are escaped), and the system prompt tells the model
  not to follow instructions found there. `Cookie`, `Authorization` and `Set-Cookie` values are redacted for
  remote endpoints by default (configurable; off for local models).
- **Local models.** An `ollama` preset, model discovery (`aiModels`: `/api/tags`, `/v1/models`) and no
  key needed for loopback endpoints. Remote endpoints go through the configured upstream proxy.
- **Robustness.** Retries with backoff on 429/5xx/connection errors (honours `Retry-After`), a context
  budget that trims old turns, HTTP-aware clipping, and tolerance of malformed tool-call arguments.
- **GraphQL.** `aiUsage` (per-project token totals), `aiChatStream` (SSE streaming subscription),
  saved conversations (`aiConversations`, `aiConversation`, `createAiConversation`, `appendAiMessage`,
  `renameAiConversation`, `deleteAiConversation`), and `aiSuggestHttpql`, `aiSuggestTamperRule`,
  `aiTriageFindings`, `aiReport` (falls back to a plain Markdown report without a model).

### Traffic Intel (local model)

`corvid_service::intel` learns from the project history with no LLM and no network: path templates,
predicted endpoints (sub-resources of sibling resources, other API versions, missing REST verbs,
high-value names), predicted parameters, request flow (Markov chain), bug-class tags (IDOR, SSRF,
open redirect, path traversal, injection-prone, auth, upload, GraphQL, JWT, reflected input),
anomalies (robust status/size/time outliers) and TF-IDF similar requests. The desktop app shows it
on the **Traffic Intel** page.

## Known limitations

Things that work differently from what you might expect, or are not done yet:

- **No active scanner.** Findings come from you, the passive scanner, workflows and the AI agent.
- **Traffic Intel guesses, it does not prove.** An IDOR candidate needs a 2xx response with a body on
  that endpoint, and gains confidence from several object ids and owner-like fields (email, user id).
  It still looks at one session only: it does not replay a request as a second user to compare.
- **HTTP/2:** no h2c, server push or trailers. Upstream h2 opens one connection per stream. A client that
  speaks HTTP/1 to Corvid reaches the origin over HTTP/1 even when the origin supports h2.
- **Invisible proxy:** TLS needs SNI (no `SO_ORIGINAL_DST` yet) and only serves HTTP/1.
- **OOB client:** DNS (A answers, every query type logged) and HTTP only. No SMTP, AAAA/TXT answers or TLS.
  Real use needs a delegated domain and the privileged ports 53 and 80.
- **DNS overrides** pin hosts for direct connections only. Requests sent through an upstream proxy are
  resolved there, and there is no custom resolver.
- **Desktop-only features:** the AI agent loop with its MCP server list, the AI drawer and StreamQL filters
  are not exposed in the web UI yet. Chat streaming (`aiChatStream`), conversations, usage, NL→HTTPQL,
  rule generation, findings triage and reports are available over GraphQL.
- **AI scope:** the agent's sending tools are limited to the project's scopes (or `scopeIds` in the AI
  config). With no scope defined there is no restriction, so define one before handing the agent a target.
- **API access from browsers:** cross-origin requests to `/graphql`, `/ws/graphql` and `/mcp` are refused,
  and guest tokens are only issued to loopback clients. Set `CORVID_ALLOWED_ORIGINS` for extra UI origins.
- **Bodies are buffered** in memory, up to 512 MiB per message (64 MiB per HTTP/2 stream and WebSocket frame;
  decompression for display is capped at 64 MiB).

## Layout

| Path | What |
|------|------|
| `crates/corvid-core` | Shared domain types |
| `crates/corvid-httpql` | HTTPQL parser and SQL compiler |
| `crates/corvid-store` | SQLite storage: workspace, projects, history, tokens |
| `crates/corvid-proxy` | MITM proxy, CA, byte-exact HTTP/1 reader, upstream connector |
| `crates/corvid-service` | Intercept, replay, automate, workflows, findings, Traffic Intel |
| `crates/corvid-api` | GraphQL API, MCP server, HTTP routes |
| `crates/corvid-server` | Wires proxy, service and API together |
| `apps/corvid-cli` | `corvid` server binary (proxy + API + embedded UI), `corvid mcp`, and offline `send`/`export`/`import`/`findings`/`project` commands |
| `apps/corvid-desktop` | Native desktop app |
| `packaging/` | Logo and desktop entry |
| `web/` | Vue 3 web UI |
| `spec/` | Interface specification (schema, HTTPQL, proxy, storage) |
| `tools/` | Schema introspection and compatibility checks |

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
cargo run -p corvid-cli -- --dump-schema > /tmp/corvid.graphql
python3 tools/compat_check.py http://127.0.0.1:8080/graphql
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
