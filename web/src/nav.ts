export interface NavItem {
  path: string;
  label: string;
  /** Milestone in which the page lands; undefined = available. */
  soon?: string;
}
export interface NavGroup { label: string; items: NavItem[] }

export const NAV: NavGroup[] = [
  { label: "Overview", items: [
    { path: "/sitemap", label: "Sitemap", soon: "M3" },
    { path: "/scopes", label: "Scopes", soon: "M3" },
    { path: "/filters", label: "Filters", soon: "M3" },
  ] },
  { label: "Proxy", items: [
    { path: "/intercept", label: "Intercept", soon: "M3" },
    { path: "/history", label: "HTTP History" },
    { path: "/ws-history", label: "WS History", soon: "M5" },
    { path: "/tamper", label: "Match & Replace", soon: "M4" },
  ] },
  { label: "Testing", items: [
    { path: "/replay", label: "Replay", soon: "M3" },
    { path: "/automate", label: "Automate", soon: "M4" },
  ] },
  { label: "Logging", items: [
    { path: "/search", label: "Search", soon: "M4" },
    { path: "/findings", label: "Findings", soon: "M4" },
    { path: "/exports", label: "Exports", soon: "M4" },
  ] },
  { label: "Workflows", items: [{ path: "/workflows", label: "Workflows", soon: "M6" }] },
  { label: "Workspace", items: [
    { path: "/projects", label: "Projects" },
    { path: "/environment", label: "Environment", soon: "M6" },
    { path: "/files", label: "Files", soon: "M6" },
    { path: "/plugins", label: "Plugins", soon: "M7" },
    { path: "/settings", label: "Settings" },
  ] },
];
