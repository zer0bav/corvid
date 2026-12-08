# Compatibility tiers

| Tier | Scope | Target milestone |
|------|-------|------------------|
| 1 | The 74 documents in `mcp-operations.graphql` must validate against our schema and return correctly shaped data | M2–M6 |
| 2 | Operations used by the official client SDK / plugins | M7 |
| 3 | Full `graphql.schema.graphql` (AI assistant, cloud, browser management excluded or stubbed) | post-1.0 |

A CI check (`tools/compat_check.py`, planned) validates every Tier-1 document against our
exported SDL, and diffs our SDL against `graphql.schema.graphql`.

## Conventions observed
- Endpoint `POST /graphql`, subscriptions over `graphql-transport-ws` on `/ws/graphql`.
- Auth: `Authorization: Bearer <accessToken>`. Unauthorized operations return
  `errors[].extensions.CAIDO = {code: "AUTHORIZATION", reason: "INVALID_TOKEN"}`.
- `loginAsGuest` exists (guest scope `PROFILE_READ`) when guests are allowed.
- Root type names: `QueryRoot`, `MutationRoot`, `SubscriptionRoot`.
- Connections: Relay style `edges{cursor node} pageInfo{hasNextPage hasPreviousPage startCursor endCursor}`
  plus `count{value}`. Cursor = base64 of JSON `{"id":"<id>","order_value":<value|null>}`.
- IDs are decimal strings (`"5139"`), ordered ascending by default.
- Invalid HTTPQL → GraphQL error `Invalid HTTPQL query`.

## Scalar wire formats (observed)
| Scalar | Wire format | Example |
|--------|-------------|---------|
| `Timestamp` | integer, milliseconds since the Unix epoch | `1791960431603` |
| `DateTime` | RFC 3339 string, UTC, nanoseconds | `"2026-10-14T06:45:40.315984693Z"` |
| `Blob` | base64 string | `"R0VUIC8g…"` |
| `Port` | integer | `443` |
| `Snapshot` | integer (monotonic change counter) | `323585` |
| `Uri` | string (relative URIs allowed) | `"/export/logs?…"` |

Other observations:
- `Request.fileExtension` includes the dot (`".js"`) and is `null` when there is none.
- `request(id:)` for an unknown id returns `null` (no error).
- `runtime.platform` is `"linux"` / `"macos"` / `"windows"`.
