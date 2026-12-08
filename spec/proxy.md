# Proxy semantics

- Listener (default `127.0.0.1:8080`) serves the proxy **and** the UI/API on the same port:
  absolute-form requests (`GET http://…`) and `CONNECT` are proxied; origin-form requests
  are routed to the UI/API.
- `CONNECT host:port` → `200 Connection Established`, then sniff: a TLS ClientHello is
  MITM'd with a leaf cert for SNI (fallback: CONNECT host) signed by the project CA; anything
  else is treated as plaintext HTTP for that authority.
- ALPN: offers `h2` and `http/1.1` downstream; upstream matches the client.
- WebSocket upgrades are relayed and each frame is recorded as a stream message.
- Every proxied exchange is stored (source `INTERCEPT`), with raw bytes as sent and received
  and roundtrip time in ms.
- Intercept (when enabled) pauses requests/responses that match an HTTPQL filter until
  forwarded (optionally edited) or dropped.
- Tamper (match & replace) rules apply before intercept/storage, by HTTP section.
- Upstream: chained HTTP or SOCKS5 proxies selected by host allowlist/denylist and rank.
- CA: generated on first start, can be exported as PEM/DER, regenerated or imported.
