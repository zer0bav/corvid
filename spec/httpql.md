# HTTPQL (filter language)

Input: `HTTPQLInput { code: String! }`.

## Grammar (EBNF)
```
query      = or_expr ;
or_expr    = and_expr { OR and_expr } ;           (* AND binds tighter than OR *)
and_expr   = primary { AND primary } ;
primary    = "(" or_expr ")" | clause | preset | string ;
clause     = namespace "." field "." operator ":" value ;
preset     = "preset" ":" string ;                (* by name or alias; unknown preset = no filter *)
string     = '"' { char | '\"' } '"' ;            (* bare string = full-text search in req.raw OR resp.raw *)
value      = string | integer | boolean ;
AND        = "AND" | "and" ;  OR = "OR" | "or" ;
```
Observed: clauses must be joined explicitly (juxtaposition is an error); single quotes are an
error; field paths are lowercase only; integer fields reject quoted values.

## Fields
| Field | Type | Meaning |
|-------|------|---------|
| `req.method` | string | |
| `req.host` | string | |
| `req.port` | int | |
| `req.path` | string | |
| `req.query` | string | without leading `?` |
| `req.ext` | string | file extension incl. dot (`.js`) |
| `req.raw` | bytes/string | full raw request |
| `req.len` | int | request length |
| `req.tls` | bool | |
| `req.created_at` | datetime string (RFC 3339) | |
| `resp.code` | int | status code |
| `resp.raw` | bytes/string | full raw response |
| `resp.len` | int | |
| `resp.roundtrip` | int | ms |
| `row.id` | int | |

## Operators
- string: `eq ne cont ncont like nlike regex nregex` (`like` uses SQL `%`/`_` wildcards)
- int: `eq ne gt gte lt lte`
- bool: `eq ne`
- datetime: `gt lt` (plus `eq ne gte lte`)

## Semantics (verified by probing)
- `eq`/`ne` are case-sensitive; `cont`/`ncont`/`like`/`nlike` are case-insensitive.
- A request without a response does not match positive `resp.*` clauses and **does** match
  negated ones (`resp.code.ne:200` matches a request with no response).
- `like` uses SQL wildcards (`%`, `_`).
- An unknown `preset:"name"` matches everything (no error).
- Results are ordered by `row.id` ascending.
