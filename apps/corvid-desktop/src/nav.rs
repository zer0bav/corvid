//! Pages of the app, grouped as in the sidebar.

use gpui_kit::assets::IconName;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Dashboard,
    Sitemap,
    Scopes,
    Filters,
    Intercept,
    History,
    WsHistory,
    MatchReplace,
    Replay,
    Automate,
    Decoder,
    Comparer,
    Sequencer,
    ParamDiscovery,
    Oob,
    Assistant,
    Intel,
    Search,
    Findings,
    Exports,
    Workflows,
    Projects,
    Environment,
    Files,
    Plugins,
    Settings,
}

pub struct NavGroup {
    pub label: &'static str,
    pub pages: &'static [Page],
}

pub const NAV: &[NavGroup] = &[
    NavGroup {
        label: "Overview",
        pages: &[Page::Dashboard, Page::Sitemap, Page::Scopes, Page::Filters],
    },
    NavGroup {
        label: "Proxy",
        pages: &[
            Page::Intercept,
            Page::History,
            Page::WsHistory,
            Page::MatchReplace,
        ],
    },
    NavGroup {
        label: "Testing",
        pages: &[
            Page::Replay,
            Page::Automate,
            Page::Decoder,
            Page::Comparer,
            Page::Sequencer,
            Page::ParamDiscovery,
            Page::Oob,
        ],
    },
    NavGroup {
        label: "AI",
        pages: &[Page::Assistant, Page::Intel],
    },
    NavGroup {
        label: "Logging",
        pages: &[Page::Search, Page::Findings, Page::Exports],
    },
    NavGroup {
        label: "Workflows",
        pages: &[Page::Workflows],
    },
    NavGroup {
        label: "Workspace",
        pages: &[
            Page::Projects,
            Page::Environment,
            Page::Files,
            Page::Plugins,
            Page::Settings,
        ],
    },
];

impl Page {
    /// Resolve a page from a short key (for the `CORVID_PAGE` dev override).
    pub fn from_key(key: &str) -> Option<Page> {
        NAV.iter().flat_map(|g| g.pages).copied().find(|p| {
            p.label().eq_ignore_ascii_case(key) || format!("{p:?}").eq_ignore_ascii_case(key)
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Page::Dashboard => "Dashboard",
            Page::Sitemap => "Sitemap",
            Page::Scopes => "Scopes",
            Page::Filters => "Filters",
            Page::Intercept => "Intercept",
            Page::History => "HTTP History",
            Page::WsHistory => "WS History",
            Page::MatchReplace => "Match & Replace",
            Page::Replay => "Replay",
            Page::Automate => "Automate",
            Page::Decoder => "Decoder",
            Page::Comparer => "Comparer",
            Page::Sequencer => "Sequencer",
            Page::ParamDiscovery => "Param Discovery",
            Page::Oob => "OOB Client",
            Page::Assistant => "AI Assistant",
            Page::Intel => "Traffic Intel",
            Page::Search => "Search",
            Page::Findings => "Findings",
            Page::Exports => "Exports",
            Page::Workflows => "Workflows",
            Page::Projects => "Projects",
            Page::Environment => "Environment",
            Page::Files => "Files",
            Page::Plugins => "Plugins",
            Page::Settings => "Settings",
        }
    }

    /// Sidebar / palette icon.
    pub fn icon(self) -> IconName {
        match self {
            Page::Dashboard => IconName::LayoutDashboard,
            Page::Sitemap => IconName::Network,
            Page::Scopes => IconName::Crosshair,
            Page::Filters => IconName::ListFilter,
            Page::Intercept => IconName::Hand,
            Page::History => IconName::ScrollText,
            Page::WsHistory => IconName::Cable,
            Page::MatchReplace => IconName::Replace,
            Page::Replay => IconName::Repeat,
            Page::Automate => IconName::Zap,
            Page::Decoder => IconName::Binary,
            Page::Comparer => IconName::GitCompare,
            Page::Sequencer => IconName::Activity,
            Page::ParamDiscovery => IconName::ScanSearch,
            Page::Oob => IconName::SatelliteDish,
            Page::Assistant => IconName::Sparkles,
            Page::Intel => IconName::Radar,
            Page::Search => IconName::Search,
            Page::Findings => IconName::Flag,
            Page::Exports => IconName::FileOutput,
            Page::Workflows => IconName::Workflow,
            Page::Projects => IconName::FolderKanban,
            Page::Environment => IconName::Variable,
            Page::Files => IconName::FileUp,
            Page::Plugins => IconName::Plug,
            Page::Settings => IconName::Settings,
        }
    }

    /// One line shown under the page title.
    pub fn description(self) -> &'static str {
        match self {
            Page::Dashboard => "Traffic at a glance for the current project",
            Page::Sitemap => "Hosts and paths seen through the proxy",
            Page::Scopes => "Allow and deny lists that decide what is in scope",
            Page::Filters => "Saved HTTPQL queries you can reuse anywhere",
            Page::Intercept => "Hold, edit and forward requests in flight",
            Page::History => "Every request that went through the proxy",
            Page::WsHistory => "WebSocket streams and their messages",
            Page::MatchReplace => "Rewrite requests and responses on the fly",
            Page::Replay => "Edit and resend requests by hand",
            Page::Automate => "Fuzz a request with payload lists",
            Page::Decoder => "Encode, decode and hash data",
            Page::Comparer => "Diff two requests or responses",
            Page::Sequencer => "Measure how random session tokens are",
            Page::ParamDiscovery => "Find hidden parameters a server accepts",
            Page::Oob => "Catch out-of-band DNS and HTTP callbacks",
            Page::Assistant => "Ask the AI about requests, findings and payloads",
            Page::Intel => {
                "Local model of your traffic: predicted endpoints, risky requests, anomalies"
            }
            Page::Search => "Full-text search over stored traffic",
            Page::Findings => "Issues reported by you, the scanner and workflows",
            Page::Exports => "Export traffic as cURL, Python, HAR, JSON or CSV",
            Page::Workflows => "Pure-Rust transform chains and active checks",
            Page::Projects => "Create, switch and manage projects",
            Page::Environment => "Variables substituted into requests as {{NAME}}",
            Page::Files => "Files served by the proxy at /files/<name>",
            Page::Plugins => "Installed plugin packages",
            Page::Settings => "Proxy, TLS, upstream, DNS and AI settings",
        }
    }

    /// Group label the page sits under in the sidebar.
    pub fn group(self) -> &'static str {
        NAV.iter()
            .find(|g| g.pages.contains(&self))
            .map(|g| g.label)
            .unwrap_or("")
    }
}
