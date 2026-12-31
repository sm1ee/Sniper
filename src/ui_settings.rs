use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock};
use tracing::warn;
use uuid::Uuid;

use crate::agent::{Choice, Kind};

const UI_SETTINGS_FILE: &str = "ui-settings.json";
const DISPLAY_THEME_OPTIONS: &[&str] = &[
    "charcoal", "black", "graphite", "midnight", "slate", "obsidian", "dusk", "white", "paper",
    "snow", "ivory", "frost",
];
const DISPLAY_UI_FONT_OPTIONS: &[&str] = &[
    "plex",
    "system",
    "pretendard",
    "notokr",
    "applekr",
    "nanumgothic",
];
const DISPLAY_MONO_FONT_OPTIONS: &[&str] = &[
    "jetbrains",
    "sfmono",
    "plexmono",
    "d2coding",
    "nanumgothiccoding",
    "notomonokr",
];
const ACTIVE_TOOL_OPTIONS: &[&str] = &[
    "dashboard",
    "target",
    "proxy",
    "map",
    "fuzzer",
    "sequence",
    "recon",
    "templates",
    "access",
    "replay",
    "tools",
    "logger",
];
/// The orders the session list offers. "manual" is the dragged one.
const SESSION_SORT_OPTIONS: &[&str] = &["manual", "recent", "created", "name", "agent"];
/// What a row of the session list can say under its name, in the order the
/// list's menu offers them.
const SESSION_ROW_DETAIL_OPTIONS: &[&str] = &["domains", "captured", "created", "requests"];
const ACTIVE_PROXY_TAB_OPTIONS: &[&str] = &[
    "intercept",
    "http-history",
    "websockets-history",
    "tcp-history",
    "replace",
    "findings",
    "oast",
    "proxy-settings",
];
const WEBSOCKET_SORT_KEY_OPTIONS: &[&str] = &[
    "index",
    "host",
    "path",
    "status",
    "frame_count",
    "duration_ms",
    "started_at",
];
const HTTP_HISTORY_SORT_KEY_OPTIONS: &[&str] = &[
    "index",
    "host",
    "method",
    "path",
    "status",
    "length",
    "mime",
    "notes",
    "tls",
    "edited",
    "started_at",
];
const HTTP_HISTORY_METHOD_OPTIONS: &[&str] = &[
    "", "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS",
];
const HTTP_COLOR_TAG_OPTIONS: &[&str] = &["red", "orange", "yellow", "green", "blue", "purple"];
/// How HTTP history tints a row with passive scan findings: by its worst
/// severity, one of the colour tags, or not at all.
const FINDINGS_ROW_COLOR_OPTIONS: &[&str] = &[
    "severity", "red", "orange", "yellow", "green", "blue", "purple", "none",
];
const UI_SETTINGS_CLIENT_ID_MAX_CHARS: usize = 128;
const WEBSOCKET_QUERY_MAX_CHARS: usize = 512;
const HTTP_QUERY_MAX_CHARS: usize = 512;
const HTTP_FILTER_TEXT_MAX_CHARS: usize = 512;
const HTTP_FILTER_COLOR_TAG_MAX_COUNT: usize = 16;
const SERVICE_MAP_ENTRY_MAX_BYTES: usize = 300;
const SERVICE_MAP_ENTRY_MAX_COUNT: usize = 1000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplaySettingsSnapshot {
    pub size_px: u16,
    pub theme: String,
    pub ui_font: String,
    pub mono_font: String,
    /// Whether Render fetches the images, stylesheets and fonts a page names.
    /// Off by default: each one is a request to the target, or to any host the
    /// page chooses, that the operator did not send.
    pub render_resources: bool,
    pub findings_color: String,
}

impl Default for DisplaySettingsSnapshot {
    fn default() -> Self {
        Self {
            size_px: 12,
            theme: "charcoal".to_string(),
            ui_font: "plex".to_string(),
            mono_font: "jetbrains".to_string(),
            render_resources: false,
            findings_color: "severity".to_string(),
        }
    }
}

