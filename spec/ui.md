# UI feature inventory

Derived from the API surface (`graphql.schema.graphql`): every page below is backed by the
listed root fields. Layout and visual design are our own.

Shell: left sidebar (pages grouped), top bar (project switcher, intercept toggle, task
indicator), keyboard shortcuts, dark theme, sharp corners, opaque surfaces.

| Group | Page | Backing API | Status |
|-------|------|-------------|--------|
| Overview | Sitemap | `sitemapRootEntries`, `sitemapDescendantEntries` | M3 |
| Overview | Scopes | `scopes`, `createScope`… | M3 |
| Overview | Filters | `filterPresets`… | M3 |
| Proxy | Intercept | `interceptEntries`, `interceptStatus`, `forward/dropInterceptMessage` | M3 |
| Proxy | HTTP History | `requests`, `request`, `createdRequest`, `updatedRequest` | **M2** |
| Proxy | WS History | `streams`, `streamWsMessages` | M5 |
| Proxy | Match & Replace | `tamperRuleCollections`… | M4 |
| Testing | Replay | `replaySessions`, `startReplayTask`… | M3 |
| Testing | Automate | `automateSessions`, `startAutomateTask`… | M4 |
| Testing | Assistant | (AI) | out of scope |
| Logging | Search | `requests` with HTTPQL over raw | M4 |
| Logging | Findings | `findings`… | M4 |
| Logging | Exports | `dataExports`… | M4 |
| Workflows | Workflows | `workflows`, `workflowNodeDefinitions` | M6 |
| Workspace | Projects | `projects`, `createProject`… | **M2** |
| Workspace | Environment | `environments`… | M6 |
| Workspace | Files | `hostedFiles`… | M6 |
| Workspace | Plugins | `pluginPackages`… | M7 |
| Workspace | Settings | `instanceSettings`, CA download | M2 (CA) |

HTTP History columns: ID, Host, Method, Path, Query, Status, Length, Roundtrip, Ext, Source,
Created. Row actions: send to Replay / Automate, copy as cURL, set color, add to scope,
create finding. Detail: request/response split, raw view, headers view.
