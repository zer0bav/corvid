# Corvid specification

Corvid is a clean-room, open-source web security proxy that implements a GraphQL API
compatible with Caido's public interface, so existing clients (SDKs, MCP servers) keep working.

## Clean-room rules
- Everything in `spec/` is derived from **observable behavior and interfaces**:
  GraphQL introspection, public documentation, network traffic and black-box probing.
- No decompiled, disassembled or extracted proprietary code, bundles or assets are ever
  committed to this repository, and implementation code must not be written while looking at them.
- The interface (type names, field names, HTTPQL grammar) is reproduced for interoperability.
  The implementation, storage layout and UI are our own.
- No third-party trademarks or logos in the product UI.

## Files
| File | Source | Content |
|------|--------|---------|
| `graphql.schema.graphql` | introspection of a local instance (`tools/introspect.py`) | full upstream API surface (1012 types) |
| `caido-introspection.json` | same | raw introspection result (not committed; regenerate with `tools/introspect.py`) |
| `mcp-operations.graphql` | operation documents sent by the caido MCP client (`tools/extract_ops.py`) | **Tier-1 compatibility target** (74 documents) |
| `compat.md` | — | compatibility tiers and status |
| `httpql.md` | public docs + black-box probing | filter language |
| `storage.md` | observed entity list | concepts only; our schema is in `crates/corvid-store/migrations` |
| `proxy.md` | black-box behavior | proxy semantics |