impl DisplaySettingsSnapshot {
    fn sanitized(self) -> Self {
        Self {
            size_px: self.size_px.clamp(8, 20),
            theme: sanitize_option(self.theme, "charcoal", DISPLAY_THEME_OPTIONS),
            ui_font: sanitize_option(self.ui_font, "plex", DISPLAY_UI_FONT_OPTIONS),
            mono_font: sanitize_option(self.mono_font, "jetbrains", DISPLAY_MONO_FONT_OPTIONS),
            render_resources: self.render_resources,
            findings_color: sanitize_option(
                self.findings_color,
                "severity",
                FINDINGS_ROW_COLOR_OPTIONS,
            ),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkbenchPaneWidthsSnapshot {
    pub request_percent: Option<u16>,
    pub response_percent: Option<u16>,
    pub inspector_width: Option<u16>,
}

impl WorkbenchPaneWidthsSnapshot {
    fn sanitized(self) -> Self {
        Self {
            request_percent: self
                .request_percent
                .filter(|width| *width > 0)
                .map(|width| width.clamp(18, 72)),
            response_percent: self
                .response_percent
                .filter(|width| *width > 0)
                .map(|width| width.clamp(18, 72)),
            inspector_width: self
                .inspector_width
                .filter(|width| *width > 0)
                .map(|width| width.clamp(240, 4_096)),
        }
    }

    fn is_empty(&self) -> bool {
        self.request_percent.is_none()
            && self.response_percent.is_none()
            && self.inspector_width.is_none()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpMimeFilterSnapshot {
    pub html: bool,
    pub script: bool,
    pub json: bool,
    pub css: bool,
    pub image: bool,
    pub websocket: bool,
    pub other: bool,
}

impl Default for HttpMimeFilterSnapshot {
    fn default() -> Self {
        Self {
            html: true,
            script: true,
            json: true,
            css: true,
            image: true,
            websocket: true,
            other: true,
        }
    }
}

impl HttpMimeFilterSnapshot {
    fn sanitized(self) -> Self {
        if self.html
            || self.script
            || self.json
            || self.css
            || self.image
            || self.websocket
            || self.other
        {
            self
        } else {
            Self::default()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpStatusFilterSnapshot {
    pub success: bool,
    pub redirect: bool,
    pub client_error: bool,
    pub server_error: bool,
    pub other: bool,
}

impl Default for HttpStatusFilterSnapshot {
    fn default() -> Self {
        Self {
            success: true,
            redirect: true,
            client_error: true,
            server_error: true,
            other: true,
        }
    }
}

impl HttpStatusFilterSnapshot {
    fn sanitized(self) -> Self {
        if self.success || self.redirect || self.client_error || self.server_error || self.other {
            self
        } else {
            Self::default()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpFilterSettingsSnapshot {
    pub in_scope_only: bool,
    pub hide_without_responses: bool,
    pub only_parameterized: bool,
    pub only_notes: bool,
    pub search_term: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub negative_search: bool,
    pub mime: HttpMimeFilterSnapshot,
    pub status: HttpStatusFilterSnapshot,
    pub hidden_extensions: String,
    pub hide_browser_requests: bool,
    pub hide_sent_by_checks: bool,
    pub port: String,
    pub color_tags: Vec<String>,
}

impl Default for HttpFilterSettingsSnapshot {
    fn default() -> Self {
        Self {
            in_scope_only: false,
            hide_without_responses: false,
            only_parameterized: false,
            only_notes: false,
            search_term: String::new(),
            regex: false,
            case_sensitive: false,
            negative_search: false,
            mime: HttpMimeFilterSnapshot::default(),
            status: HttpStatusFilterSnapshot::default(),
            hidden_extensions: "png,ico,css,woff,woff2,ttf,svg,jpg,jpeg,gif".to_string(),
            hide_browser_requests: true,
            hide_sent_by_checks: false,
            port: String::new(),
            color_tags: Vec::new(),
        }
    }
}

impl HttpFilterSettingsSnapshot {
    fn sanitized(self) -> Self {
        let mut seen = BTreeMap::new();
        let color_tags = self
            .color_tags
            .into_iter()
            .map(|tag| tag.trim().to_string())
            .filter(|tag| HTTP_COLOR_TAG_OPTIONS.contains(&tag.as_str()))
            .filter(|tag| seen.insert(tag.clone(), ()).is_none())
            .take(HTTP_FILTER_COLOR_TAG_MAX_COUNT)
            .collect();

        Self {
            in_scope_only: self.in_scope_only,
            hide_without_responses: self.hide_without_responses,
            only_parameterized: self.only_parameterized,
            only_notes: self.only_notes,
            search_term: trim_to_char_limit(self.search_term.trim(), HTTP_FILTER_TEXT_MAX_CHARS),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            negative_search: self.negative_search,
            mime: self.mime.sanitized(),
            status: self.status.sanitized(),
            hidden_extensions: trim_to_char_limit(
                self.hidden_extensions.trim(),
                HTTP_FILTER_TEXT_MAX_CHARS,
            ),
            hide_browser_requests: self.hide_browser_requests,
            hide_sent_by_checks: self.hide_sent_by_checks,
            port: trim_to_char_limit(self.port.trim(), HTTP_FILTER_TEXT_MAX_CHARS),
            color_tags,
        }
    }
}

/// Settings the server owns. The UI replaces the whole snapshot whenever it saves
/// anything (a column width, a filter), so a field it does not know about would be
/// reset every time. `replace_snapshot` therefore keeps these from the current copy,
/// and they change only through their own methods.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserSettingsSnapshot {
    /// The browser opened when none is named. Absent means automatic. A name rather
    /// than a `BrowserKind`: a name this build does not know (after a downgrade)
    /// must be dropped, not fail the parse and discard every other setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred: Option<String>,
    /// A browser starts with the sign-ins of all of Sniper's browsers of the
    /// same kind; see `LaunchContext::share_sign_ins`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub share_sign_ins: bool,
}

impl BrowserSettingsSnapshot {
    fn sanitized(self) -> Self {
        Self {
            preferred: self
                .preferred
                .map(|name| name.trim().to_ascii_lowercase())
                .filter(|name| crate::browser::BrowserKind::parse(name).is_some()),
            share_sign_ins: self.share_sign_ins,
        }
    }

    fn is_empty(&self) -> bool {
        self.preferred.is_none() && !self.share_sign_ins
    }
}

/// The agent, model and effort chosen last, which a new conversation starts
/// with. The server's own, as the browser settings are. Names rather than an
/// `agent::Choice`, for the reason `BrowserSettingsSnapshot::preferred` gives.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettingsSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl AgentSettingsSnapshot {
    fn sanitized(self) -> Self {
        if self.choice().is_none() {
            return Self::default();
        }
        let name = |name: Option<String>| {
            name.filter(|name| {
                (1..=200).contains(&name.len()) && !name.chars().any(char::is_control)
            })
        };
        Self {
            agent: self.agent,
            model: name(self.model),
            effort: name(self.effort),
        }
    }

    fn is_empty(&self) -> bool {
        self.agent.is_none()
    }

    pub fn choice(&self) -> Option<Choice> {
        Some(Choice {
            agent: Kind::parse(self.agent.as_deref()?)?,
            model: self.model.clone(),
            effort: self.effort.clone(),
            // Not kept: they cost more, so each session is asked for them.
            fast: None,
            helpers: None,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppUiSettingsSnapshot {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub client_version: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub server_revision: u64,
    pub display_settings: DisplaySettingsSnapshot,
    pub active_tool: String,
    pub active_proxy_tab: String,
    pub history_column_widths: BTreeMap<String, u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ws_column_widths: BTreeMap<String, u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_column_order: Vec<String>,
    /// The columns of the HTTP table that a person put away.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_hidden_columns: Vec<String>,
    pub http_query: String,
    /// The session that `http_query` and `websocket_query` were typed in. Empty
    /// from a version that did not say.
    pub search_session_id: String,
    pub http_method: String,
    pub http_sort_key: String,
    pub http_sort_direction: String,
    pub http_filter_settings: HttpFilterSettingsSnapshot,
    /// Marks HTTP history rows that have passive scan findings. A display
    /// overlay only: it never writes a record's notes or colour tag.
    pub http_show_findings: bool,
    /// Service Map's own display filter, as Burp keeps one for its site map: the
    /// HTTP history conditions, set apart so each view hides what suits it.
    pub service_map_filter_settings: HttpFilterSettingsSnapshot,
    /// Request kinds whose links the map does not draw: by default all but API
    /// calls, page navigations and other requests.
    pub service_map_hidden_link_kinds: Vec<String>,
    /// Service Map cards gather the origins of one site, except the leading
    /// origin's site and the sites listed in `service_map_expanded_sites`.
    pub service_map_group_sites: bool,
    pub service_map_expanded_sites: Vec<String>,
    /// Origins (`https://host`) and sites (`example.com`) the map hides in
    /// every session.
    pub service_map_hidden: Vec<String>,
    pub workbench_height: Option<u16>,
    #[serde(default, skip_serializing_if = "WorkbenchPaneWidthsSnapshot::is_empty")]
    pub workbench_pane_widths: WorkbenchPaneWidthsSnapshot,
    pub websocket_pane_width: Option<u16>,
    /// The Service Map inspector's width, once dragged.
    pub service_map_detail_width: Option<u16>,
    pub websocket_query: String,
    pub websocket_sort_key: String,
    pub websocket_sort_direction: String,
    pub websocket_in_scope_only: bool,
    pub websocket_live_only: bool,
    /// Replay's tabs wrap onto as many rows as they need, as Burp's "Wrapped"
    /// tab view does, rather than scrolling along one.
    pub replay_tabs_wrap: bool,
    /// Replay shows the response below the request rather than beside it.
    pub replay_stacked: bool,
    /// The request's share of those two panes, in percent, where a person
    /// dragged the divider.
    pub replay_request_percent: Option<f64>,
    /// An edit of a body in Replay or Intercept writes its Content-Length. Off
    /// to send a wrong one on purpose.
    pub auto_content_length: bool,
    /// The session list beside the workspace is put away.
    pub session_sidebar_hidden: bool,
    /// The groups of the session list that are folded shut, by name.
    pub session_groups_collapsed: Vec<String>,
    /// The list's own sections that are folded shut: "pinned", "sessions"
    /// for all the others, and "default" for the sessions in no group. They
    /// are not groups, so a group of the same name folds on its own.
    pub session_sections_collapsed: Vec<String>,
    /// The order a person dragged sessions into, by id. A session not listed
    /// comes before the listed ones of its group, newest first.
    pub session_order: Vec<String>,
    /// The groups a person made or dragged in the list, in their order. The
    /// list keeps these while no session is in them. A group not listed
    /// comes after, by name, and lasts while a session carries its name.
    pub session_group_order: Vec<String>,
    /// The group that Default, the folder of the sessions in no group, was
    /// left under. Empty is no group: Default is the first folder.
    pub session_default_after: String,
    /// The width a person dragged the session list to.
    pub session_sidebar_width: Option<u16>,
    /// The sessions kept at the top of the list, by id, in the order pinned.
    pub session_pinned: Vec<String>,
    /// How the list orders the sessions of each group. "manual" is the order
    /// they were dragged into.
    pub session_sort: String,
    /// What a row of the list says under its session's name, in the order
    /// the list's menu offers them. A file from before the choice has the
    /// domains, which is what a row showed then; an empty list shows nothing.
    pub session_row_details: Vec<String>,
    /// Whether the Agent panel leaves the steps that are over open.
    pub agent_steps_open: bool,
    pub websocket_stack_height: Option<u16>,
    pub ws_replay_left_width: Option<u16>,
    pub ws_replay_frame_detail_height: Option<u16>,
    #[serde(default, skip_serializing_if = "BrowserSettingsSnapshot::is_empty")]
    pub browser: BrowserSettingsSnapshot,
    #[serde(default, skip_serializing_if = "AgentSettingsSnapshot::is_empty")]
    pub agent: AgentSettingsSnapshot,
}

impl Default for AppUiSettingsSnapshot {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_version: 0,
            server_revision: 0,
            display_settings: DisplaySettingsSnapshot::default(),
            active_tool: "proxy".to_string(),
            active_proxy_tab: "http-history".to_string(),
            history_column_widths: default_history_column_widths(),
            ws_column_widths: default_ws_column_widths(),
            history_column_order: Vec::new(),
            history_hidden_columns: Vec::new(),
            http_query: String::new(),
            search_session_id: String::new(),
            http_method: String::new(),
            http_sort_key: "index".to_string(),
            http_sort_direction: "desc".to_string(),
            http_filter_settings: HttpFilterSettingsSnapshot::default(),
            http_show_findings: true,
            service_map_filter_settings: HttpFilterSettingsSnapshot::default(),
            service_map_hidden_link_kinds: vec!["frame".into(), "script".into(), "static".into()],
            service_map_group_sites: true,
            service_map_expanded_sites: Vec::new(),
            service_map_hidden: Vec::new(),
            workbench_height: None,
            workbench_pane_widths: WorkbenchPaneWidthsSnapshot::default(),
            websocket_pane_width: None,
            service_map_detail_width: None,
            websocket_query: String::new(),
            websocket_sort_key: "started_at".to_string(),
            websocket_sort_direction: "desc".to_string(),
            websocket_in_scope_only: false,
            websocket_live_only: false,
            replay_tabs_wrap: false,
            replay_stacked: false,
            replay_request_percent: None,
            auto_content_length: true,
            session_sidebar_hidden: false,
            session_groups_collapsed: Vec::new(),
            session_sections_collapsed: Vec::new(),
            session_order: Vec::new(),
            session_group_order: Vec::new(),
            session_default_after: String::new(),
            session_sidebar_width: None,
            session_pinned: Vec::new(),
            session_sort: "manual".to_string(),
            session_row_details: vec!["domains".to_string()],
            agent_steps_open: false,
            websocket_stack_height: None,
            ws_replay_left_width: None,
            ws_replay_frame_detail_height: None,
            browser: BrowserSettingsSnapshot::default(),
            agent: AgentSettingsSnapshot::default(),
        }
    }
}

impl AppUiSettingsSnapshot {
    fn sanitized(self) -> Self {
        let mut sanitized = Self::default();

        sanitized.client_id =
            trim_to_char_limit(self.client_id.trim(), UI_SETTINGS_CLIENT_ID_MAX_CHARS);
        sanitized.client_version = self.client_version;
        sanitized.server_revision = self.server_revision;
        sanitized.display_settings = self.display_settings.sanitized();
        sanitized.active_tool = sanitize_option(self.active_tool, "proxy", ACTIVE_TOOL_OPTIONS);
        sanitized.active_proxy_tab = sanitize_option(
            self.active_proxy_tab,
            "http-history",
            ACTIVE_PROXY_TAB_OPTIONS,
        );
        sanitized.http_query = trim_to_char_limit(self.http_query.trim(), HTTP_QUERY_MAX_CHARS);
        sanitized.search_session_id = sanitize_session_ids(vec![self.search_session_id])
            .pop()
            .unwrap_or_default();
        sanitized.http_method = sanitize_option(
            self.http_method.trim().to_ascii_uppercase(),
            "",
            HTTP_HISTORY_METHOD_OPTIONS,
        );
        sanitized.http_sort_key =
            sanitize_option(self.http_sort_key, "index", HTTP_HISTORY_SORT_KEY_OPTIONS);
        sanitized.http_sort_direction =
            sanitize_option(self.http_sort_direction, "desc", &["asc", "desc"]);
        sanitized.http_filter_settings = self.http_filter_settings.sanitized();
        sanitized.http_show_findings = self.http_show_findings;
        sanitized.service_map_filter_settings = self.service_map_filter_settings.sanitized();
        sanitized.service_map_hidden_link_kinds = crate::service_map::REQUEST_KINDS
            .iter()
            .filter(|kind| {
                self.service_map_hidden_link_kinds
                    .iter()
                    .any(|hidden| hidden == *kind)
            })
            .map(|kind| kind.to_string())
            .collect();
        sanitized.service_map_group_sites = self.service_map_group_sites;
        sanitized.service_map_expanded_sites =
            sanitize_map_entries(self.service_map_expanded_sites);
        sanitized.service_map_hidden = sanitize_map_entries(self.service_map_hidden);
        sanitized.workbench_height = self
            .workbench_height
            .filter(|height| *height > 0)
            .map(|height| height.min(4_096));
        sanitized.workbench_pane_widths = self.workbench_pane_widths.sanitized();
        sanitized.websocket_pane_width = self
            .websocket_pane_width
            .filter(|width| *width > 0)
            .map(|width| width.clamp(300, 4_096));
        sanitized.service_map_detail_width = self
            .service_map_detail_width
            .filter(|width| *width > 0)
            .map(|width| width.clamp(260, 4_096));
        sanitized.websocket_query =
            trim_to_char_limit(self.websocket_query.trim(), WEBSOCKET_QUERY_MAX_CHARS);
        sanitized.websocket_sort_key = sanitize_option(
            self.websocket_sort_key,
            "started_at",
            WEBSOCKET_SORT_KEY_OPTIONS,
        );
        sanitized.websocket_sort_direction =
            sanitize_option(self.websocket_sort_direction, "desc", &["asc", "desc"]);
        sanitized.websocket_in_scope_only = self.websocket_in_scope_only;
        sanitized.websocket_live_only = self.websocket_live_only;
        sanitized.replay_tabs_wrap = self.replay_tabs_wrap;
        sanitized.replay_stacked = self.replay_stacked;
        sanitized.replay_request_percent = self
            .replay_request_percent
            .map(|percent| percent.clamp(20.0, 80.0));
        sanitized.auto_content_length = self.auto_content_length;
        sanitized.session_sidebar_hidden = self.session_sidebar_hidden;
        sanitized.session_groups_collapsed = sanitize_group_names(self.session_groups_collapsed);
        sanitized.session_sections_collapsed = ["pinned", "sessions", "default"]
            .into_iter()
            .filter(|section| {
                self.session_sections_collapsed
                    .iter()
                    .any(|name| name == section)
            })
            .map(str::to_owned)
            .collect();
        sanitized.session_group_order = sanitize_group_names(self.session_group_order);
        sanitized.session_default_after = sanitize_group_names(vec![self.session_default_after])
            .pop()
            .unwrap_or_default();
        sanitized.session_order = sanitize_session_ids(self.session_order);
        sanitized.session_sidebar_width = self
            .session_sidebar_width
            .filter(|width| *width > 0)
            .map(|width| width.clamp(160, 480));
        sanitized.session_pinned = sanitize_session_ids(self.session_pinned);
        sanitized.session_sort = sanitize_option(self.session_sort, "manual", SESSION_SORT_OPTIONS);
        sanitized.session_row_details = SESSION_ROW_DETAIL_OPTIONS
            .iter()
            .filter(|option| self.session_row_details.iter().any(|name| name == *option))
            .map(|option| option.to_string())
            .collect();
        sanitized.agent_steps_open = self.agent_steps_open;
        sanitized.websocket_stack_height = self
            .websocket_stack_height
            .filter(|height| *height > 0)
            .map(|height| height.clamp(160, 4_096));
        sanitized.ws_replay_left_width = self
            .ws_replay_left_width
            .filter(|width| *width > 0)
            .map(|width| width.clamp(280, 4_096));
        sanitized.ws_replay_frame_detail_height = self
            .ws_replay_frame_detail_height
            .filter(|height| *height > 0)
            .map(|height| height.clamp(120, 4_096));

        for (key, value) in self.history_column_widths {
            if !key.trim().is_empty() {
                sanitized.history_column_widths.insert(key, value.max(1));
            }
        }

        for (key, value) in self.ws_column_widths {
            if !key.trim().is_empty() {
                sanitized.ws_column_widths.insert(key, value.max(1));
            }
        }

        sanitized.history_column_order = self
            .history_column_order
            .into_iter()
            .filter(|key| !key.trim().is_empty())
            .collect();
        sanitized.history_hidden_columns = self
            .history_hidden_columns
            .into_iter()
            .filter(|key| !key.trim().is_empty())
            .collect();
        // Copied here because this is also what reads the file back: a field left out
        // would be written and then lost the next time the app starts.
        sanitized.browser = self.browser.sanitized();
        sanitized.agent = self.agent.sanitized();

        sanitized
    }
}

pub struct AppUiSettingsStore {
    path: PathBuf,
    inner: Arc<RwLock<AppUiSettingsSnapshot>>,
    write_lock: Arc<Mutex<()>>,
}

impl AppUiSettingsStore {
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        let snapshot = load_ui_settings_snapshot(data_dir)?;
        Ok(Self {
            path: ui_settings_path(data_dir),
            inner: Arc::new(RwLock::new(snapshot)),
            write_lock: Arc::new(Mutex::new(())),
        })
    }

    pub async fn snapshot(&self) -> AppUiSettingsSnapshot {
        self.inner.read().await.clone()
    }

    pub async fn replace_snapshot(
        &self,
        snapshot: AppUiSettingsSnapshot,
    ) -> Result<AppUiSettingsSnapshot> {
        let write_guard = self.write_lock.clone().lock_owned().await;
        let next = snapshot.sanitized();
        let next = {
            let current = self.inner.read().await;
            let same_client = !next.client_id.is_empty() && next.client_id == current.client_id;
            // Only a later edit from this same window can have an older
            // baseline. No window could have loaded a future revision.
            if next.server_revision > current.server_revision
                || (same_client && next.client_version <= current.client_version)
                || (!same_client && next.server_revision != current.server_revision)
            {
                return Ok(current.clone());
            }
            let mut next = next;
            // Whatever the client sent for a server-owned setting is ignored.
            next.browser = current.browser.clone();
            next.agent = current.agent.clone();
            next.server_revision = current
                .server_revision
                .checked_add(1)
                .context("UI settings revision is exhausted")?;
            next
        };
        self.commit(next, write_guard).await
    }

    /// Change the preferred browser without going through a whole-snapshot replace,
    /// so it can neither be clobbered by the UI nor race a read-modify-write from the
    /// CLI. `None` means automatic.
    ///
    /// The revision is left alone on purpose. It exists so a stale copy of what the
    /// UI owns cannot overwrite a newer one. This setting is not the UI's, and
    /// bumping it would make a UI that loaded a moment ago look stale: its next save,
    /// a column width or a filter, would be refused and replaced by the server copy.
    pub async fn set_browser_preferred(&self, preferred: Option<String>) -> Result<Option<String>> {
        let write_guard = self.write_lock.clone().lock_owned().await;
        let preferred = BrowserSettingsSnapshot {
            preferred,
            ..Default::default()
        }
        .sanitized()
        .preferred;
        let mut next = self.inner.read().await.clone();
        next.browser.preferred = preferred;
        Ok(self.commit(next, write_guard).await?.browser.preferred)
    }

    /// Turn sign-in sharing on or off, kept as the preferred browser is: a
    /// whole-snapshot save from the UI cannot change it, and the revision stays.
    pub async fn set_browser_share_sign_ins(&self, enabled: bool) -> Result<bool> {
        let write_guard = self.write_lock.clone().lock_owned().await;
        let mut next = self.inner.read().await.clone();
        next.browser.share_sign_ins = enabled;
        Ok(self.commit(next, write_guard).await?.browser.share_sign_ins)
    }

    /// Keep the agent, model and effort chosen last, as the browser settings
    /// are kept.
    pub async fn set_agent_choice(&self, choice: &Choice) -> Result<()> {
        let write_guard = self.write_lock.clone().lock_owned().await;
        let mut next = self.inner.read().await.clone();
        next.agent = AgentSettingsSnapshot {
            agent: Some(choice.agent.id().to_string()),
            model: choice.model.clone(),
            effort: choice.effort.clone(),
        }
        .sanitized();
        self.commit(next, write_guard).await.map(|_| ())
    }

    async fn commit(
        &self,
        next: AppUiSettingsSnapshot,
        write_guard: OwnedMutexGuard<()>,
    ) -> Result<AppUiSettingsSnapshot> {
        let path = self.path.clone();
        let inner = Arc::clone(&self.inner);
        // A disconnected request drops only the waiter. The writer keeps
        // exclusive ownership through rename, publication and directory sync.
        tokio::task::spawn_blocking(move || {
            let _write_guard = write_guard;
            replace_ui_settings_file(&path, &next)?;
            // Even if directory sync fails, the new revision is visible and
            // the following edit must start from it.
            *inner.blocking_write() = next.clone();
            sync_ui_settings_directory(&path)?;
            Ok(next)
        })
        .await
        .context("UI settings writer task failed")?
    }
}

fn ui_settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UI_SETTINGS_FILE)
}

fn load_ui_settings_snapshot(data_dir: &Path) -> Result<AppUiSettingsSnapshot> {
    fs::create_dir_all(data_dir).with_context(|| {
        format!(
            "failed to create ui settings directory {}",
            data_dir.display()
        )
    })?;
    let path = ui_settings_path(data_dir);

    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<AppUiSettingsSnapshot>(&bytes)
            .map(|snapshot| {
                let mut snapshot = snapshot.sanitized();
                // Loaded preferences must reject revision-zero defaults from a page
                // that has not fetched them yet, including files predating revisions.
                snapshot.server_revision = snapshot.server_revision.max(1);
                snapshot
            })
            .or_else(|error| {
                warn!(
                    line = error.line(),
                    column = error.column(),
                    path = %path.display(),
                    "discarding corrupt ui settings"
                );
                move_corrupt_ui_settings_aside(data_dir, &path)?;
                let snapshot = AppUiSettingsSnapshot::default();
                persist_ui_settings(&path, &snapshot)?;
                Ok(snapshot)
            }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let snapshot = AppUiSettingsSnapshot::default();
            persist_ui_settings(&path, &snapshot)?;
            Ok(snapshot)
        }
        Err(error) if path.is_dir() => {
            warn!(
                ?error,
                path = %path.display(),
                "discarding unreadable ui settings"
            );
            move_corrupt_ui_settings_aside(data_dir, &path)?;
            let snapshot = AppUiSettingsSnapshot::default();
            persist_ui_settings(&path, &snapshot)?;
            Ok(snapshot)
        }
        Err(error) => {
            Err(error).with_context(|| format!("failed to read ui settings {}", path.display()))
        }
    }
}

fn persist_ui_settings(path: &Path, snapshot: &AppUiSettingsSnapshot) -> Result<()> {
    replace_ui_settings_file(path, snapshot)?;
    sync_ui_settings_directory(path)
}

fn replace_ui_settings_file(path: &Path, snapshot: &AppUiSettingsSnapshot) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create ui settings directory {}",
                parent.display()
            )
        })?;
    }

    let data = serde_json::to_vec_pretty(snapshot).context("failed to serialize ui settings")?;
    let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let mut tmp_guard = TempUiSettingsFile(Some(tmp_path.clone()));
    {
        let mut file = fs::File::create(&tmp_path)
            .with_context(|| format!("failed to write ui settings {}", tmp_path.display()))?;
        file.write_all(&data)
            .with_context(|| format!("failed to write ui settings {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync ui settings {}", tmp_path.display()))?;
    }
    if path.is_dir() {
        warn!(
            path = %path.display(),
            "moving directory ui settings aside before replace"
        );
        if let Some(parent) = path.parent() {
            move_corrupt_ui_settings_aside(parent, path)?;
        }
    }
    crate::platform::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed to rename ui settings {} to {}",
            tmp_path.display(),
            path.display()
        )
    })?;
    tmp_guard.0 = None;
    Ok(())
}

fn sync_ui_settings_directory(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        sync_directory(parent, "ui settings directory")?;
    }
    Ok(())
}

struct TempUiSettingsFile(Option<PathBuf>);

impl Drop for TempUiSettingsFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

fn move_corrupt_ui_settings_aside(data_dir: &Path, path: &Path) -> Result<()> {
    let corrupt_path = data_dir.join(format!(".ui-settings.corrupt-{}.json", Uuid::new_v4()));
    #[cfg(test)]
    let result = tests::check_backup_rename(path)
        .and_then(|()| crate::platform::rename(path, &corrupt_path));
    #[cfg(not(test))]
    let result = crate::platform::rename(path, &corrupt_path);
    // Recovery must not discard the only copy when its backup cannot be created.
    result.with_context(|| {
        format!(
            "failed to move corrupt ui settings {} to {}",
            path.display(),
            corrupt_path.display()
        )
    })
}

use crate::platform::sync_directory_with_context as sync_directory;

fn sanitize_string(value: String, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_option(value: String, fallback: &str, allowed: &[&str]) -> String {
    let trimmed = sanitize_string(value, fallback);
    if allowed.contains(&trimmed.as_str()) {
        trimmed
    } else {
        fallback.to_string()
    }
}

/// Service Map site and origin lists: lowercase, unique and bounded, without
/// the spaces or control characters no origin or host contains.
fn sanitize_map_entries(entries: Vec<String>) -> Vec<String> {
    let mut seen = BTreeMap::new();
    entries
        .into_iter()
        .map(|entry| entry.trim().to_ascii_lowercase())
        .filter(|entry| {
            !entry.is_empty()
                && entry.len() <= SERVICE_MAP_ENTRY_MAX_BYTES
                && !entry.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .filter(|entry| seen.insert(entry.clone(), ()).is_none())
        .take(SERVICE_MAP_ENTRY_MAX_COUNT)
        .collect()
}

/// Sessions the list keeps a place for: ids only, each once, and bounded.
fn sanitize_session_ids(ids: Vec<String>) -> Vec<String> {
    let mut seen = BTreeMap::new();
    ids.into_iter()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .filter(|id| seen.insert(id.clone(), ()).is_none())
        .take(2_000)
        .collect()
}

/// Folded session groups: trimmed, unique and bounded, as a group's name is
/// when a session is put in it.
fn sanitize_group_names(names: Vec<String>) -> Vec<String> {
    let mut seen = BTreeMap::new();
    names
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control))
        .filter(|name| seen.insert(name.clone(), ()).is_none())
        .take(200)
        .collect()
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn trim_to_char_limit(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn default_history_column_widths() -> BTreeMap<String, u16> {
    BTreeMap::from([
        ("host".to_string(), 320),
        ("index".to_string(), 48),
        ("length".to_string(), 104),
        ("method".to_string(), 110),
        ("mime".to_string(), 128),
        ("notes".to_string(), 220),
        ("path".to_string(), 420),
        ("started_at".to_string(), 176),
        ("status".to_string(), 110),
        ("tls".to_string(), 92),
    ])
}

fn default_ws_column_widths() -> BTreeMap<String, u16> {
    BTreeMap::from([
        ("duration_ms".to_string(), 90),
        ("frame_count".to_string(), 72),
        ("host".to_string(), 260),
        ("index".to_string(), 48),
        ("started_at".to_string(), 150),
        ("status".to_string(), 62),
    ])
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        path::{Path, PathBuf},
        sync::{LazyLock, Mutex},
    };

    use super::{AgentSettingsSnapshot, AppUiSettingsSnapshot, AppUiSettingsStore, Choice, Kind};

    static BACKUP_FAILURE_PATHS: LazyLock<Mutex<BTreeMap<PathBuf, usize>>> =
        LazyLock::new(|| Mutex::new(BTreeMap::new()));

    pub(super) fn check_backup_rename(path: &Path) -> std::io::Result<()> {
        let should_fail = {
            let mut paths = BACKUP_FAILURE_PATHS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(attempts) = paths.get_mut(path) {
                *attempts += 1;
                true
            } else {
                false
            }
        };
        if should_fail {
            Err(std::io::Error::other("injected ui settings backup failure"))
        } else {
            Ok(())
        }
    }

    struct BackupRenameFailure(PathBuf);

    impl BackupRenameFailure {
        fn new(path: &Path) -> Self {
            let previous = BACKUP_FAILURE_PATHS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(path.to_path_buf(), 0);
            assert!(
                previous.is_none(),
                "backup failure is already armed for this path"
            );
            Self(path.to_path_buf())
        }

        fn attempts(&self) -> usize {
            *BACKUP_FAILURE_PATHS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&self.0)
                .unwrap()
        }
    }

    impl Drop for BackupRenameFailure {
        fn drop(&mut self) {
            BACKUP_FAILURE_PATHS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&self.0);
        }
    }

    struct TestDataDir(PathBuf);

    impl TestDataDir {
        fn new() -> Self {
            let path = temp_data_dir();
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDataDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn directory_entries(path: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn saved_settings_fixture(metadata: serde_json::Value) -> Vec<u8> {
        let mut value = serde_json::json!({
            "display_settings": {
                "theme": "paper", "size_px": 16, "ui_font": "system",
                "mono_font": "sfmono", "render_resources": true
            },
            "active_tool": "replay",
            "active_proxy_tab": "websockets-history",
            "history_column_widths": {"host": 444},
            "ws_column_widths": {"frame_count": 123},
            "history_column_order": ["path", "host"],
            "http_query": "saved query",
            "http_method": "POST",
            "http_sort_key": "edited",
            "http_sort_direction": "asc",
            "http_filter_settings": {"only_notes": true, "color_tags": ["blue"]},
            "workbench_height": 777,
            "workbench_pane_widths": {
                "request_percent": 34, "response_percent": 41, "inspector_width": 390
            },
            "websocket_pane_width": 444,
            "websocket_query": "saved frames",
            "websocket_sort_key": "host",
            "websocket_sort_direction": "asc",
            "websocket_in_scope_only": true,
            "websocket_live_only": true,
            "websocket_stack_height": 345,
            "ws_replay_left_width": 555,
            "ws_replay_frame_detail_height": 222,
            "browser": {"preferred": "chrome"}
        });
        value
            .as_object_mut()
            .unwrap()
            .extend(metadata.as_object().unwrap().clone());
        serde_json::to_vec_pretty(&value).unwrap()
    }

    #[tokio::test]
    async fn ui_settings_loaded_legacy_snapshot_rejects_early_defaults_without_writes() {
        for metadata in [
            serde_json::json!({}),
            serde_json::json!({"server_revision": 0, "client_id": "", "client_version": 0}),
            serde_json::json!({"server_revision": 0, "client_id": "old-page", "client_version": 5}),
        ] {
            let data_dir = TestDataDir::new();
            let path = data_dir.0.join(super::UI_SETTINGS_FILE);
            let original = saved_settings_fixture(metadata);
            std::fs::write(&path, &original).unwrap();
            let mut expected = serde_json::from_slice::<AppUiSettingsSnapshot>(&original)
                .unwrap()
                .sanitized();
            expected.server_revision = 1;
            let expected_json = serde_json::to_value(&expected).unwrap();

            // Each restart must protect the unchanged legacy file without migrating it.
            for _ in 0..2 {
                let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
                assert_eq!(std::fs::read(&path).unwrap(), original);
                for client_id in ["fresh-page", ""] {
                    let early = AppUiSettingsSnapshot {
                        client_id: client_id.to_string(),
                        client_version: 1,
                        ..AppUiSettingsSnapshot::default()
                    };
                    let rejected = store.replace_snapshot(early).await.unwrap();
                    assert_eq!(rejected.display_settings.theme, "paper");
                    assert_eq!(serde_json::to_value(rejected).unwrap(), expected_json);
                    assert_eq!(
                        serde_json::to_value(store.snapshot().await).unwrap(),
                        expected_json
                    );
                    assert_eq!(std::fs::read(&path).unwrap(), original);
                }
                assert_eq!(
                    directory_entries(&data_dir.0),
                    vec![super::UI_SETTINGS_FILE]
                );
            }

            let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
            let mut fetched = store.snapshot().await;
            fetched.client_id = "fresh-page".to_string();
            fetched.client_version = 1;
            fetched.http_query = "intentional edit".to_string();
            // A whole-snapshot save still cannot change the server-owned browser.
            fetched.browser.preferred = Some("ego".to_string());
            let saved = store.replace_snapshot(fetched).await.unwrap();
            expected.client_id = "fresh-page".to_string();
            expected.client_version = 1;
            expected.server_revision = 2;
            expected.http_query = "intentional edit".to_string();
            let expected_json = serde_json::to_value(expected).unwrap();
            assert_eq!(serde_json::to_value(&saved).unwrap(), expected_json);
            let saved_bytes = std::fs::read(&path).unwrap();
            assert_ne!(saved_bytes, original);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&saved_bytes).unwrap(),
                expected_json
            );
            drop(store);
            let restarted = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
            assert_eq!(
                serde_json::to_value(restarted.snapshot().await).unwrap(),
                expected_json
            );
            assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
        }
    }

    #[tokio::test]
    async fn ui_settings_loaded_browser_change_keeps_fetched_revision_saves_valid() {
        for client_id in ["fresh-page", ""] {
            let data_dir = TestDataDir::new();
            let path = data_dir.0.join(super::UI_SETTINGS_FILE);
            std::fs::write(&path, saved_settings_fixture(serde_json::json!({}))).unwrap();
            let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
            let mut fetched = store.snapshot().await;
            assert_eq!(fetched.server_revision, 1);
            fetched.client_id = client_id.to_string();
            fetched.client_version = 1;
            fetched.http_query = "intentional edit".to_string();

            store
                .set_browser_preferred(Some("ego".to_string()))
                .await
                .unwrap();
            assert_eq!(store.snapshot().await.server_revision, 1);
            let saved = store.replace_snapshot(fetched.clone()).await.unwrap();
            fetched.server_revision = 2;
            fetched.browser.preferred = Some("ego".to_string());
            let expected_json = serde_json::to_value(fetched).unwrap();
            assert_eq!(serde_json::to_value(saved).unwrap(), expected_json);
            drop(store);
            let restarted = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
            assert_eq!(
                serde_json::to_value(restarted.snapshot().await).unwrap(),
                expected_json
            );
        }
    }

    #[tokio::test]
    async fn ui_settings_loaded_positive_revision_and_identity_are_unchanged() {
        for revision in [1, 7, u64::MAX] {
            for metadata in [
                serde_json::json!({"server_revision": revision}),
                serde_json::json!({"server_revision": revision, "client_id": "old-page", "client_version": 5}),
            ] {
                let data_dir = TestDataDir::new();
                let path = data_dir.0.join(super::UI_SETTINGS_FILE);
                let original = saved_settings_fixture(metadata);
                std::fs::write(&path, &original).unwrap();
                let expected = serde_json::from_slice::<AppUiSettingsSnapshot>(&original)
                    .unwrap()
                    .sanitized();
                let expected_json = serde_json::to_value(expected).unwrap();
                for _ in 0..2 {
                    let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
                    assert_eq!(
                        serde_json::to_value(store.snapshot().await).unwrap(),
                        expected_json
                    );
                    let rejected = store
                        .replace_snapshot(AppUiSettingsSnapshot::default())
                        .await
                        .unwrap();
                    assert_eq!(serde_json::to_value(rejected).unwrap(), expected_json);
                    assert_eq!(std::fs::read(&path).unwrap(), original);
                }
                assert_eq!(
                    directory_entries(&data_dir.0),
                    vec![super::UI_SETTINGS_FILE]
                );
            }
        }
    }

    async fn wait_for_first_replacement(path: &Path) {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let bytes = std::fs::read(path).unwrap();
                let disk: AppUiSettingsSnapshot = serde_json::from_slice(&bytes).unwrap();
                if disk.browser.preferred.is_some() || disk.server_revision == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ui_settings_cancelled_waiter_cannot_undo_a_visible_save() {
        for browser_change in [false, true] {
            let dir = TestDataDir::new();
            let store = std::sync::Arc::new(AppUiSettingsStore::load_or_create(&dir.0).unwrap());
            let mut edit = store.snapshot().await;
            edit.display_settings.theme = "paper".into();
            let reader = store.inner.read().await;
            let writer = tokio::spawn({
                let store = store.clone();
                async move {
                    if browser_change {
                        store
                            .set_browser_preferred(Some("chrome".into()))
                            .await
                            .unwrap();
                    } else {
                        store.replace_snapshot(edit).await.unwrap();
                    }
                }
            });
            // Hold a reader past rename, then disconnect while publication waits.
            wait_for_first_replacement(&store.path).await;
            writer.abort();
            assert!(writer.await.unwrap_err().is_cancelled());
            drop(reader);
            // A later edit must start from the committed copy, even across a restart.
            if browser_change {
                let mut later = AppUiSettingsSnapshot::default();
                later.display_settings.theme = "paper".into();
                store.replace_snapshot(later).await.unwrap();
            } else {
                store
                    .set_browser_preferred(Some("chrome".into()))
                    .await
                    .unwrap();
            }
            let live = store.snapshot().await;
            drop(store);
            let restarted = AppUiSettingsStore::load_or_create(&dir.0).unwrap();
            for saved in [live, restarted.snapshot().await] {
                assert_eq!(saved.display_settings.theme, "paper");
                assert_eq!(saved.browser.preferred.as_deref(), Some("chrome"));
                assert_eq!(saved.server_revision, 1);
            }
        }
    }

    // A window that loaded before the switch was turned on saves its whole
    // snapshot later; that save must not turn it off again.
    #[tokio::test]
    async fn sharing_sign_ins_is_off_until_set_and_a_ui_save_keeps_it() {
        let dir = TestDataDir::new();
        let store = AppUiSettingsStore::load_or_create(&dir.0).unwrap();
        let mut loaded = store.snapshot().await;
        assert!(!loaded.browser.share_sign_ins);

        assert!(store.set_browser_share_sign_ins(true).await.unwrap());
        loaded.display_settings.theme = "paper".into();
        let saved = store.replace_snapshot(loaded).await.unwrap();

        assert_eq!(saved.display_settings.theme, "paper");
        assert!(saved.browser.share_sign_ins);
        drop(store);
        let restarted = AppUiSettingsStore::load_or_create(&dir.0).unwrap();
        assert!(restarted.snapshot().await.browser.share_sign_ins);
        assert!(!restarted.set_browser_share_sign_ins(false).await.unwrap());
        assert!(!restarted.snapshot().await.browser.share_sign_ins);
    }

    #[tokio::test]
    async fn the_agent_chosen_last_outlives_a_ui_save_and_a_restart() {
        let dir = TestDataDir::new();
        let store = AppUiSettingsStore::load_or_create(&dir.0).unwrap();
        let mut loaded = store.snapshot().await;
        assert_eq!(loaded.agent.choice(), None);

        let mut choice = Choice {
            agent: Kind::Codex,
            model: Some("gpt-old".into()),
            effort: Some("high".into()),
            fast: Some(true),
            helpers: Some(true),
        };
        store.set_agent_choice(&choice).await.unwrap();
        // Another session does not start with what costs more.
        (choice.fast, choice.helpers) = (None, None);
        loaded.display_settings.theme = "paper".into();
        store.replace_snapshot(loaded).await.unwrap();
        drop(store);
        let restarted = AppUiSettingsStore::load_or_create(&dir.0).unwrap();
        assert_eq!(restarted.snapshot().await.agent.choice(), Some(choice));
    }

    #[test]
    fn an_agent_nobody_knows_is_no_choice() {
        let kept = |agent: &str, model: &str| {
            AgentSettingsSnapshot {
                agent: Some(agent.into()),
                model: Some(model.into()),
                effort: None,
            }
            .sanitized()
        };
        assert!(kept("gemini", "pro").is_empty());
        assert_eq!(kept("claude", "opus").model.as_deref(), Some("opus"));
        assert_eq!(kept("claude", "a\nb").model, None);
    }

    #[tokio::test]
    async fn ui_settings_failed_directory_sync_keeps_the_visible_revision() {
        let root = TestDataDir::new();
        let dir = root.0.join("settings");
        let moved = root.0.join("moved");
        let store = std::sync::Arc::new(AppUiSettingsStore::load_or_create(&dir).unwrap());
        let mut edit = store.snapshot().await;
        edit.display_settings.theme = "paper".into();
        let reader = store.inner.read().await;
        let writer = tokio::spawn({
            let store = store.clone();
            async move { store.replace_snapshot(edit).await }
        });
        wait_for_first_replacement(&store.path).await;
        // The file is in place. Make the directory unavailable only for sync.
        std::fs::rename(&dir, &moved).unwrap();
        drop(reader);
        let error = writer.await.unwrap().unwrap_err();
        assert!(error
            .to_string()
            .contains("failed to sync ui settings directory"));
        std::fs::rename(moved, &dir).unwrap();
        let stale = store
            .replace_snapshot(AppUiSettingsSnapshot::default())
            .await
            .unwrap();
        assert_eq!(stale.server_revision, 1);
        assert_eq!(stale.display_settings.theme, "paper");
        let restarted = AppUiSettingsStore::load_or_create(&dir).unwrap();
        assert_eq!(
            serde_json::to_value(restarted.snapshot().await).unwrap(),
            serde_json::to_value(stale).unwrap()
        );
    }

    #[tokio::test]
    async fn ui_settings_never_accepts_a_future_revision_or_reuses_an_exhausted_one() {
        for revision in [7, u64::MAX] {
            let dir = TestDataDir::new();
            let path = dir.0.join(super::UI_SETTINGS_FILE);
            let original = saved_settings_fixture(serde_json::json!({"server_revision": revision}));
            std::fs::write(&path, &original).unwrap();
            let store = AppUiSettingsStore::load_or_create(&dir.0).unwrap();
            let incoming = AppUiSettingsSnapshot {
                client_id: "other-window".into(),
                client_version: 1,
                server_revision: u64::MAX,
                ..Default::default()
            };
            let result = store.replace_snapshot(incoming).await;
            if revision == u64::MAX {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap().server_revision, revision);
            }
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(store.snapshot().await.server_revision, revision);
        }
    }

    #[tokio::test]
    async fn ui_settings_loaded_same_client_keeps_version_ordering() {
        for stored_revision in [0, 7] {
            for (incoming_version, incoming_revision, accepted) in
                [(6, 0, true), (5, 7, false), (4, 999, false)]
            {
                let data_dir = TestDataDir::new();
                let path = data_dir.0.join(super::UI_SETTINGS_FILE);
                let original = saved_settings_fixture(serde_json::json!({
                    "server_revision": stored_revision, "client_id": "old-page", "client_version": 5
                }));
                std::fs::write(&path, &original).unwrap();
                let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
                let mut expected = store.snapshot().await;
                assert_eq!(expected.server_revision, stored_revision.max(1));
                let mut incoming = expected.clone();
                incoming.server_revision = incoming_revision;
                incoming.client_version = incoming_version;
                incoming.http_query = "intentional edit".to_string();
                let saved = store.replace_snapshot(incoming).await.unwrap();
                if accepted {
                    expected.server_revision += 1;
                    expected.client_version = incoming_version;
                    expected.http_query = "intentional edit".to_string();
                } else {
                    assert_eq!(std::fs::read(&path).unwrap(), original);
                }
                let expected_json = serde_json::to_value(expected).unwrap();
                assert_eq!(serde_json::to_value(saved).unwrap(), expected_json);
                let saved_bytes = std::fs::read(&path).unwrap();
                drop(store);
                let restarted = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
                assert_eq!(
                    serde_json::to_value(restarted.snapshot().await).unwrap(),
                    expected_json
                );
                assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
            }
        }
    }

    #[tokio::test]
    async fn ui_settings_fresh_notes_width_matches_frontend_default_after_reload() {
        let data_dir = TestDataDir::new();
        let path = data_dir.0.join(super::UI_SETTINGS_FILE);
        let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
        assert_eq!(store.snapshot().await.history_column_widths["notes"], 220);
        let bytes = std::fs::read(&path).unwrap();
        let disk: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(disk["history_column_widths"]["notes"], 220);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        drop(store);
        let reloaded = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
        assert_eq!(
            reloaded.snapshot().await.history_column_widths["notes"],
            220
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
    }

    #[tokio::test]
    async fn ui_settings_omitted_notes_width_uses_default_without_rewriting_saved_bytes() {
        for omit_map in [false, true] {
            let data_dir = TestDataDir::new();
            let path = data_dir.0.join(super::UI_SETTINGS_FILE);
            let mut value: serde_json::Value = serde_json::from_slice(&saved_settings_fixture(
                serde_json::json!({"server_revision": 7}),
            ))
            .unwrap();
            if omit_map {
                value
                    .as_object_mut()
                    .unwrap()
                    .remove("history_column_widths");
            }
            let bytes = serde_json::to_vec_pretty(&value).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            for _ in 0..2 {
                let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
                let snapshot = store.snapshot().await;
                assert_eq!(snapshot.history_column_widths["notes"], 220);
                assert_eq!(
                    snapshot.history_column_widths["host"],
                    if omit_map { 320 } else { 444 }
                );
                assert_eq!(snapshot.http_query, "saved query");
                assert_eq!(snapshot.server_revision, 7);
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                assert_eq!(
                    std::fs::metadata(&path).unwrap().modified().unwrap(),
                    modified
                );
            }
        }
    }

    #[tokio::test]
    async fn ui_settings_explicit_notes_width_survives_reload_without_migration() {
        for width in [90, 310, 640] {
            let data_dir = TestDataDir::new();
            let path = data_dir.0.join(super::UI_SETTINGS_FILE);
            let bytes = saved_settings_fixture(serde_json::json!({
                "server_revision": 9,
                "history_column_widths": {"notes": width, "host": 444}
            }));
            std::fs::write(&path, &bytes).unwrap();
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            for _ in 0..2 {
                let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
                let snapshot = store.snapshot().await;
                assert_eq!(snapshot.history_column_widths["notes"], width);
                assert_eq!(snapshot.history_column_widths["host"], 444);
                assert_eq!(snapshot.http_query, "saved query");
                assert_eq!(snapshot.server_revision, 9);
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                assert_eq!(
                    std::fs::metadata(&path).unwrap().modified().unwrap(),
                    modified
                );
            }
        }
    }

    #[tokio::test]
    async fn ui_settings_missing_file_starts_at_zero_until_saved_or_reloaded() {
        assert_eq!(AppUiSettingsSnapshot::default().server_revision, 0);
        assert_eq!(
            AppUiSettingsSnapshot::default().sanitized().server_revision,
            0
        );
        for save_before_restart in [false, true] {
            let data_dir = TestDataDir::new();
            let path = data_dir.0.join(super::UI_SETTINGS_FILE);
            let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
            assert_eq!(store.snapshot().await.server_revision, 0);
            let mut expected = AppUiSettingsSnapshot::default();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap())
                    .unwrap(),
                serde_json::to_value(&expected).unwrap()
            );
            if save_before_restart {
                expected.client_id = "fresh-page".to_string();
                expected.client_version = 1;
                expected.display_settings.theme = "paper".to_string();
                expected = store.replace_snapshot(expected).await.unwrap();
                assert_eq!(expected.server_revision, 1);
                assert_eq!(expected.display_settings.theme, "paper");
            }
            let original = std::fs::read(&path).unwrap();
            drop(store);
            let restarted = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
            expected.server_revision = 1;
            let expected_json = serde_json::to_value(expected).unwrap();
            assert_eq!(
                serde_json::to_value(restarted.snapshot().await).unwrap(),
                expected_json
            );
            let rejected = restarted
                .replace_snapshot(AppUiSettingsSnapshot::default())
                .await
                .unwrap();
            assert_eq!(serde_json::to_value(rejected).unwrap(), expected_json);
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(
                directory_entries(&data_dir.0),
                vec![super::UI_SETTINGS_FILE]
            );
        }
    }

    #[tokio::test]
    async fn ui_settings_invalid_metadata_still_recovers_with_zero_revision_defaults() {
        for (field, invalid) in [
            ("server_revision", serde_json::json!(null)),
            ("server_revision", serde_json::json!("0")),
            ("server_revision", serde_json::json!(-1)),
            ("server_revision", serde_json::json!(1.5)),
            ("server_revision", serde_json::json!(true)),
            ("client_id", serde_json::json!(null)),
            ("client_id", serde_json::json!(42)),
            ("client_id", serde_json::json!([])),
            ("client_version", serde_json::json!(null)),
            ("client_version", serde_json::json!("0")),
            ("client_version", serde_json::json!(-1)),
            ("client_version", serde_json::json!(1.5)),
            ("client_version", serde_json::json!(false)),
        ] {
            let data_dir = TestDataDir::new();
            let path = data_dir.0.join(super::UI_SETTINGS_FILE);
            let mut metadata = serde_json::json!({});
            metadata[field] = invalid;
            let original = saved_settings_fixture(metadata);
            assert!(serde_json::from_slice::<AppUiSettingsSnapshot>(&original).is_err());
            std::fs::write(&path, &original).unwrap();
            let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
            let defaults = serde_json::to_value(AppUiSettingsSnapshot::default()).unwrap();
            assert_eq!(
                serde_json::to_value(store.snapshot().await).unwrap(),
                defaults
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap())
                    .unwrap(),
                defaults
            );
            let names = directory_entries(&data_dir.0);
            assert_eq!(names.len(), 2);
            let backup = names
                .iter()
                .find(|name| name.starts_with(".ui-settings.corrupt-"))
                .unwrap();
            assert_eq!(std::fs::read(data_dir.0.join(backup)).unwrap(), original);
        }
    }

    #[test]
    fn ui_settings_backup_rename_failure_preserves_the_original_file() {
        let data_dir = TestDataDir::new();
        let path = data_dir.0.join(super::UI_SETTINGS_FILE);
        let original = b"synthetic settings that must remain recoverable";
        std::fs::write(&path, original).unwrap();
        let blocked_parent = data_dir.0.join("not-a-directory");
        std::fs::write(&blocked_parent, b"marker").unwrap();

        let error = super::move_corrupt_ui_settings_aside(&blocked_parent, &path).unwrap_err();

        assert!(error
            .to_string()
            .contains("failed to move corrupt ui settings"));
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read(&blocked_parent).unwrap(), b"marker");
        assert_eq!(
            directory_entries(&data_dir.0),
            vec!["not-a-directory", super::UI_SETTINGS_FILE]
        );
    }

    #[test]
    fn ui_settings_load_preserves_corrupt_file_when_backup_fails() {
        for original in [
            b"{not json".as_slice(),
            br#"{"display_settings":{"theme":"paper"},"workbench_height":70000}"#.as_slice(),
        ] {
            let data_dir = TestDataDir::new();
            let path = data_dir.0.join(super::UI_SETTINGS_FILE);
            std::fs::write(&path, original).unwrap();
            let failure = BackupRenameFailure::new(&path);

            let error = AppUiSettingsStore::load_or_create(&data_dir.0)
                .err()
                .expect("loading must stop when backup fails");

            assert!(format!("{error:#}").contains("injected ui settings backup failure"));
            assert_eq!(
                failure.attempts(),
                1,
                "load must stop after its failed backup"
            );
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(
                directory_entries(&data_dir.0),
                vec![super::UI_SETTINGS_FILE]
            );
        }
    }

    #[test]
    fn ui_settings_load_preserves_unreadable_directory_when_backup_fails() {
        let data_dir = TestDataDir::new();
        let path = data_dir.0.join(super::UI_SETTINGS_FILE);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("marker"), b"keep directory contents").unwrap();
        let failure = BackupRenameFailure::new(&path);

        let error = AppUiSettingsStore::load_or_create(&data_dir.0)
            .err()
            .expect("loading must stop when backup fails");

        assert!(format!("{error:#}").contains("injected ui settings backup failure"));
        assert_eq!(
            failure.attempts(),
            1,
            "load must stop after its failed backup"
        );
        assert_eq!(
            std::fs::read(path.join("marker")).unwrap(),
            b"keep directory contents"
        );
        assert_eq!(directory_entries(&path), vec!["marker"]);
        assert_eq!(
            directory_entries(&data_dir.0),
            vec![super::UI_SETTINGS_FILE]
        );
    }

    #[tokio::test]
    async fn ui_settings_replace_preserves_state_and_cleans_temps_when_backup_fails() {
        let data_dir = TestDataDir::new();
        let store = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
        let mut initial = store.snapshot().await;
        initial.client_id = "synthetic-client".to_string();
        initial.client_version = 1;
        initial.display_settings.theme = "paper".to_string();
        let current = store.replace_snapshot(initial).await.unwrap();
        let current_json = serde_json::to_value(&current).unwrap();
        let mut next = current.clone();
        next.client_version += 1;
        next.display_settings.theme = "black".to_string();

        let path = data_dir.0.join(super::UI_SETTINGS_FILE);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("marker"), b"keep directory contents").unwrap();
        let failure = BackupRenameFailure::new(&path);
        for attempt in 1..=3 {
            let error = store.replace_snapshot(next.clone()).await.unwrap_err();
            assert!(format!("{error:#}").contains("injected ui settings backup failure"));
            assert_eq!(failure.attempts(), attempt);
            assert_eq!(
                serde_json::to_value(store.snapshot().await).unwrap(),
                current_json
            );
            assert_eq!(
                std::fs::read(path.join("marker")).unwrap(),
                b"keep directory contents"
            );
            assert_eq!(directory_entries(&path), vec!["marker"]);
            assert_eq!(
                directory_entries(&data_dir.0),
                vec![super::UI_SETTINGS_FILE]
            );
        }

        drop(failure);
        let saved = store.replace_snapshot(next).await.unwrap();
        assert_eq!(saved.display_settings.theme, "black");
        assert_eq!(saved.server_revision, current.server_revision + 1);
        assert_eq!(saved.client_version, current.client_version + 1);
        let names = directory_entries(&data_dir.0);
        assert_eq!(
            names.len(),
            2,
            "successful retry must leave no temporary files"
        );
        let backup = names
            .iter()
            .find(|name| name.starts_with(".ui-settings.corrupt-"))
            .unwrap();
        assert_eq!(
            std::fs::read(data_dir.0.join(backup).join("marker")).unwrap(),
            b"keep directory contents"
        );
        let reloaded = AppUiSettingsStore::load_or_create(&data_dir.0).unwrap();
        assert_eq!(
            serde_json::to_value(reloaded.snapshot().await).unwrap(),
            serde_json::to_value(saved).unwrap()
        );
    }

    #[tokio::test]
    async fn ui_settings_save_preserves_state_when_parent_is_blocked_then_recovers() {
        let root = TestDataDir::new();
        let data_dir = root.0.join("data");
        let retained_dir = root.0.join("data-retained");
        let store = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        let mut initial = store.snapshot().await;
        initial.client_id = "synthetic-client".to_string();
        initial.client_version = 1;
        initial.display_settings.theme = "paper".to_string();
        let current = store.replace_snapshot(initial).await.unwrap();
        let current_json = serde_json::to_value(&current).unwrap();
        let original = std::fs::read(data_dir.join(super::UI_SETTINGS_FILE)).unwrap();
        let mut next = current.clone();
        next.client_version += 1;
        next.display_settings.theme = "black".to_string();

        // A file in place of the parent gives a real, permission-independent error.
        std::fs::rename(&data_dir, &retained_dir).unwrap();
        std::fs::write(&data_dir, b"synthetic parent blocker").unwrap();
        for save_browser_preference in [false, true] {
            let error = if save_browser_preference {
                store
                    .set_browser_preferred(Some("chrome".to_string()))
                    .await
                    .unwrap_err()
            } else {
                store.replace_snapshot(next.clone()).await.unwrap_err()
            };
            assert!(error
                .to_string()
                .contains("failed to create ui settings directory"));
            assert_eq!(
                serde_json::to_value(store.snapshot().await).unwrap(),
                current_json
            );
            assert_eq!(
                std::fs::read(retained_dir.join(super::UI_SETTINGS_FILE)).unwrap(),
                original
            );
            assert_eq!(
                std::fs::read(&data_dir).unwrap(),
                b"synthetic parent blocker"
            );
            assert_eq!(
                directory_entries(&retained_dir),
                vec![super::UI_SETTINGS_FILE]
            );
            assert_eq!(directory_entries(&root.0), vec!["data", "data-retained"]);
        }

        std::fs::remove_file(&data_dir).unwrap();
        std::fs::rename(&retained_dir, &data_dir).unwrap();
        let saved = store.replace_snapshot(next).await.unwrap();
        assert_eq!(saved.display_settings.theme, "black");
        assert_eq!(saved.client_version, current.client_version + 1);
        assert_eq!(saved.server_revision, current.server_revision + 1);
        assert_eq!(
            store
                .set_browser_preferred(Some("chrome".to_string()))
                .await
                .unwrap(),
            Some("chrome".to_string())
        );
        let saved = store.snapshot().await;
        assert_eq!(saved.server_revision, current.server_revision + 1);
        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        assert_eq!(
            serde_json::to_value(reloaded.snapshot().await).unwrap(),
            serde_json::to_value(saved).unwrap()
        );
        assert_eq!(directory_entries(&data_dir), vec![super::UI_SETTINGS_FILE]);
    }

    #[tokio::test]
    async fn ui_settings_replace_with_open_reader_preserves_old_bytes_and_reloads_new_state() {
        use std::io::Read;

        let root = TestDataDir::new();
        let data_dir = root.0.join("settings 한글 😀");
        let store = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        let path = data_dir.join(super::UI_SETTINGS_FILE);
        let original = std::fs::read(&path).unwrap();
        let mut reader = std::fs::File::open(&path).unwrap();

        for (index, theme) in ["paper", "black", "ivory"].into_iter().enumerate() {
            let mut next = store.snapshot().await;
            next.client_id = "synthetic-client".to_string();
            next.client_version = index as u64 + 1;
            next.display_settings.theme = theme.to_string();
            let saved = store.replace_snapshot(next).await.unwrap();
            assert_eq!(saved.display_settings.theme, theme);
            assert_eq!(saved.server_revision, index as u64 + 1);
            let reloaded = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
            assert_eq!(
                serde_json::to_value(reloaded.snapshot().await).unwrap(),
                serde_json::to_value(saved).unwrap()
            );
            assert_eq!(directory_entries(&data_dir), vec![super::UI_SETTINGS_FILE]);
        }

        let mut retained = Vec::new();
        reader.read_to_end(&mut retained).unwrap();
        assert_eq!(retained, original);
        assert_ne!(std::fs::read(&path).unwrap(), original);
        drop(reader);
    }

    #[test]
    fn ui_settings_backup_failure_hook_is_path_scoped_and_released_on_drop() {
        let data_dir = TestDataDir::new();
        let path = data_dir.0.join(super::UI_SETTINGS_FILE);
        let other_path = data_dir.0.join("other-settings.json");
        {
            let _failure = BackupRenameFailure::new(&path);
            std::thread::scope(|scope| {
                scope.spawn(|| assert!(check_backup_rename(&path).is_err()));
                scope.spawn(|| assert!(check_backup_rename(&other_path).is_ok()));
            });
        }
        assert!(check_backup_rename(&path).is_ok());
        assert!(check_backup_rename(&other_path).is_ok());

        let unwind = std::panic::catch_unwind(|| {
            let _failure = BackupRenameFailure::new(&path);
            assert!(check_backup_rename(&path).is_err());
            panic!("synthetic test interruption");
        });
        assert!(unwind.is_err());
        assert!(check_backup_rename(&path).is_ok());
    }

    #[tokio::test]
    async fn ui_settings_store_preserves_modified_history_sort_after_reload() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        let store = AppUiSettingsStore::load_or_create(&data_dir).expect("store should load");
        let snapshot = AppUiSettingsSnapshot {
            http_sort_key: "edited".to_string(),
            http_sort_direction: "asc".to_string(),
            ..AppUiSettingsSnapshot::default()
        };

        let saved = store
            .replace_snapshot(snapshot)
            .await
            .expect("modified sort should persist");
        assert_eq!(saved.http_sort_key, "edited");

        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).expect("store should reload");
        let persisted = reloaded.snapshot().await;
        assert_eq!(persisted.http_sort_key, "edited");
        assert_eq!(persisted.http_sort_direction, "asc");

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_persists_snapshot() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        let store = AppUiSettingsStore::load_or_create(&data_dir).expect("store should load");

        let mut snapshot = AppUiSettingsSnapshot::default();
        snapshot.display_settings.theme = "white".to_string();
        snapshot.display_settings.size_px = 15;
        snapshot.active_tool = "replay".to_string();
        snapshot.active_proxy_tab = "websockets-history".to_string();
        snapshot
            .history_column_widths
            .insert("host".to_string(), 444);
        snapshot
            .ws_column_widths
            .insert("frame_count".to_string(), 123);
        snapshot.http_query = "login".to_string();
        snapshot.search_session_id = "6f1c1e0a-3b7e-4c57-9a43-0f6f0d1b2c3d".to_string();
        snapshot.http_method = "post".to_string();
        snapshot.http_sort_key = "status".to_string();
        snapshot.http_sort_direction = "asc".to_string();
        snapshot.http_filter_settings.in_scope_only = true;
        snapshot.http_filter_settings.hide_without_responses = true;
        snapshot.http_filter_settings.search_term = "token".to_string();
        snapshot.http_filter_settings.regex = true;
        snapshot.http_filter_settings.case_sensitive = true;
        snapshot.http_filter_settings.mime.image = false;
        snapshot.http_filter_settings.status.redirect = false;
        snapshot.http_filter_settings.hidden_extensions = "png,jpg".to_string();
        snapshot.http_filter_settings.hide_browser_requests = false;
        snapshot.http_filter_settings.hide_sent_by_checks = true;
        snapshot.http_filter_settings.port = "443".to_string();
        snapshot.http_filter_settings.color_tags =
            vec!["red".to_string(), "blue".to_string(), "red".to_string()];
        snapshot.workbench_height = Some(333);
        snapshot.workbench_pane_widths.request_percent = Some(34);
        snapshot.workbench_pane_widths.response_percent = Some(41);
        snapshot.workbench_pane_widths.inspector_width = Some(390);
        snapshot.websocket_pane_width = Some(444);
        snapshot.service_map_detail_width = Some(512);
        snapshot.websocket_query = "chat.example".to_string();
        snapshot.websocket_sort_key = "host".to_string();
        snapshot.websocket_sort_direction = "asc".to_string();
        snapshot.websocket_in_scope_only = true;
        snapshot.websocket_live_only = true;
        snapshot.replay_tabs_wrap = true;
        snapshot.replay_stacked = true;
        snapshot.replay_request_percent = Some(95.5);
        snapshot.auto_content_length = false;
        snapshot.session_sidebar_hidden = true;
        snapshot.session_groups_collapsed = vec![" acme ".into(), "acme".into(), "a\nb".into()];
        snapshot.session_group_order = vec!["beta".into(), "acme".into(), "beta".into()];
        snapshot.session_default_after = " beta ".to_string();
        let dragged = uuid::Uuid::new_v4().to_string();
        snapshot.session_order = vec![dragged.clone(), "not an id".into(), dragged.clone()];
        snapshot.session_sidebar_width = Some(9_999);
        let pinned = uuid::Uuid::new_v4().to_string();
        snapshot.session_pinned = vec![pinned.clone(), "not an id".into(), pinned.clone()];
        snapshot.session_sort = "agent".to_string();
        snapshot.session_row_details = vec![
            "requests".into(),
            "by moon phase".into(),
            "domains".into(),
            "requests".into(),
        ];
        snapshot.history_hidden_columns = vec!["tls".into(), " ".into()];
        snapshot.session_sections_collapsed = vec![
            "default".into(),
            "acme".into(),
            "pinned".into(),
            "default".into(),
            "sessions".into(),
        ];
        snapshot.websocket_stack_height = Some(345);
        snapshot.ws_replay_left_width = Some(555);
        snapshot.ws_replay_frame_detail_height = Some(222);

        store
            .replace_snapshot(snapshot.clone())
            .await
            .expect("snapshot should persist");

        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).expect("store should reload");
        let persisted = reloaded.snapshot().await;

        assert_eq!(persisted.server_revision, 1);
        assert_eq!(persisted.display_settings.theme, "white");
        assert_eq!(persisted.display_settings.size_px, 15);
        assert_eq!(persisted.active_tool, "replay");
        assert_eq!(persisted.active_proxy_tab, "websockets-history");
        assert_eq!(persisted.history_column_widths.get("host"), Some(&444));
        assert_eq!(persisted.ws_column_widths.get("frame_count"), Some(&123));
        assert_eq!(persisted.http_query, "login");
        assert_eq!(
            persisted.search_session_id,
            "6f1c1e0a-3b7e-4c57-9a43-0f6f0d1b2c3d"
        );
        assert_eq!(persisted.http_method, "POST");
        assert_eq!(persisted.http_sort_key, "status");
        assert_eq!(persisted.http_sort_direction, "asc");
        assert!(persisted.http_filter_settings.in_scope_only);
        assert!(persisted.http_filter_settings.hide_without_responses);
        assert_eq!(persisted.http_filter_settings.search_term, "token");
        assert!(persisted.http_filter_settings.regex);
        assert!(persisted.http_filter_settings.case_sensitive);
        assert!(!persisted.http_filter_settings.mime.image);
        assert!(!persisted.http_filter_settings.status.redirect);
        assert_eq!(persisted.http_filter_settings.hidden_extensions, "png,jpg");
        assert!(!persisted.http_filter_settings.hide_browser_requests);
        assert!(persisted.http_filter_settings.hide_sent_by_checks);
        assert_eq!(persisted.http_filter_settings.port, "443");
        assert_eq!(
            persisted.http_filter_settings.color_tags,
            vec!["red".to_string(), "blue".to_string()]
        );
        assert_eq!(persisted.workbench_height, Some(333));
        assert_eq!(persisted.workbench_pane_widths.request_percent, Some(34));
        assert_eq!(persisted.workbench_pane_widths.response_percent, Some(41));
        assert_eq!(persisted.workbench_pane_widths.inspector_width, Some(390));
        assert_eq!(persisted.websocket_pane_width, Some(444));
        assert_eq!(persisted.service_map_detail_width, Some(512));
        assert_eq!(persisted.websocket_query, "chat.example");
        assert_eq!(persisted.websocket_sort_key, "host");
        assert_eq!(persisted.websocket_sort_direction, "asc");
        assert!(persisted.websocket_in_scope_only);
        assert!(persisted.websocket_live_only);
        assert!(persisted.replay_tabs_wrap);
        assert!(persisted.replay_stacked);
        assert_eq!(persisted.replay_request_percent, Some(80.0));
        assert!(!persisted.auto_content_length);
        assert!(persisted.session_sidebar_hidden);
        assert_eq!(persisted.session_groups_collapsed, ["acme"]);
        assert_eq!(persisted.session_group_order, ["beta", "acme"]);
        assert_eq!(persisted.session_default_after, "beta");
        assert_eq!(persisted.session_order, [dragged]);
        assert_eq!(persisted.session_sidebar_width, Some(480));
        assert_eq!(persisted.session_pinned, [pinned]);
        assert_eq!(persisted.session_sort, "agent");
        // What a row shows: only what the menu offers, each once, in its order.
        assert_eq!(persisted.session_row_details, ["domains", "requests"]);
        // Only the list's own sections, each once: a group folds by name.
        assert_eq!(
            persisted.session_sections_collapsed,
            ["pinned", "sessions", "default"]
        );
        assert_eq!(persisted.history_hidden_columns, ["tls"]);
        // An order this build does not know is the dragged one.
        let mut unknown = AppUiSettingsSnapshot::default();
        assert_eq!(unknown.session_sort, "manual");
        unknown.session_sort = "by moon phase".to_string();
        unknown.session_sidebar_width = Some(12);
        // A row begins with the domains under its name, as it had before
        // there was a choice, and showing nothing is a choice that is kept.
        assert_eq!(unknown.session_row_details, ["domains"]);
        unknown.session_row_details = Vec::new();
        // Default begins as the first folder, and a name no group can carry
        // leaves it there.
        assert_eq!(unknown.session_default_after, "");
        unknown.session_default_after = "a\nb".to_string();
        let unknown = unknown.sanitized();
        assert_eq!(unknown.session_sort, "manual");
        assert_eq!(unknown.session_sidebar_width, Some(160));
        assert_eq!(unknown.session_default_after, "");
        assert!(unknown.session_row_details.is_empty());
        assert_eq!(persisted.websocket_stack_height, Some(345));
        assert_eq!(persisted.ws_replay_left_width, Some(555));
        assert_eq!(persisted.ws_replay_frame_detail_height, Some(222));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    fn temp_data_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()))
    }

    #[tokio::test]
    async fn the_preferred_browser_survives_a_restart() {
        let data_dir = temp_data_dir();
        let store = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        assert_eq!(
            store
                .set_browser_preferred(Some("ego".to_string()))
                .await
                .unwrap(),
            Some("ego".to_string())
        );

        // Reading the file back goes through sanitized(), which copies fields one by one.
        // A field left out of it is written and then lost the next time the app starts.
        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        assert_eq!(
            reloaded.snapshot().await.browser.preferred.as_deref(),
            Some("ego")
        );

        reloaded.set_browser_preferred(None).await.unwrap();
        let cleared = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        assert_eq!(cleared.snapshot().await.browser.preferred, None);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    // The UI sends the whole snapshot whenever it saves a column width or a filter, and
    // it knows nothing about this field. Without the server keeping its own copy, the
    // next resize would put the default back to automatic.
    #[tokio::test]
    async fn a_whole_snapshot_from_the_ui_cannot_change_the_preferred_browser() {
        let data_dir = temp_data_dir();
        let store = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        store
            .set_browser_preferred(Some("chrome".to_string()))
            .await
            .unwrap();

        let from_the_ui = AppUiSettingsSnapshot {
            client_id: "ui".to_string(),
            client_version: 1,
            http_query: "login".to_string(),
            ..AppUiSettingsSnapshot::default()
        };
        let saved = store.replace_snapshot(from_the_ui).await.unwrap();
        assert_eq!(saved.http_query, "login", "the UI's own settings are saved");
        assert_eq!(
            saved.browser.preferred.as_deref(),
            Some("chrome"),
            "the default is not"
        );

        // Nor can it set one by sending the field.
        let mut forged = AppUiSettingsSnapshot {
            client_id: "ui".to_string(),
            client_version: 2,
            ..AppUiSettingsSnapshot::default()
        };
        forged.browser.preferred = Some("ego".to_string());
        let saved = store.replace_snapshot(forged).await.unwrap();
        assert_eq!(saved.browser.preferred.as_deref(), Some("chrome"));

        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        assert_eq!(
            reloaded.snapshot().await.browser.preferred.as_deref(),
            Some("chrome")
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    // A name this build does not know can appear after a downgrade. It has to be
    // dropped, not fail the whole file and discard every other setting with it.
    #[tokio::test]
    async fn an_unknown_browser_name_is_dropped_without_discarding_other_settings() {
        let data_dir = temp_data_dir();
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(
            data_dir.join("ui-settings.json"),
            r#"{"http_query":"keep me","browser":{"preferred":"netscape"}}"#,
        )
        .unwrap();

        let store = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        let snapshot = store.snapshot().await;
        assert_eq!(snapshot.http_query, "keep me");
        assert_eq!(snapshot.browser.preferred, None);

        // The setter drops one too, and tidies case and whitespace on a real name.
        assert_eq!(
            store
                .set_browser_preferred(Some("netscape".to_string()))
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .set_browser_preferred(Some(" Ego ".to_string()))
                .await
                .unwrap(),
            Some("ego".to_string())
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    // A UI that loaded a moment ago, then has a setting changed behind its back, must
    // still be able to save its own settings. If changing the default browser moved the
    // revision, that save would be refused as stale and the user's change thrown away.
    #[tokio::test]
    async fn changing_the_preferred_browser_does_not_make_a_ui_save_in_flight_stale() {
        let data_dir = temp_data_dir();
        let store = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        let loaded = store.snapshot().await;

        store
            .set_browser_preferred(Some("chrome".to_string()))
            .await
            .unwrap();
        assert_eq!(
            store.snapshot().await.server_revision,
            loaded.server_revision,
            "a server-owned change leaves the revision alone"
        );

        let ui_save = AppUiSettingsSnapshot {
            client_id: "page-load-7".to_string(),
            client_version: 1,
            server_revision: loaded.server_revision,
            http_query: "resized a column".to_string(),
            ..AppUiSettingsSnapshot::default()
        };
        let saved = store.replace_snapshot(ui_save).await.unwrap();
        assert_eq!(
            saved.http_query, "resized a column",
            "the save was not refused as stale"
        );
        assert_eq!(saved.browser.preferred.as_deref(), Some("chrome"));
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_ignores_stale_same_client_snapshot() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        let store = AppUiSettingsStore::load_or_create(&data_dir).expect("store should load");

        let initial = AppUiSettingsSnapshot {
            client_id: "browser-client".to_string(),
            client_version: 1,
            active_tool: "proxy".to_string(),
            ..AppUiSettingsSnapshot::default()
        };
        let saved_initial = store
            .replace_snapshot(initial.clone())
            .await
            .expect("initial snapshot should persist");

        let mut newer = saved_initial.clone();
        newer.client_version = 2;
        newer.active_tool = "replay".to_string();
        let saved_newer = store
            .replace_snapshot(newer)
            .await
            .expect("newer snapshot should persist");

        let stale = store
            .replace_snapshot(initial)
            .await
            .expect("stale snapshot should be ignored");
        assert_eq!(stale.client_version, 2);
        assert_eq!(stale.server_revision, saved_newer.server_revision);
        assert_eq!(stale.active_tool, "replay");

        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).expect("store should reload");
        let persisted = reloaded.snapshot().await;
        assert_eq!(persisted.client_version, 2);
        assert_eq!(persisted.server_revision, saved_newer.server_revision);
        assert_eq!(persisted.active_tool, "replay");

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_ignores_stale_different_client_snapshot() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        let store = AppUiSettingsStore::load_or_create(&data_dir).expect("store should load");

        let latest = AppUiSettingsSnapshot {
            client_id: "browser-b".to_string(),
            client_version: 1,
            active_tool: "replay".to_string(),
            websocket_live_only: true,
            ..AppUiSettingsSnapshot::default()
        };
        let saved_latest = store
            .replace_snapshot(latest)
            .await
            .expect("latest snapshot should persist");
        assert_eq!(saved_latest.server_revision, 1);

        let stale = AppUiSettingsSnapshot {
            client_id: "browser-a".to_string(),
            client_version: 1,
            server_revision: 0,
            active_tool: "tools".to_string(),
            websocket_live_only: false,
            ..AppUiSettingsSnapshot::default()
        };
        let returned = store
            .replace_snapshot(stale)
            .await
            .expect("stale different-client snapshot should be ignored");

        assert_eq!(returned.client_id, "browser-b");
        assert_eq!(returned.server_revision, 1);
        assert_eq!(returned.active_tool, "replay");
        assert!(returned.websocket_live_only);

        let mut current_client = returned.clone();
        current_client.client_id = "browser-a".to_string();
        current_client.client_version = 2;
        current_client.active_tool = "tools".to_string();
        let accepted = store
            .replace_snapshot(current_client)
            .await
            .expect("different client with current revision should persist");

        assert_eq!(accepted.client_id, "browser-a");
        assert_eq!(accepted.server_revision, 2);
        assert_eq!(accepted.active_tool, "tools");

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_accepts_newer_same_client_with_stale_revision() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        let store = AppUiSettingsStore::load_or_create(&data_dir).expect("store should load");

        let initial = AppUiSettingsSnapshot {
            client_id: "browser-client".to_string(),
            client_version: 1,
            server_revision: 0,
            active_tool: "proxy".to_string(),
            ..AppUiSettingsSnapshot::default()
        };
        let saved_initial = store
            .replace_snapshot(initial)
            .await
            .expect("initial snapshot should persist");
        assert_eq!(saved_initial.server_revision, 1);

        let newer_during_unload = AppUiSettingsSnapshot {
            client_id: "browser-client".to_string(),
            client_version: 2,
            server_revision: 0,
            active_tool: "replay".to_string(),
            websocket_live_only: true,
            ..AppUiSettingsSnapshot::default()
        };
        let accepted = store
            .replace_snapshot(newer_during_unload)
            .await
            .expect("newer same-client snapshot should persist despite stale revision");

        assert_eq!(accepted.client_id, "browser-client");
        assert_eq!(accepted.client_version, 2);
        assert_eq!(accepted.server_revision, 2);
        assert_eq!(accepted.active_tool, "replay");
        assert!(accepted.websocket_live_only);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_sanitizes_unknown_display_options() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        let store = AppUiSettingsStore::load_or_create(&data_dir).expect("store should load");

        let mut snapshot = AppUiSettingsSnapshot::default();
        snapshot.display_settings.theme = "neon".to_string();
        snapshot.display_settings.ui_font = "comic".to_string();
        snapshot.display_settings.mono_font = "fantasy".to_string();
        snapshot.display_settings.findings_color = "rainbow".to_string();
        snapshot.http_show_findings = false;
        snapshot.active_tool = "missing-tool".to_string();
        snapshot.active_proxy_tab = "missing-tab".to_string();
        snapshot.http_query = format!("  {}  ", "q".repeat(super::HTTP_QUERY_MAX_CHARS + 8));
        snapshot.search_session_id = "no session".to_string();
        snapshot.http_method = "TRACE".to_string();
        snapshot.http_sort_key = "missing-sort".to_string();
        snapshot.http_sort_direction = "sideways".to_string();
        snapshot.http_filter_settings.search_term =
            format!("  {}  ", "s".repeat(super::HTTP_FILTER_TEXT_MAX_CHARS + 8));
        snapshot.http_filter_settings.mime = super::HttpMimeFilterSnapshot {
            html: false,
            script: false,
            json: false,
            css: false,
            image: false,
            websocket: false,
            other: false,
        };
        snapshot.http_filter_settings.status = super::HttpStatusFilterSnapshot {
            success: false,
            redirect: false,
            client_error: false,
            server_error: false,
            other: false,
        };
        snapshot.http_filter_settings.color_tags = vec![
            "red".to_string(),
            "missing".to_string(),
            "purple".to_string(),
            "red".to_string(),
        ];
        snapshot.websocket_query =
            format!("  {}  ", "x".repeat(super::WEBSOCKET_QUERY_MAX_CHARS + 8));
        snapshot.websocket_sort_key = "missing-sort".to_string();
        snapshot.websocket_sort_direction = "sideways".to_string();

        store
            .replace_snapshot(snapshot)
            .await
            .expect("snapshot should persist");

        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).expect("store should reload");
        let persisted = reloaded.snapshot().await;

        assert_eq!(persisted.display_settings.theme, "charcoal");
        assert_eq!(persisted.display_settings.ui_font, "plex");
        assert_eq!(persisted.display_settings.mono_font, "jetbrains");
        assert_eq!(persisted.display_settings.findings_color, "severity");
        assert!(!persisted.http_show_findings);
        assert_eq!(persisted.active_tool, "proxy");
        assert_eq!(persisted.active_proxy_tab, "http-history");
        assert_eq!(
            persisted.http_query.chars().count(),
            super::HTTP_QUERY_MAX_CHARS
        );
        assert_eq!(persisted.search_session_id, "");
        assert_eq!(persisted.http_method, "");
        assert_eq!(persisted.http_sort_key, "index");
        assert_eq!(persisted.http_sort_direction, "desc");
        assert_eq!(
            persisted.http_filter_settings.search_term.chars().count(),
            super::HTTP_FILTER_TEXT_MAX_CHARS
        );
        assert!(persisted.http_filter_settings.mime.html);
        assert!(persisted.http_filter_settings.status.success);
        assert_eq!(
            persisted.http_filter_settings.color_tags,
            vec!["red".to_string(), "purple".to_string()]
        );
        assert_eq!(
            persisted.websocket_query.chars().count(),
            super::WEBSOCKET_QUERY_MAX_CHARS
        );
        assert_eq!(persisted.websocket_sort_key, "started_at");
        assert_eq!(persisted.websocket_sort_direction, "desc");

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_preserves_unicode_text_at_the_character_limit() {
        let data_dir = temp_data_dir();
        let store = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        let query = format!("{}😀", "a".repeat(super::HTTP_QUERY_MAX_CHARS - 1));
        let filter = format!("{}z", "😀".repeat(super::HTTP_FILTER_TEXT_MAX_CHARS - 1));
        let mut snapshot = AppUiSettingsSnapshot {
            http_query: query.clone(),
            websocket_query: format!("{query}extra"),
            ..AppUiSettingsSnapshot::default()
        };
        snapshot.http_filter_settings.search_term = format!("{filter}extra");
        snapshot.http_filter_settings.hidden_extensions = filter.clone();
        snapshot.http_filter_settings.port = filter.clone();
        store.replace_snapshot(snapshot).await.unwrap();

        let reloaded = AppUiSettingsStore::load_or_create(&data_dir).unwrap();
        let saved = reloaded.snapshot().await;
        assert_eq!(saved.http_query, query);
        assert_eq!(saved.websocket_query, query);
        assert_eq!(saved.http_filter_settings.search_term, filter);
        assert_eq!(saved.http_filter_settings.hidden_extensions, filter);
        assert_eq!(saved.http_filter_settings.port, filter);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_accepts_legacy_partial_snapshot() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&data_dir).expect("temp data dir should be created");
        std::fs::write(
            data_dir.join(super::UI_SETTINGS_FILE),
            br#"{"display_settings":{"theme":"  "},"history_column_order":["host",""]}"#,
        )
        .expect("legacy ui settings should be written");

        let store = AppUiSettingsStore::load_or_create(&data_dir)
            .expect("legacy partial ui settings should load");
        let snapshot = store.snapshot().await;

        assert_eq!(snapshot.display_settings.theme, "charcoal");
        assert_eq!(snapshot.display_settings.size_px, 12);
        assert_eq!(snapshot.display_settings.ui_font, "plex");
        assert_eq!(snapshot.display_settings.mono_font, "jetbrains");
        // Settings saved before findings were marked in HTTP history turn it on.
        assert_eq!(snapshot.display_settings.findings_color, "severity");
        assert!(snapshot.http_show_findings);
        assert!(snapshot.auto_content_length);
        assert_eq!(snapshot.search_session_id, "");
        assert_eq!(snapshot.history_column_widths.get("host"), Some(&320));
        assert_eq!(snapshot.ws_column_widths.get("host"), Some(&260));
        assert_eq!(snapshot.history_column_order, vec!["host".to_string()]);
        assert_eq!(snapshot.workbench_height, None);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_recovers_from_corrupt_json() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&data_dir).expect("temp data dir should be created");
        std::fs::write(data_dir.join(super::UI_SETTINGS_FILE), b"{not json")
            .expect("corrupt ui settings should be written");

        let store = AppUiSettingsStore::load_or_create(&data_dir)
            .expect("corrupt ui settings should recover with defaults");
        let snapshot = store.snapshot().await;

        assert_eq!(snapshot.display_settings.theme, "charcoal");
        assert!(data_dir.join(super::UI_SETTINGS_FILE).exists());
        let has_corrupt_backup = std::fs::read_dir(&data_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".ui-settings.corrupt-")
            });
        assert!(has_corrupt_backup);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_recovers_from_directory_path() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(data_dir.join(super::UI_SETTINGS_FILE))
            .expect("ui settings directory should be created");

        let store = AppUiSettingsStore::load_or_create(&data_dir)
            .expect("directory ui settings should recover with defaults");
        let snapshot = store.snapshot().await;

        assert_eq!(snapshot.display_settings.theme, "charcoal");
        assert!(data_dir.join(super::UI_SETTINGS_FILE).is_file());

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn ui_settings_store_replace_recovers_from_directory_path() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ui-settings-{}", uuid::Uuid::new_v4()));
        let store = AppUiSettingsStore::load_or_create(&data_dir)
            .expect("ui settings store should be created");
        std::fs::remove_file(data_dir.join(super::UI_SETTINGS_FILE))
            .expect("initial ui settings file should be removed");
        std::fs::create_dir_all(data_dir.join(super::UI_SETTINGS_FILE))
            .expect("ui settings directory should be created");

        let mut snapshot = store.snapshot().await;
        snapshot.active_tool = "replay".to_string();
        let saved = store
            .replace_snapshot(snapshot)
            .await
            .expect("directory ui settings should be replaced");

        assert_eq!(saved.active_tool, "replay");
        assert!(data_dir.join(super::UI_SETTINGS_FILE).is_file());
        assert!(std::fs::read_dir(&data_dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".ui-settings.corrupt-")
        }));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    // The map keeps its own filter: a file saved before it existed opens with
    // static files hidden, and one view's filter never rewrites the other's.
    #[test]
    fn service_map_filter_defaults_and_stays_apart_from_history() {
        let static_files = "png,ico,css,woff,woff2,ttf,svg,jpg,jpeg,gif";
        let older: super::AppUiSettingsSnapshot = serde_json::from_value(
            serde_json::json!({"http_filter_settings": {"hidden_extensions": ""}}),
        )
        .unwrap();
        let older = older.sanitized();
        assert_eq!(older.http_filter_settings.hidden_extensions, "");
        assert!(older.http_filter_settings.hide_browser_requests);
        assert_eq!(
            older.service_map_filter_settings.hidden_extensions,
            static_files
        );

        let saved: super::AppUiSettingsSnapshot = serde_json::from_value(serde_json::json!({
            "service_map_filter_settings": {"hidden_extensions": "png,js", "only_parameterized": true}
        }))
        .unwrap();
        let reopened: super::AppUiSettingsSnapshot =
            serde_json::from_value(serde_json::to_value(saved.sanitized()).unwrap()).unwrap();
        let reopened = reopened.sanitized();
        assert_eq!(
            reopened.service_map_filter_settings.hidden_extensions,
            "png,js"
        );
        assert!(reopened.service_map_filter_settings.only_parameterized);
        assert_eq!(
            reopened.http_filter_settings.hidden_extensions,
            static_files
        );
    }

    // Frames and resource loads stay hidden on a file saved before the setting existed;
    // unknown or repeated kinds are dropped, and an empty list shows every kind.
    #[test]
    fn service_map_hidden_link_kinds_default_to_frames_and_resource_loads() {
        let older: super::AppUiSettingsSnapshot =
            serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(
            older.sanitized().service_map_hidden_link_kinds,
            ["frame", "script", "static"]
        );
        let saved: super::AppUiSettingsSnapshot = serde_json::from_value(serde_json::json!({
            "service_map_hidden_link_kinds": ["static", "bogus", "static", "api"]
        }))
        .unwrap();
        assert_eq!(
            saved.sanitized().service_map_hidden_link_kinds,
            ["api", "static"]
        );
        let none: super::AppUiSettingsSnapshot =
            serde_json::from_value(serde_json::json!({"service_map_hidden_link_kinds": []}))
                .unwrap();
        assert!(none.sanitized().service_map_hidden_link_kinds.is_empty());
    }

    // Sites group unless switched off; the site and origin lists come back
    // lowercase, unique and free of spaces, as a hand-edited file may not be.
    #[test]
    fn service_map_site_display_defaults_and_sanitizes() {
        let older: super::AppUiSettingsSnapshot =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let older = older.sanitized();
        assert!(older.service_map_group_sites);
        assert!(!older.agent_steps_open);
        assert!(older.service_map_expanded_sites.is_empty());
        assert!(older.service_map_hidden.is_empty());
        let saved: super::AppUiSettingsSnapshot = serde_json::from_value(serde_json::json!({
            "agent_steps_open": true,
            "service_map_group_sites": false,
            "service_map_expanded_sites": [" Example.COM ", "example.com", "", "bad entry"],
            "service_map_hidden": ["https://cdn.example.com", "example.net", "https://cdn.example.com"]
        }))
        .unwrap();
        let saved = saved.sanitized();
        assert!(saved.agent_steps_open);
        assert!(!saved.service_map_group_sites);
        assert_eq!(saved.service_map_expanded_sites, ["example.com"]);
        assert_eq!(
            saved.service_map_hidden,
            ["https://cdn.example.com", "example.net"]
        );
    }
}
