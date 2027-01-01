//! "Describe it" → a report DRAFT (the private build tracker Wave 46 lane 3,
//! `p46-authoring-draft`).
//!
//! One natural-language entry point that emits the SAME `ReportSpec` +
//! `CardSpec` the builder and the card contract already speak, validated by the
//! SAME functions the save and run routes call, so a described report is never
//! a privileged path around the registry.
//!
//! # What this is, and what it is not
//!
//! - **Same boundary, not a second parser.** The draft is deserialised into
//!   `core_reports::ReportSpec` and `core_reports::CardSpec`, then run through
//!   `ReportSpec::validate`, `CardSpec::validate` and the SAME
//!   `ReportSpec::compile_windowed` the run routes execute. There is no
//!   report-shaped validator in this module and none on the client: a draft
//!   that does not compile here would not compile at run time either.
//! - **A draft, never a write.** This endpoint persists NOTHING. It returns the
//!   proposed spec + card, a plain-English read-back, the typed issues, and a
//!   structural diff against the caller's current draft. Saving is the caller's
//!   job through `POST /api/report-definitions` (or its PUT), which
//!   re-validates. The response says `saved: false` because that is always true.
//! - **No draft row, no migration.** Wave 46 gives this row no migration, so
//!   the "draft row" the close-out UI shows is this response object plus client
//!   state with a status. Nothing about a draft survives the request.
//! - **A transcript, never audio.** The caller supplies text, typed or
//!   dictated through the browser's on-device speech recognition. This module
//!   never sees a media type, a duration or an upload.
//! - **Catalogue, not schemas (prompt shape).** The system prompt carries the
//!   compact catalogue — each view's slug and what it holds, the card shape
//!   prose, the card rules, the span/height vocabulary — and NO column lists.
//!   The model fetches the columns it actually needs through the
//!   [`VIEW_COLUMNS_TOOL`] tool. Same posture as Wave 43 lane 17's
//!   `get_node_schema`: the prompt stays roughly constant as the catalogue
//!   grows instead of growing with it.
//! - **The existing admission path.** The model call rides
//!   `ai_policy::authorize_surface_call` with the completion + tool-calling
//!   edges and `chat_runner::resolve_transport` — the same caps, grants,
//!   allowlist and sealed credential the chat runner uses. There is no second
//!   AI path and no report-specific surface row; `surface_key` is
//!   caller-supplied and the org grants it.
//!
//! # Reused from Wave 43 lane 17
//!
//! The loop, the tool-call wire round-trip, the lenient JSON extraction and the
//! usage/provenance ledger are `workflow_authoring`'s. This module supplies the
//! report catalogue, its own one tool, its own issue vocabulary and a
//! spec-shaped diff. Reuse over rebuild: two prose paths that parse JSON
//! differently would be two bugs.

use axum::{extract::State, http::Extensions, routing::post, Json, Router};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::ToSchema;
use uuid::Uuid;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::routes::ai_policy::{authorize_surface_call, org_bound_tx, AiAdmissionAsk, AiEdge};
use crate::routes::chat_runner::{
    self, ChatModelTransport, LoopMessage, ModelCallRequest, ToolCallReq,
};
use crate::routes::report_defs::CatalogColumn;
use crate::routes::workflow_authoring::{
    extract_json_object, tool_calls_wire, AuthorModelInfo, AuthorUsage, AuthoringToolCall,
    MAX_AUTHORING_STEPS,
};
use crate::routes::ApiGeneration;
use crate::state::AppState;
use core_db::ai_policy::{record_usage, AiUsageNew};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::policy::{Action, Module, Permission};
use core_reports::catalog::{FilterOp, ValueType};
use core_reports::{
    CardHeight, CardShape, CardSpan, CardSpec, MeasureSpec, ReportSpec, ReportsError, RunWindow,
    SpecFilter, ViewId,
};

/// The name of the on-demand column tool. Stable: it is the tool id the model
/// calls back on, and the only tool this loop answers.
pub const VIEW_COLUMNS_TOOL: &str = "get_view_columns";

/// The longest transcript one authoring request accepts. A description of a
/// report is a paragraph or two; a pasted document is a caller confusing this
/// surface with a chat, and it would spend the org's tokens on a prompt the
/// catalogue already bounds. Refused typed rather than truncated, because a
/// silently shortened transcript would author something nobody asked for.
pub const MAX_TRANSCRIPT_CHARS: usize = 8_000;

/// The most cards one described dashboard may carry. A dashboard a person can
/// read at a glance has a handful of cards; a longer list is a report or a
/// second dashboard, not a richer one.
pub const MAX_DASHBOARD_CARDS: usize = 8;

/// The authoring step budget for a dashboard. One card takes a column lookup
/// and a verification call like a report does, and a dashboard has several
/// cards plus bounded repair rounds, so the shared report/automation cap is
/// too small for a normal multi-card session.
pub const MAX_DASHBOARD_AUTHORING_STEPS: usize = 24;

/// What one authoring request produces: the existing single report/card draft,
/// or a multi-card dashboard draft. Additive: the default is `report`, so every
/// caller that predates dashboards keeps its exact request shape.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthoringTarget {
    /// One report spec, card and read-back (`spec`/`card` may carry an edit base).
    #[default]
    Report,
    /// A transcript-only dashboard of 1 to 8 cards with a normalized arrangement.
    Dashboard,
}

impl AuthoringTarget {
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            AuthoringTarget::Report => "report",
            AuthoringTarget::Dashboard => "dashboard",
        }
    }
}

// ---------------------------------------------------------------------------
// The compact catalogue (prompt: views, shapes, rules — never columns)
// ---------------------------------------------------------------------------

/// One line of prose per view: what it holds, in the words an author reads.
///
/// This is prompt prose, not a contract. The contract is the column registry in
/// `core_reports::catalog`, which the compiler enforces and the
/// [`VIEW_COLUMNS_TOOL`] serves. `core-reports` carries no view descriptions
/// (that crate is the card contract's, not this lane's), so the blurbs live
/// here, and `every_view_has_a_blurb` fails if a view is added without one.
pub fn view_blurb(view: ViewId) -> &'static str {
    view.blurb()
}

/// The human word for a view slug. Derived, never a second name table: a new
/// view reads correctly the day it ships, as `gap_days` already does.
fn view_words(view: ViewId) -> String {
    view.slug().replace('_', " ")
}

/// The views report authoring may target. Financial read models back one
/// prebuilt report and are refused to stored specs (`ViewId::authorable`), so
/// the authoring prompt must not offer them either — a model that picks one
/// would produce a draft the registry rejects.
fn authorable_views() -> impl Iterator<Item = ViewId> {
    ViewId::ALL.into_iter().filter(|v| v.authorable())
}

/// One catalogue shape as the prompt sees it. Mirrors
/// `report_defs::CatalogShape` deliberately: the prose here is *served* from the
/// same `core_reports::shape_catalogue` the catalogue endpoint uses, so the two
/// cannot disagree about what a chart needs.
fn shape_lines() -> Vec<String> {
    core_reports::shape_catalogue()
        .iter()
        .map(|info| {
            format!(
                "- {} — produced by viz {}; needs {}; default {} wide, {} tall. {}\n  refused when: {}",
                info.shape.slug(),
                info.viz
                    .iter()
                    .map(|v| v.slug())
                    .collect::<Vec<_>>()
                    .join(", "),
                info.data
                    .iter()
                    .map(|d| d.slug())
                    .collect::<Vec<_>>()
                    .join(", "),
                info.default_size.span.slug(),
                info.default_size.height.slug(),
                info.agent_description,
                info.refuses_when
            )
        })
        .collect()
}

/// The OpenAI-format tool definition for the on-demand column fetch. Mirrors
/// `workflow_authoring::node_schema_tool`'s shape: `{name, description,
/// parameters}`; the transport wraps it as `{"type":"function","function":…}`.
pub fn view_columns_tool() -> Value {
    json!({
        "name": VIEW_COLUMNS_TOOL,
        "description": "Return the exact projected and filterable columns of one report view, \
                        by its slug. Call this before writing a spec against a view you have \
                        not used — the column lists are deliberately NOT in this prompt, so \
                        fetch only the views you need.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "view": {
                    "type": "string",
                    "description": "A view slug from the catalogue, e.g. tickets or time_entries."
                }
            },
            "required": ["view"]
        }
    })
}

/// The report authoring contract: the system prompt a single-report request
/// hears. No column lists — their absence is the point.
pub fn report_authoring_system_prompt() -> String {
    let mut prompt = String::new();
    prompt.push_str(REPORT_AUTHORING_INSTRUCTIONS);
    push_authoring_catalogue(&mut prompt);
    prompt
}

/// The dashboard authoring contract: the same catalogue and spec rules plus
/// the multi-card envelope, keys, arrangement and card cap.
pub fn dashboard_authoring_system_prompt() -> String {
    let mut prompt = String::new();
    prompt.push_str(DASHBOARD_AUTHORING_INSTRUCTIONS);
    prompt.push('\n');
    prompt.push_str(REPORT_AUTHORING_RULES);
    push_authoring_catalogue(&mut prompt);
    prompt
}

/// The system prompt for one target.
pub fn authoring_system_prompt(target: AuthoringTarget) -> String {
    match target {
        AuthoringTarget::Report => report_authoring_system_prompt(),
        AuthoringTarget::Dashboard => dashboard_authoring_system_prompt(),
    }
}

const REPORT_AUTHORING_RULES: &str = "\
Rules the validator enforces (a draft that breaks one comes back rejected):
- `spec.view` must be one of the view slugs in the catalogue below.
- At most 8 filters. Each names a column from that view's FILTERABLE list \
  (call get_view_columns to see it). Operators: eq, not_eq, lt, lt_eq, gt, gt_eq \
  take a value; is_null and is_not_null take none. The value's type must match the \
  column: a uuid filter takes a uuid string, a text column a string, a date column \
  YYYY-MM-DD, a timestamp an RFC 3339 instant, an int column an integer, a bool \
  true or false. One filter per (column, operator).
- At most 3 group-by dimensions, any COLUMN of the view except org_id, which is \
  the tenancy seam and never a report dimension. No dimension twice. An empty \
  group_by means one grand-total row.
- Between 1 and 4 measures. `count` may omit its column; sum, avg, min and max \
  require one, and only accept the types the catalogue allows (sum and avg need a \
  number; min and max need a number or a date/timestamp). No two measures may \
  produce the same output column.
- `viz` is one of: bar, line, pie, stat, table. The card SHAPE is derived from the \
  spec, never sent: a chart needs a group-by dimension, a stat needs exactly one \
  measure and no dimension, a table is what is left.
- A `stat` is refused if it carries a second measure or any dimension.
- `card.window_days` is 1 to 366. `card.refresh.every_minutes` is 5 to 43200. The \
  window may not exceed the refresh reach, where `reach_days: 0` means the whole \
  window. The refresh may not be slower than the window it displays.
- The card must draw something. A chart or table whose filters resolve to zero rows \
  is refused, so prefer a filter the data can satisfy or a stat whose number is a \
  legitimate zero.

When you are unsure which columns a view has, call get_view_columns(view) first; you \
may call it for several views before answering.
";

const REPORT_AUTHORING_INSTRUCTIONS: &str = "\
You author Marula reports from a caller's transcript.

Emit ONLY a JSON object, no prose and no code fences, shaped:
{\"name\": <string>,
 \"spec\": {\"view\": <view slug>, \"filters\": [{\"column\": <string>, \"op\": <operator>, \"value\": <typed operand, omitted when the operator takes none>}], \"group_by\": [<column>], \"measures\": [{\"agg\": <aggregate>, \"column\": <string, omitted for count(*)>}], \"viz\": <viz slug>},
 \"card\": {\"size\": {\"span\": <span>, \"height\": <height>}, \"window_days\": <integer>, \"refresh\": {\"every_minutes\": <integer>, \"reach_days\": <integer>}}}

Rules the validator enforces (a draft that breaks one comes back rejected):
- `spec.view` must be one of the view slugs in the catalogue below.
- At most 8 filters. Each names a column from that view's FILTERABLE list \
  (call get_view_columns to see it). Operators: eq, not_eq, lt, lt_eq, gt, gt_eq \
  take a value; is_null and is_not_null take none. The value's type must match the \
  column: a uuid filter takes a uuid string, a text column a string, a date column \
  YYYY-MM-DD, a timestamp an RFC 3339 instant, an int column an integer, a bool \
  true or false. One filter per (column, operator).
- At most 3 group-by dimensions, any COLUMN of the view except org_id, which is \
  the tenancy seam and never a report dimension. No dimension twice. An empty \
  group_by means one grand-total row.
- Between 1 and 4 measures. `count` may omit its column; sum, avg, min and max \
  require one, and only accept the types the catalogue allows (sum and avg need a \
  number; min and max need a number or a date/timestamp). No two measures may \
  produce the same output column.
- `viz` is one of: bar, line, pie, stat, table. The card SHAPE is derived from the \
  spec, never sent: a chart needs a group-by dimension, a stat needs exactly one \
  measure and no dimension, a table is what is left.
- A `stat` is refused if it carries a second measure or any dimension.
- `card.window_days` is 1 to 366. `card.refresh.every_minutes` is 5 to 43200. The \
  window may not exceed the refresh reach, where `reach_days: 0` means the whole \
  window. The refresh may not be slower than the window it displays.
- The card must draw something. A chart or table whose filters resolve to zero rows \
  is refused, so prefer a filter the data can satisfy or a stat whose number is a \
  legitimate zero.

When you are unsure which columns a view has, call get_view_columns(view) first; you \
may call it for several views before answering.
";

const DASHBOARD_AUTHORING_INSTRUCTIONS: &str = "\
You author Marula dashboards from a caller's transcript.

Emit ONLY a JSON object, no prose and no code fences, shaped:
{\"name\": <optional draft label>,
 \"cards\": [{\"key\": <short unique key>, \"name\": <card name, max 200 characters>, \"spec\": <report spec>, \"card\": <card>}],
 \"arrangement\": [{\"card\": <card key>, \"span\": <span, optional>, \"height\": <height, optional>}]}

Each card's `spec` and `card` use the same JSON shapes as a report:
{\"view\": <view slug>, \"filters\": [{\"column\": <string>, \"op\": <operator>, \"value\": <typed operand, omitted when the operator takes none>}], \"group_by\": [<column>], \"measures\": [{\"agg\": <aggregate>, \"column\": <string, omitted for count(*)>}], \"viz\": <viz slug>}
{\"size\": {\"span\": <span>, \"height\": <height>}, \"window_days\": <integer>, \"refresh\": {\"every_minutes\": <integer>, \"reach_days\": <integer>}}

Rules the validator enforces for a dashboard:
- Between 1 and 8 cards. Every card has a unique key; a missing key becomes card_1, card_2, ...
- Each card's `spec` and `card` follow the same rules as a report, below. Call verify_report_draft for a card when you want to know whether it draws.
- `arrangement` is the dashboard order, top to bottom. It names cards by key and may list each card once. Omit it to use declaration order. A slot's `span` or `height` overrides that card's size and is written back to the card; only order, span and height are kept.
- A card omitted from `arrangement` is appended in declaration order.
- The dashboard name is advisory only; each card's `name` is the saved report name.
";

fn push_authoring_catalogue(prompt: &mut String) {
    prompt.push_str("VIEW CATALOGUE (slug — what it holds):\n");
    for view in authorable_views() {
        prompt.push_str(&format!("- {} — {}\n", view.slug(), view_blurb(view)));
    }

    prompt.push_str("\nCARD SHAPES (shape — viz — what the reader gets):\n");
    for line in shape_lines() {
        prompt.push_str(&line);
        prompt.push('\n');
    }

    prompt.push_str("\nCARD RULES:\n");
    for rule in core_reports::rules() {
        prompt.push_str(&format!("- {rule}\n"));
    }

    prompt.push_str(&format!(
        "\nSIZES: spans {}; heights {}.\n",
        CardSpan::ALL
            .iter()
            .map(|s| s.slug())
            .collect::<Vec<_>>()
            .join(", "),
        CardHeight::ALL
            .iter()
            .map(|h| h.slug())
            .collect::<Vec<_>>()
            .join(", ")
    ));
}

/// The value class slug for a column type (`uuid | text | timestamp | date |
/// int | bool`), the same slug the builder and the catalogue endpoint publish.
fn value_type_slug(ty: ValueType) -> &'static str {
    match ty {
        ValueType::Uuid => "uuid",
        ValueType::Text => "text",
        ValueType::Timestamp => "timestamp",
        ValueType::Date => "date",
        ValueType::Int | ValueType::BigInt => "int",
        ValueType::Numeric => "numeric",
        ValueType::Bool => "bool",
    }
}

/// Runs the on-demand column tool for one call, returning the tool-result string
/// the loop feeds back to the model. Pure and synchronous: the catalog is a
/// static Rust declaration, so there is no I/O and no second HTTP hop.
pub fn run_view_columns_tool(args: &Value) -> String {
    let slug = args
        .get("view")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if slug.is_empty() {
        return json!({ "found": false, "error": "view is required" }).to_string();
    }
    let Some(view) = ViewId::parse(slug) else {
        return json!({
            "found": false,
            "error": format!("unknown view {slug:?}; use a slug from the catalogue")
        })
        .to_string();
    };
    let column = |name: &str| {
        core_reports::lookup_column(view, name).map(|def| CatalogColumn {
            name: def.name.to_string(),
            value_type: value_type_slug(def.value_type).to_string(),
            additive: def.additive,
        })
    };
    let columns: Vec<CatalogColumn> = view
        .columns()
        .iter()
        .map(|c| CatalogColumn {
            name: c.name.to_string(),
            value_type: value_type_slug(c.value_type).to_string(),
            additive: c.additive,
        })
        .collect();
    let filterable: Vec<CatalogColumn> = view
        .filterable()
        .iter()
        .filter_map(|name| column(name))
        .collect();
    let anchor = view
        .time_anchor()
        .map(|(name, ty)| json!({ "column": name, "value_type": value_type_slug(ty) }));
    json!({
        "found": true,
        "view": view.slug(),
        "columns": columns,
        "filterable": filterable,
        "time_anchor": anchor,
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// Typed issues
// ---------------------------------------------------------------------------

/// One author-time refusal, pointed and stable so a UI can render it. The field
/// names match `workflow_authoring::AuthoringIssue` so one review component can
/// draw either surface's issues; the vocabulary is this module's because a
/// report fails in report-shaped ways (`unknown_column`, `window_wider_…`).
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq, Eq)]
pub struct ReportAuthoringIssue {
    /// A stable machine code (`unknown_column`, `invalid_card`, …).
    pub code: String,
    /// The offending spec or card member, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The dashboard card this issue belongs to, zero-based. `None` for a
    /// single-report issue or a dashboard-wide issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_index: Option<usize>,
    pub message: String,
}

impl ReportAuthoringIssue {
    fn new(code: &str, path: Option<String>, message: String) -> Self {
        Self {
            code: code.to_string(),
            path,
            card_index: None,
            message,
        }
    }

    fn for_card(card_index: usize, code: &str, path: Option<String>, message: String) -> Self {
        let path = Some(match path {
            Some(member) if !member.is_empty() => format!("cards[{card_index}].{member}"),
            _ => format!("cards[{card_index}]"),
        });
        Self {
            code: code.to_string(),
            path,
            card_index: Some(card_index),
            message: format!("Card {}: {message}", card_index + 1),
        }
    }
}

/// Maps a registry error to a typed issue. Every [`ReportsError`] variant gets a
/// stable code, so a caller branches instead of parsing prose.
pub fn issue_from_reports_error(error: &ReportsError) -> ReportAuthoringIssue {
    let (code, path): (&str, Option<String>) = match error {
        ReportsError::UnknownColumn { name, .. } => ("unknown_column", Some(name.clone())),
        ReportsError::InvalidSpec { field, .. } => ("invalid_spec", Some(field.clone())),
        ReportsError::InvalidCard { field, .. } => ("invalid_card", Some(field.clone())),
        ReportsError::WindowWiderThanRefresh { .. } => ("window_wider_than_refresh", None),
        ReportsError::RefreshSlowerThanWindow { .. } => ("refresh_slower_than_window", None),
        ReportsError::EmptyCard { shape, failure } => (
            "empty_card",
            Some(format!("{}/{}", shape.slug(), failure.slug())),
        ),
        ReportsError::InvalidWindow(_) => ("invalid_window", None),
        ReportsError::InvalidLimit(_) => ("invalid_limit", None),
        ReportsError::InvalidCursor => ("invalid_cursor", None),
    };
    ReportAuthoringIssue::new(code, path, error.to_string())
}

// ---------------------------------------------------------------------------
// The draft and its validation
// ---------------------------------------------------------------------------

/// A validated report draft: the spec, its card, the shape the pair derives, and
/// the plain-English read-back. `shape` is derived by the contract's one
/// derivation (`CardShape::of`), never sent by the model.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReportDraft {
    /// Advisory name from the model's answer envelope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub spec: ReportSpec,
    pub card: CardSpec,
    /// `chart` | `stat` | `table`, from `CardShape::of(&spec)`.
    pub shape: String,
    /// One sentence saying what the report shows. Derived from the spec and the
    /// card, so it cannot drift from the data the way a model-written summary
    /// can.
    pub reads: String,
}

/// One validated multi-card dashboard draft. The dashboard itself has no
/// stored entity or name; `name` is the model's advisory label and only each
/// card's `name` is persisted (as its report-definition name).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DashboardDraft {
    /// Advisory draft label from the model's answer envelope. Never stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// One sentence saying what the dashboard shows, derived from its cards.
    pub reads: String,
    /// Cards in declaration order; every card carries its original zero-based
    /// `index` and its effective (arrangement-normalized) size.
    pub cards: Vec<DashboardCardDraft>,
    /// The normalized display order and slot sizes.
    pub arrangement: Vec<DashboardPlacement>,
}

/// One card of a dashboard draft, validated and with its plain-English
/// read-back and structural additions against a fresh base.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DashboardCardDraft {
    /// Zero-based position in the model's `cards` array.
    pub index: usize,
    /// The card's saved report-definition name, when the model named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub spec: ReportSpec,
    /// The card with the arrangement's effective span/height written back.
    pub card: CardSpec,
    /// `chart` | `stat` | `table`, from `CardShape::of(&spec)`.
    pub shape: String,
    /// One sentence saying what this card shows.
    pub reads: String,
    /// Structural additions against a fresh base (a card has no prior draft).
    pub diff: Vec<ReportDiffEntry>,
}

/// One normalized dashboard slot: a card reference plus its effective size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct DashboardPlacement {
    /// The zero-based `index` of the card in `cards`.
    pub card_index: usize,
    /// The effective span, written back into that card's `CardSpec.size`.
    pub span: CardSpan,
    /// The effective height, written back into that card's `CardSpec.size`.
    pub height: CardHeight,
}

/// The result of parsing one raw dashboard answer: the draft (present when the
/// cards decoded and keyed cleanly) and any typed issues.
#[derive(Debug, Clone)]
pub struct ParsedDashboardDraft {
    pub dashboard: Option<DashboardDraft>,
    pub issues: Vec<ReportAuthoringIssue>,
    /// The raw card keys aligned with `dashboard.cards`, kept so a repair that
    /// reorders cards can still recognise the same card across rounds.
    card_keys: Vec<String>,
}

#[derive(Debug, Clone)]
struct DashboardCardCandidate {
    key: String,
    name: Option<String>,
    spec: ReportSpec,
    card: CardSpec,
}

/// The model's answer envelope. `spec` and `card` are the accepted fields; `name`
/// is advisory and passes to the save route unchanged.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ReportAuthoringEnvelope {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub spec: Option<Value>,
    #[serde(default)]
    pub card: Option<Value>,
}

/// The result of parsing one raw model answer: the draft (present only when the
/// pair validated), and any typed issues.
#[derive(Debug, Clone)]
pub struct ParsedReportDraft {
    pub draft: Option<ReportDraft>,
    pub issues: Vec<ReportAuthoringIssue>,
}

/// The caller's current draft, when editing. A report definition MAY carry a
/// card (migration 0180), but a definition saved before that, or authored
/// without one, has none — so `card` stays optional here: the server diffs
/// against a card only when the caller presents one, never against a card
/// nobody chose.
#[derive(Debug, Clone)]
pub struct CurrentDraft {
    pub name: Option<String>,
    pub spec: ReportSpec,
    pub card: Option<CardSpec>,
}

/// Validates a candidate spec + card through the SAME boundary the save and run
/// routes use: registry validation for both, then the shared compile path. Pure.
///
/// `scope` is the caller's, so the compile check is the compile the caller would
/// actually run. `now` anchors the window; a base with no card is compiled over
/// the default thirty days.
pub fn validate_candidate(
    spec: &ReportSpec,
    card: Option<&CardSpec>,
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
) -> Vec<ReportAuthoringIssue> {
    let mut issues = Vec::new();
    if let Err(error) = spec.validate() {
        issues.push(issue_from_reports_error(&error));
    }
    if let Some(card) = card {
        if let Err(error) = card.validate() {
            issues.push(issue_from_reports_error(&error));
        }
    }
    if !issues.is_empty() {
        return issues;
    }
    // The same compile the run routes execute. A spec that validates but cannot
    // compile (an identifier the registry refuses later in the path) is a draft
    // the reviewer must not be told is ready.
    let window = match card {
        Some(card) => card_window(card, now),
        None => RunWindow {
            start: now - Duration::days(30),
            end: now,
        },
    };
    if let Err(error) = spec.compile_windowed(scope, core_reports::PAGE_LIMIT_DEFAULT, window) {
        issues.push(issue_from_reports_error(&error));
    }
    issues
}

/// The full parse+validate path one raw model answer takes: extract JSON →
/// split the envelope → validate the spec + card pair. Lenient about
/// extraction, strict about validation.
pub fn parse_report_output(
    raw: &str,
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
) -> ParsedReportDraft {
    let Some(value) = extract_json_object(raw) else {
        return ParsedReportDraft {
            draft: None,
            issues: vec![ReportAuthoringIssue::new(
                "not_json",
                None,
                "the model's answer contained no JSON object".to_string(),
            )],
        };
    };
    let envelope: ReportAuthoringEnvelope =
        serde_json::from_value(value.clone()).unwrap_or_default();
    let (Some(spec_value), Some(card_value)) = (envelope.spec, envelope.card) else {
        return ParsedReportDraft {
            draft: None,
            issues: vec![ReportAuthoringIssue::new(
                "no_draft",
                None,
                "the JSON object carried no `spec` and `card` pair".to_string(),
            )],
        };
    };
    let spec: ReportSpec = match serde_json::from_value(spec_value) {
        Ok(spec) => spec,
        Err(error) => {
            return ParsedReportDraft {
                draft: None,
                issues: vec![ReportAuthoringIssue::new(
                    "bad_spec_shape",
                    Some("spec".to_string()),
                    format!("the spec does not deserialize: {error}"),
                )],
            }
        }
    };
    let card: CardSpec = match serde_json::from_value(card_value) {
        Ok(card) => card,
        Err(error) => {
            return ParsedReportDraft {
                draft: None,
                issues: vec![ReportAuthoringIssue::new(
                    "bad_card_shape",
                    Some("card".to_string()),
                    format!("the card does not deserialize: {error}"),
                )],
            }
        }
    };
    let issues = validate_candidate(&spec, Some(&card), scope, now);
    let reads = describe_report(&spec, &card);
    let shape = CardShape::of(&spec).slug().to_string();
    let draft = if issues.is_empty() {
        Some(ReportDraft {
            name: envelope.name,
            spec,
            card,
            shape,
            reads,
        })
    } else {
        None
    };
    ParsedReportDraft { draft, issues }
}

/// The full parse+validate+normalize path one raw dashboard answer takes.
///
/// Structural failures (no cards, too many cards, an undecodable card, a
/// duplicate key) return typed issues and no draft. Arrangement problems are
/// typed too, but the cards still normalize best-effort so a reviewer can see
/// them; `valid` is false either way because `issues` is non-empty.
pub fn parse_dashboard_output(
    raw: &str,
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
) -> ParsedDashboardDraft {
    let Some(value) = extract_json_object(raw) else {
        return ParsedDashboardDraft {
            dashboard: None,
            issues: vec![ReportAuthoringIssue::new(
                "not_json",
                None,
                "the model's answer contained no JSON object".to_string(),
            )],
            card_keys: Vec::new(),
        };
    };
    let Some(object) = value.as_object() else {
        return ParsedDashboardDraft {
            dashboard: None,
            issues: vec![ReportAuthoringIssue::new(
                "not_json",
                None,
                "the model's answer was not a JSON object".to_string(),
            )],
            card_keys: Vec::new(),
        };
    };
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let Some(cards_array) = object.get("cards").and_then(Value::as_array) else {
        return ParsedDashboardDraft {
            dashboard: None,
            issues: vec![ReportAuthoringIssue::new(
                "no_cards",
                Some("cards".to_string()),
                "the dashboard carried no `cards` array".to_string(),
            )],
            card_keys: Vec::new(),
        };
    };
    if cards_array.is_empty() {
        return ParsedDashboardDraft {
            dashboard: None,
            issues: vec![ReportAuthoringIssue::new(
                "no_cards",
                Some("cards".to_string()),
                "a dashboard needs at least one card".to_string(),
            )],
            card_keys: Vec::new(),
        };
    }
    if cards_array.len() > MAX_DASHBOARD_CARDS {
        return ParsedDashboardDraft {
            dashboard: None,
            issues: vec![ReportAuthoringIssue::new(
                "too_many_cards",
                Some("cards".to_string()),
                format!(
                    "the dashboard carried {} cards; at most {MAX_DASHBOARD_CARDS} are allowed",
                    cards_array.len()
                ),
            )],
            card_keys: Vec::new(),
        };
    }

    let mut issues: Vec<ReportAuthoringIssue> = Vec::new();
    let mut seen_keys: Vec<String> = Vec::new();
    let mut candidates: Vec<Option<DashboardCardCandidate>> = Vec::new();
    let mut structural_failed = false;

    for (index, raw_card) in cards_array.iter().enumerate() {
        let Some(card_object) = raw_card.as_object() else {
            issues.push(ReportAuthoringIssue::for_card(
                index,
                "bad_card_shape",
                None,
                "each card must be a JSON object".to_string(),
            ));
            structural_failed = true;
            candidates.push(None);
            continue;
        };
        let raw_key = card_object
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let key = if raw_key.is_empty() {
            format!("card_{}", index + 1)
        } else {
            raw_key.to_string()
        };
        if seen_keys.iter().any(|seen| seen == &key) {
            issues.push(ReportAuthoringIssue::for_card(
                index,
                "duplicate_card_key",
                Some("key".to_string()),
                format!("card key {key:?} is already used by an earlier card"),
            ));
            structural_failed = true;
        } else {
            seen_keys.push(key.clone());
        }
        let card_name = card_object
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let spec = match card_object.get("spec") {
            Some(spec_value) => match serde_json::from_value::<ReportSpec>(spec_value.clone()) {
                Ok(spec) => Some(spec),
                Err(error) => {
                    issues.push(ReportAuthoringIssue::for_card(
                        index,
                        "bad_spec_shape",
                        Some("spec".to_string()),
                        format!("the spec does not deserialize: {error}"),
                    ));
                    structural_failed = true;
                    None
                }
            },
            None => {
                issues.push(ReportAuthoringIssue::for_card(
                    index,
                    "bad_spec_shape",
                    Some("spec".to_string()),
                    "the card has no `spec` object".to_string(),
                ));
                structural_failed = true;
                None
            }
        };
        let card = match card_object.get("card") {
            Some(card_value) => match serde_json::from_value::<CardSpec>(card_value.clone()) {
                Ok(card) => Some(card),
                Err(error) => {
                    issues.push(ReportAuthoringIssue::for_card(
                        index,
                        "bad_card_shape",
                        Some("card".to_string()),
                        format!("the card does not deserialize: {error}"),
                    ));
                    structural_failed = true;
                    None
                }
            },
            None => {
                issues.push(ReportAuthoringIssue::for_card(
                    index,
                    "bad_card_shape",
                    Some("card".to_string()),
                    "the card has no `card` object".to_string(),
                ));
                structural_failed = true;
                None
            }
        };
        match (spec, card) {
            (Some(spec), Some(card)) => {
                for issue in validate_candidate(&spec, Some(&card), scope, now) {
                    issues.push(ReportAuthoringIssue::for_card(
                        index,
                        &issue.code,
                        issue.path,
                        issue.message,
                    ));
                }
                candidates.push(Some(DashboardCardCandidate {
                    key,
                    name: card_name,
                    spec,
                    card,
                }));
            }
            _ => candidates.push(None),
        }
    }

    if structural_failed || candidates.iter().any(Option::is_none) {
        return ParsedDashboardDraft {
            dashboard: None,
            issues,
            card_keys: Vec::new(),
        };
    }
    let mut cards_meta: Vec<DashboardCardCandidate> = candidates.into_iter().flatten().collect();

    let mut order: Vec<usize> = Vec::new();
    match object.get("arrangement") {
        None | Some(Value::Null) => {}
        Some(Value::Array(entries)) => {
            for (slot, entry) in entries.iter().enumerate() {
                let Some(entry_object) = entry.as_object() else {
                    issues.push(ReportAuthoringIssue::new(
                        "invalid_arrangement",
                        Some(format!("arrangement[{slot}]")),
                        "each arrangement slot must be an object with a `card` key".to_string(),
                    ));
                    continue;
                };
                let key = entry_object
                    .get("card")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|key| !key.is_empty());
                let Some(key) = key else {
                    issues.push(ReportAuthoringIssue::new(
                        "invalid_arrangement",
                        Some(format!("arrangement[{slot}].card")),
                        "the arrangement slot has no card key".to_string(),
                    ));
                    continue;
                };
                let Some(card_index) = cards_meta
                    .iter()
                    .position(|candidate| candidate.key.as_str() == key)
                else {
                    issues.push(ReportAuthoringIssue::new(
                        "unknown_arrangement_card",
                        Some(format!("arrangement[{slot}].card")),
                        format!("the arrangement references unknown card {key:?}"),
                    ));
                    continue;
                };
                if order.contains(&card_index) {
                    issues.push(ReportAuthoringIssue {
                        code: "duplicate_arrangement_card".to_string(),
                        path: Some(format!("arrangement[{slot}].card")),
                        card_index: Some(card_index),
                        message: format!(
                            "Card {}: the arrangement lists card {key:?} more than once",
                            card_index + 1
                        ),
                    });
                    continue;
                }
                let span = match entry_object.get("span") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(slug)) => match CardSpan::parse(slug) {
                        Some(span) => Some(span),
                        None => {
                            issues.push(ReportAuthoringIssue {
                                code: "invalid_arrangement".to_string(),
                                path: Some(format!("arrangement[{slot}].span")),
                                card_index: Some(card_index),
                                message: format!(
                                    "Card {}: span must be one of {}",
                                    card_index + 1,
                                    CardSpan::ALL
                                        .iter()
                                        .map(|span| span.slug())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ),
                            });
                            None
                        }
                    },
                    Some(_) => {
                        issues.push(ReportAuthoringIssue {
                            code: "invalid_arrangement".to_string(),
                            path: Some(format!("arrangement[{slot}].span")),
                            card_index: Some(card_index),
                            message: format!("Card {}: span must be a size slug", card_index + 1),
                        });
                        None
                    }
                };
                let height = match entry_object.get("height") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(slug)) => match CardHeight::parse(slug) {
                        Some(height) => Some(height),
                        None => {
                            issues.push(ReportAuthoringIssue {
                                code: "invalid_arrangement".to_string(),
                                path: Some(format!("arrangement[{slot}].height")),
                                card_index: Some(card_index),
                                message: format!(
                                    "Card {}: height must be one of {}",
                                    card_index + 1,
                                    CardHeight::ALL
                                        .iter()
                                        .map(|height| height.slug())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ),
                            });
                            None
                        }
                    },
                    Some(_) => {
                        issues.push(ReportAuthoringIssue {
                            code: "invalid_arrangement".to_string(),
                            path: Some(format!("arrangement[{slot}].height")),
                            card_index: Some(card_index),
                            message: format!("Card {}: height must be a size slug", card_index + 1),
                        });
                        None
                    }
                };
                if let Some(span) = span {
                    cards_meta[card_index].card.size.span = span;
                }
                if let Some(height) = height {
                    cards_meta[card_index].card.size.height = height;
                }
                order.push(card_index);
            }
        }
        Some(_) => {
            issues.push(ReportAuthoringIssue::new(
                "invalid_arrangement",
                Some("arrangement".to_string()),
                "the arrangement must be a list of slots".to_string(),
            ));
        }
    }
    // Cards the arrangement did not name are appended in declaration order.
    for index in 0..cards_meta.len() {
        if !order.contains(&index) {
            order.push(index);
        }
    }

    let mut cards: Vec<DashboardCardDraft> = Vec::with_capacity(cards_meta.len());
    for (index, candidate) in cards_meta.iter().enumerate() {
        let shape = CardShape::of(&candidate.spec).slug().to_string();
        let reads = describe_report(&candidate.spec, &candidate.card);
        let diff = diff_drafts(
            None,
            &ReportDraft {
                name: candidate.name.clone(),
                spec: candidate.spec.clone(),
                card: candidate.card,
                shape: shape.clone(),
                reads: reads.clone(),
            },
        );
        cards.push(DashboardCardDraft {
            index,
            name: candidate.name.clone(),
            spec: candidate.spec.clone(),
            card: candidate.card,
            shape,
            reads,
            diff,
        });
    }
    let arrangement: Vec<DashboardPlacement> = order
        .into_iter()
        .filter_map(|card_index| {
            cards_meta
                .get(card_index)
                .map(|candidate| DashboardPlacement {
                    card_index,
                    span: candidate.card.size.span,
                    height: candidate.card.size.height,
                })
        })
        .collect();
    let reads = if cards.is_empty() {
        "An empty dashboard.".to_string()
    } else {
        let parts = cards
            .iter()
            .map(|card| {
                let label = card
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("Card {}", card.index + 1));
                format!("{label}: {}", card.reads)
            })
            .collect::<Vec<_>>()
            .join(" ");
        let card_word = if cards.len() == 1 { "card" } else { "cards" };
        format!("A dashboard of {} {card_word} — {parts}", cards.len())
    };
    ParsedDashboardDraft {
        dashboard: Some(DashboardDraft {
            name,
            reads,
            cards,
            arrangement,
        }),
        issues,
        card_keys: cards_meta.iter().map(|card| card.key.clone()).collect(),
    }
}

// ---------------------------------------------------------------------------
// The plain-English read-back
// ---------------------------------------------------------------------------

fn measure_phrase(measure: &MeasureSpec) -> String {
    match (&measure.agg, &measure.column) {
        (core_reports::Aggregate::Count, None) => "a count of rows".to_string(),
        (core_reports::Aggregate::Count, Some(column)) => {
            format!("a count of {}", column.replace('_', " "))
        }
        (agg, Some(column)) => {
            let word = match agg {
                core_reports::Aggregate::Sum => "the sum of",
                core_reports::Aggregate::Avg => "the average of",
                core_reports::Aggregate::Min => "the lowest",
                core_reports::Aggregate::Max => "the highest",
                core_reports::Aggregate::Count => "a count of",
            };
            format!("{word} {}", column.replace('_', " "))
        }
        (agg, None) => agg.slug().to_string(),
    }
}

fn operator_words(op: FilterOp) -> &'static str {
    use FilterOp::*;
    match op {
        Eq => "is",
        NotEq => "is not",
        Lt => "is below",
        LtEq => "is at or below",
        Gt => "is above",
        GtEq => "is at or above",
        IsNull => "is empty",
        IsNotNull => "is set",
    }
}

/// The operand as it reads in a sentence. A typed operand renders plainly; a
/// date keeps its day, a timestamp its instant, text keeps its quotes so it is
/// visibly a value rather than a column name.
fn operand_words(value: &core_reports::FilterValue) -> String {
    use core_reports::FilterValue::*;
    match value {
        Text(text) => format!("\"{text}\""),
        Uuid(id) => id.to_string(),
        Timestamp(ts) => ts.to_rfc3339(),
        Date(day) => day.to_string(),
        Int(n) => n.to_string(),
        Bool(true) => "true".to_string(),
        Bool(false) => "false".to_string(),
    }
}

fn filter_phrase(filter: &SpecFilter) -> String {
    let column = filter.column.replace('_', " ");
    match &filter.value {
        Some(value) => format!(
            "{column} {} {}",
            operator_words(filter.op),
            operand_words(value)
        ),
        None => format!("{column} {}", operator_words(filter.op)),
    }
}

fn every_words(minutes: u32) -> String {
    if minutes.is_multiple_of(24 * 60) {
        match minutes / (24 * 60) {
            1 => "every day".to_string(),
            days => format!("every {days} days"),
        }
    } else if minutes.is_multiple_of(60) {
        match minutes / 60 {
            1 => "every hour".to_string(),
            hours => format!("every {hours} hours"),
        }
    } else {
        format!("every {minutes} minutes")
    }
}

fn plural(n: u32) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// One sentence saying what the report shows and how its card behaves. Derived
/// from the validated spec and card, so the read-back and the data cannot
/// disagree.
pub fn describe_report(spec: &ReportSpec, card: &CardSpec) -> String {
    let shape = CardShape::of(spec).slug();
    let measures = spec
        .measures
        .iter()
        .map(measure_phrase)
        .collect::<Vec<_>>()
        .join(", ");
    let mut sentence = if spec.group_by.is_empty() {
        format!(
            "A {shape} over {}, showing {measures}",
            view_words(spec.view)
        )
    } else {
        format!(
            "A {shape} over {} grouped by {}, showing {measures}",
            view_words(spec.view),
            spec.group_by
                .iter()
                .map(|d| d.replace('_', " "))
                .collect::<Vec<_>>()
                .join(" and ")
        )
    };
    if !spec.filters.is_empty() {
        sentence.push_str(", limited to rows where ");
        sentence.push_str(
            &spec
                .filters
                .iter()
                .map(filter_phrase)
                .collect::<Vec<_>>()
                .join(" and "),
        );
    }
    sentence.push_str(&format!(
        ". It spans the last {} day{}, refreshes {}, and sits {} wide and {} tall.",
        card.window_days,
        plural(card.window_days),
        every_words(card.refresh.every_minutes),
        card.size.span.slug(),
        card.size.height.slug()
    ));
    sentence
}

// ---------------------------------------------------------------------------
// The structural diff
// ---------------------------------------------------------------------------

/// One structural change between the caller's current draft and the proposal.
/// The caller renders these as the review diff; nothing is applied here.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq, Eq)]
pub struct ReportDiffEntry {
    /// `add`, `remove` or `change`.
    pub op: String,
    /// A stable location, e.g. `view`, `group_by/priority`, `measures/count`,
    /// `filters/priority:eq`, `card/window_days`.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub before: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub after: Option<Value>,
}

fn filter_key(filter: &SpecFilter) -> String {
    // The operator's serde slug is its wire spelling (`eq`, `is_null`), so the
    // key matches what the client already renders.
    let op = serde_json::to_value(filter.op)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "op".to_string());
    format!("{}:{op}", filter.column)
}

fn keyed<'a, T, F>(items: &'a [T], key: F) -> Vec<(String, &'a T)>
where
    F: Fn(&'a T) -> String,
{
    items.iter().map(|item| (key(item), item)).collect()
}

fn push_entries(
    entries: &mut Vec<ReportDiffEntry>,
    section: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) {
    match (before, after) {
        (None, Some(after)) => entries.push(ReportDiffEntry {
            op: "add".to_string(),
            path: section.to_string(),
            before: None,
            after: Some(after.clone()),
        }),
        (Some(before), None) => entries.push(ReportDiffEntry {
            op: "remove".to_string(),
            path: section.to_string(),
            before: Some(before.clone()),
            after: None,
        }),
        (Some(before), Some(after)) if before != after => entries.push(ReportDiffEntry {
            op: "change".to_string(),
            path: section.to_string(),
            before: Some(before.clone()),
            after: Some(after.clone()),
        }),
        _ => {}
    }
}

/// A structural diff between a base draft and a proposal, keyed by column and
/// output name so a re-ordering is not a change. Pure.
///
/// A missing base (a fresh description) diffs against nothing: every member of
/// the proposal is an `add`, which is what a reviewer reading "what will this
/// report be" needs to see. A base with no card — a definition saved without
/// one — shows its card members as additions rather than pretending a card was
/// there.
pub fn diff_drafts(base: Option<&CurrentDraft>, draft: &ReportDraft) -> Vec<ReportDiffEntry> {
    let mut entries = Vec::new();

    // Top-level spec members. `name` is advisory and has no base: the caller's
    // current definition name is not part of the spec being diffed, so a
    // proposed name always reads as an addition.
    let named = draft.name.clone().map(Value::String);
    for (path, before, after) in [
        (
            "view",
            base.map(|base| json!(base.spec.view.slug())),
            Some(json!(draft.spec.view.slug())),
        ),
        (
            "viz",
            base.map(|base| json!(base.spec.viz.slug())),
            Some(json!(draft.spec.viz.slug())),
        ),
        ("name", None, named.as_ref().cloned()),
    ] {
        push_entries(&mut entries, path, before.as_ref(), after.as_ref());
    }

    // Group-by dimensions, keyed by column.
    let base_dims: Vec<String> = base
        .map(|base| base.spec.group_by.clone())
        .unwrap_or_default();
    for dim in &draft.spec.group_by {
        if !base_dims.contains(dim) {
            entries.push(ReportDiffEntry {
                op: "add".to_string(),
                path: format!("group_by/{}", dim.replace('_', " ")),
                before: None,
                after: Some(json!(dim)),
            });
        }
    }
    for dim in &base_dims {
        if !draft.spec.group_by.contains(dim) {
            entries.push(ReportDiffEntry {
                op: "remove".to_string(),
                path: format!("group_by/{}", dim.replace('_', " ")),
                before: Some(json!(dim)),
                after: None,
            });
        }
    }

    // Measures, keyed by the output column they produce.
    let base_measures: Vec<(String, Value)> = base
        .map(|base| {
            keyed(&base.spec.measures, |m| m.output_name())
                .into_iter()
                .map(|(name, measure)| (name, serde_json::to_value(measure).unwrap_or(Value::Null)))
                .collect()
        })
        .unwrap_or_default();
    let draft_measures: Vec<(String, Value)> = keyed(&draft.spec.measures, |m| m.output_name())
        .into_iter()
        .map(|(name, measure)| (name, serde_json::to_value(measure).unwrap_or(Value::Null)))
        .collect();
    for (name, after) in &draft_measures {
        match base_measures.iter().find(|(k, _)| k == name) {
            None => push_entries(&mut entries, &format!("measures/{name}"), None, Some(after)),
            Some((_, before)) => push_entries(
                &mut entries,
                &format!("measures/{name}"),
                Some(before),
                Some(after),
            ),
        }
    }
    for (name, before) in &base_measures {
        if !draft_measures.iter().any(|(k, _)| k == name) {
            push_entries(
                &mut entries,
                &format!("measures/{name}"),
                Some(before),
                None,
            );
        }
    }

    // Filters, keyed by column + operator.
    let base_filters: Vec<(String, Value)> = base
        .map(|base| {
            keyed(&base.spec.filters, filter_key)
                .into_iter()
                .map(|(key, filter)| (key, serde_json::to_value(filter).unwrap_or(Value::Null)))
                .collect()
        })
        .unwrap_or_default();
    let draft_filters: Vec<(String, Value)> = keyed(&draft.spec.filters, filter_key)
        .into_iter()
        .map(|(key, filter)| (key, serde_json::to_value(filter).unwrap_or(Value::Null)))
        .collect();
    for (key, after) in &draft_filters {
        match base_filters.iter().find(|(k, _)| k == key) {
            None => push_entries(&mut entries, &format!("filters/{key}"), None, Some(after)),
            Some((_, before)) => push_entries(
                &mut entries,
                &format!("filters/{key}"),
                Some(before),
                Some(after),
            ),
        }
    }
    for (key, before) in &base_filters {
        if !draft_filters.iter().any(|(k, _)| k == key) {
            push_entries(&mut entries, &format!("filters/{key}"), Some(before), None);
        }
    }

    // Card members. The shape is derived from the spec, so it is not diffed;
    // the numbers a reviewer can actually change are. A base with no card shows
    // all five as additions, which is the truth about a report saved without
    // one.
    let base_card = base.and_then(|base| base.card);
    for (path, before, after) in [
        (
            "card/window_days",
            base_card.map(|c| json!(c.window_days)),
            json!(draft.card.window_days),
        ),
        (
            "card/refresh.every_minutes",
            base_card.map(|c| json!(c.refresh.every_minutes)),
            json!(draft.card.refresh.every_minutes),
        ),
        (
            "card/refresh.reach_days",
            base_card.map(|c| json!(c.refresh.reach_days)),
            json!(draft.card.refresh.reach_days),
        ),
        (
            "card/size.span",
            base_card.map(|c| json!(c.size.span.slug())),
            json!(draft.card.size.span.slug()),
        ),
        (
            "card/size.height",
            base_card.map(|c| json!(c.size.height.slug())),
            json!(draft.card.size.height.slug()),
        ),
    ] {
        push_entries(&mut entries, path, before.as_ref(), Some(&after));
    }

    entries.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.op.cmp(&b.op)));
    entries
}

// ---------------------------------------------------------------------------
// Verification: the agent checks its own work against the real data path
// ---------------------------------------------------------------------------

/// The name of the on-demand verification tool. Stable, like
/// [`VIEW_COLUMNS_TOOL`]: it is the tool id the model calls back on.
pub const VERIFY_DRAFT_TOOL: &str = "verify_report_draft";

/// How many verification rounds one authoring call may spend repairing a
/// draft — the checks after the model's first answer do not count.
///
/// Two is deliberate. The first round repairs the ordinary mistake (a filter
/// that resolves to nothing, a chart hint with no dimension to put on the
/// axis); the second exists because a repair can introduce a new failure. A
/// third would spend the org's tokens on a model that is not converging, and
/// the honest answer then is a draft with its failures named.
pub const MAX_VERIFICATION_ROUNDS: usize = 2;

/// One check that could not be passed, as data rather than prose.
///
/// The `kind` reuses the card contract's slugs where they exist
/// (`no_rows`, `no_headers`, `no_scalar`, `window_wider_than_refresh`,
/// `refresh_slower_than_window`, `invalid_card`, …), so a reviewer and a
/// client read one vocabulary for a registry refusal and a data failure alike.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DraftFinding {
    /// A stable machine class.
    pub kind: String,
    /// The dashboard card this finding belongs to, zero-based. `None` for a
    /// report or a dashboard-wide finding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_index: Option<usize>,
    /// One sentence a reviewer can act on.
    pub message: String,
}

impl DraftFinding {
    pub fn new(kind: &str, card_index: Option<usize>, message: String) -> Self {
        Self {
            kind: kind.to_string(),
            card_index,
            message,
        }
    }
}

/// The verification port.
///
/// The loop knows only this trait, so every behaviour that matters — the
/// repair round, the cap, the finding that survives — is testable without a
/// database. The implementation that actually runs SQL lives in the HTTP
/// layer (`report_defs::ReportExecutionVerifier`) and calls
/// `run_inline_spec`, the same function `POST /api/reports/run-spec` uses.
pub trait DraftVerifier: Send + Sync {
    /// Runs one candidate through the product's execution path. An empty
    /// result means the card draws. `card_index` is the dashboard card's
    /// position, so a finding names the card it belongs to; `None` for a
    /// report.
    fn verify<'a>(
        &'a self,
        spec: &'a ReportSpec,
        card: &'a CardSpec,
        scope: core_reports::Scope,
        window: RunWindow,
        card_index: Option<usize>,
    ) -> Pin<Box<dyn Future<Output = Vec<DraftFinding>> + Send + 'a>>;
}

/// How much verification one authoring call may do. `none()` is the
/// no-verifier posture: the loop behaves exactly as it did before this lane,
/// which is what a deployment with no reporting pool (unit tests) gets.
#[derive(Clone, Copy)]
pub struct Verification<'a> {
    pub verifier: Option<&'a dyn DraftVerifier>,
    pub rounds: usize,
}

impl<'a> Verification<'a> {
    /// No verification: the loop validates the draft and hands it back.
    pub const fn none() -> Self {
        Self {
            verifier: None,
            rounds: 0,
        }
    }

    /// Verification with the shipped cap.
    pub fn new(verifier: &'a dyn DraftVerifier) -> Self {
        Self {
            verifier: Some(verifier),
            rounds: MAX_VERIFICATION_ROUNDS,
        }
    }

    /// Verification with an explicit cap, for a caller that needs a tighter
    /// budget (and for the tests that prove the cap holds).
    pub fn with_rounds(verifier: &'a dyn DraftVerifier, rounds: usize) -> Self {
        Self {
            verifier: Some(verifier),
            rounds,
        }
    }
}

/// The classes a verified draft was checked against, in the reviewer's words:
/// what "verified" means on the row.
#[must_use]
pub fn verification_checks() -> Vec<String> {
    vec![
        "the spec and card pass the same boundary the save and run routes use".to_string(),
        "a chart hint has a dimension to put on its axis".to_string(),
        "the window is no wider than one refresh reaches".to_string(),
        "a chart has rows, a table has headers, a stat has a number".to_string(),
        "no card's filters resolve to zero rows".to_string(),
    ]
}

/// The OpenAI-format tool definition for the verification call: the model may
/// run its candidate through the product's data path before it hands it back.
pub fn verify_draft_tool() -> Value {
    json!({
        "name": VERIFY_DRAFT_TOOL,
        "description": "Run a candidate report spec + card through the SAME execution path \
                        the product uses (the run-spec query, the card contract) and return \
                        typed findings. Call this before your final answer: a draft that \
                        cannot be drawn is not a draft.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "spec": {
                    "type": "object",
                    "description": "The report spec, exactly as it would appear in the answer."
                },
                "card": {
                    "type": "object",
                    "description": "The card, exactly as it would appear in the answer."
                }
            },
            "required": ["spec", "card"]
        }
    })
}

/// The window a card displays, ending now. One definition, so the validation
/// compile and the verification run cannot disagree about what "last 30 days"
/// means for a draft.
fn card_window(card: &CardSpec, now: chrono::DateTime<Utc>) -> RunWindow {
    RunWindow {
        start: now - Duration::days(i64::from(card.window_days)),
        end: now,
    }
}

/// "Card 3's chart" for a dashboard, "The chart" for a report.
fn finding_subject(card_index: Option<usize>, shape: &str) -> String {
    match card_index {
        Some(index) => format!("Card {}'s {shape} ", index + 1),
        None => format!("The {shape} "),
    }
}

/// Prefixes a registry sentence with the card it belongs to, so a dashboard
/// finding names its card the way the row's message does.
fn with_index(card_index: Option<usize>, message: String) -> String {
    match card_index {
        Some(index) => format!("Card {}: {message}", index + 1),
        None => message,
    }
}

/// Maps a contract refusal onto a typed finding, keeping the card contract's
/// failure slugs. The empty-card sentence is written here, not in the contract,
/// because it is advice to a repair: what to change to make the card draw.
#[must_use]
pub fn finding_from_reports_error(card_index: Option<usize>, error: &ReportsError) -> DraftFinding {
    match error {
        ReportsError::EmptyCard { shape, failure } => {
            let subject = finding_subject(card_index, shape.slug());
            let message = match failure {
                core_reports::CardFailure::NoRows => format!(
                    "{subject}has no rows at this window. Loosen a filter or widen the \
                     window, or make it a stat if zero is the real answer."
                ),
                core_reports::CardFailure::NoHeaders => {
                    format!("{subject}projected no columns, so it has no headers.")
                }
                core_reports::CardFailure::NoScalar { column } => format!(
                    "{subject}has no value for {column} in this window. A stat needs a \
                     number, and null is not zero."
                ),
            };
            DraftFinding::new(failure.slug(), card_index, message)
        }
        other => {
            let issue = issue_from_reports_error(other);
            DraftFinding::new(
                &issue.code,
                card_index,
                with_index(card_index, issue.message),
            )
        }
    }
}

/// A registry issue as a finding, so the loop has one shape to feed back.
fn finding_from_issue(card_index: Option<usize>, issue: &ReportAuthoringIssue) -> DraftFinding {
    DraftFinding::new(
        &issue.code,
        card_index,
        with_index(card_index, issue.message.clone()),
    )
}

/// The checks that need no data: a viz hint that contradicts the dimensions
/// the spec carries. A bar, line or pie hint with no group-by has nothing to
/// put on an axis and derives to a table — the card the author asked for is not
/// the card they would get, which is a defect in the draft, not in the data.
fn shape_findings(spec: &ReportSpec, card_index: Option<usize>) -> Vec<DraftFinding> {
    let chart_hint = matches!(
        spec.viz,
        core_reports::VizHint::Bar | core_reports::VizHint::Line | core_reports::VizHint::Pie
    );
    if chart_hint && spec.group_by.is_empty() {
        let subject = finding_subject(card_index, spec.viz.slug());
        return vec![DraftFinding::new(
            "viz_contradicts_data",
            card_index,
            format!(
                "{subject}has no group-by dimension, so it would be drawn as a table. Add \
                 a dimension, or ask for a table."
            ),
        )];
    }
    Vec::new()
}

/// Verifies one candidate card: the pure checks first, then — only when the
/// draft could be drawn at all — the real run through the port.
///
/// `card_index` is the dashboard card's position, or `None` for a report.
pub async fn verify_candidate(
    verifier: &dyn DraftVerifier,
    spec: &ReportSpec,
    card: &CardSpec,
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
    card_index: Option<usize>,
) -> Vec<DraftFinding> {
    let mut findings = shape_findings(spec, card_index);
    for issue in validate_candidate(spec, Some(card), scope, now) {
        findings.push(finding_from_issue(card_index, &issue));
    }
    if !findings.is_empty() {
        // Nothing to run: the contract has already refused this draft.
        return findings;
    }
    findings.extend(
        verifier
            .verify(spec, card, scope, card_window(card, now), card_index)
            .await,
    );
    findings
}

/// One card of a dashboard, as the verifier takes it.
pub struct DashboardCard {
    pub spec: ReportSpec,
    pub card: CardSpec,
}

/// Verifies every card of a dashboard through the SAME path a single card
/// takes, tagging each finding with the card's index.
///
/// One function over a list rather than a dashboard surface: the close-out lane
/// that renders a dashboard calls this, and a finding says "Card 3's chart has
/// no rows at this window" because the reviewer needs to know which card.
pub async fn verify_dashboard(
    verifier: &dyn DraftVerifier,
    cards: &[DashboardCard],
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
) -> Vec<DraftFinding> {
    let mut findings = Vec::new();
    for (index, card) in cards.iter().enumerate() {
        let mut card_findings =
            verify_candidate(verifier, &card.spec, &card.card, scope, now, Some(index)).await;
        // A verifier that forgets to carry the index cannot drop which card
        // failed: the dashboard finding is always tagged with its card.
        for finding in &mut card_findings {
            if finding.card_index.is_none() {
                finding.card_index = Some(index);
            }
        }
        findings.extend(card_findings);
    }
    findings
}

/// One verification round: the findings the model's answer produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct VerificationAttempt {
    /// Zero-based round. Round 0 checks the model's first answer; each later
    /// round checks a repair.
    pub round: usize,
    pub findings: Vec<DraftFinding>,
}

/// Everything the verification did, as the reviewer reads it: what was
/// checked, how many rounds it took, what the loop repaired, and what it could
/// not. Empty `findings` is the only clean answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct DraftVerification {
    /// True when a verifier ran. False means nothing was checked — the draft
    /// is not reported as verified.
    pub ran: bool,
    /// The classes that were checked, in the reviewer's words.
    pub checked: Vec<String>,
    /// Every round, in order.
    pub attempts: Vec<VerificationAttempt>,
    /// Findings an earlier round produced and a repair cleared.
    pub repaired: Vec<DraftFinding>,
    /// Findings that survive. Empty is the only clean answer.
    pub findings: Vec<DraftFinding>,
}

impl DraftVerification {
    /// True only when a verifier ran and found nothing. A deployment with no
    /// verifier is not "clean", it is unchecked — callers read `ran`.
    #[must_use]
    pub fn clean(&self) -> bool {
        self.ran && self.findings.is_empty()
    }
}

/// A finding compared across rounds by its final card index, class and
/// message body, ignoring the card number a reorder changes.
#[derive(PartialEq, Eq)]
struct FindingIdentity {
    card_index: Option<usize>,
    kind: String,
    message: String,
}

fn finding_message_core(finding: &DraftFinding) -> String {
    let Some(index) = finding.card_index else {
        return finding.message.clone();
    };
    let number = index + 1;
    for prefix in [format!("Card {number}'s "), format!("Card {number}: ")] {
        if let Some(rest) = finding.message.strip_prefix(&prefix) {
            return rest.to_string();
        }
    }
    finding.message.clone()
}

fn finding_identity(finding: &DraftFinding, final_index: Option<usize>) -> FindingIdentity {
    FindingIdentity {
        card_index: final_index,
        kind: finding.kind.clone(),
        message: finding_message_core(finding),
    }
}

/// Finds where a historical card's key sits in the final answer. A repair can
/// also replace a card's key; when the card count is unchanged and the final
/// card at that position is new, treat that position as the same card.
fn resolve_final_card_index(
    old_index: usize,
    attempt_keys: &[String],
    final_keys: &[String],
) -> Option<usize> {
    let old_key = attempt_keys.get(old_index)?;
    if let Some(new_index) = final_keys.iter().position(|key| key == old_key) {
        return Some(new_index);
    }
    if final_keys.len() == attempt_keys.len() {
        let candidate = final_keys.get(old_index)?;
        if !attempt_keys.iter().any(|key| key == candidate) {
            return Some(old_index);
        }
    }
    None
}

/// Maps a historical finding onto the same card's final index, updating the
/// "Card N" prefix when the card moved.
fn map_repaired_finding(finding: &DraftFinding, final_index: Option<usize>) -> DraftFinding {
    let Some(new_index) = final_index else {
        return finding.clone();
    };
    let mut message = finding.message.clone();
    if let Some(old_index) = finding.card_index {
        if old_index != new_index {
            let old_subject = format!("Card {}'s ", old_index + 1);
            let new_subject = format!("Card {}'s ", new_index + 1);
            if let Some(rest) = message.strip_prefix(&old_subject) {
                message = format!("{new_subject}{rest}");
            } else {
                let old_stem = format!("Card {}: ", old_index + 1);
                let new_stem = format!("Card {}: ", new_index + 1);
                if let Some(rest) = message.strip_prefix(&old_stem) {
                    message = format!("{new_stem}{rest}");
                }
            }
        }
    }
    DraftFinding {
        kind: finding.kind.clone(),
        card_index: Some(new_index),
        message,
    }
}

/// Findings an earlier round produced that the final answer no longer has,
/// matched by stable card identity rather than by position. A failure that
/// simply moved to a new index with its card is still present, not repaired.
/// A removed card has no row to show the note under, so its finding is not
/// returned.
fn repaired_findings(
    attempts: &[VerificationAttempt],
    attempt_card_keys: &[Vec<String>],
    final_card_keys: &[String],
    remaining: &[DraftFinding],
) -> Vec<DraftFinding> {
    let remaining_identities: Vec<FindingIdentity> = remaining
        .iter()
        .map(|finding| finding_identity(finding, finding.card_index))
        .collect();
    let mut cleared: Vec<DraftFinding> = Vec::new();
    let mut cleared_identities: Vec<FindingIdentity> = Vec::new();
    for (round, attempt) in attempts.iter().enumerate() {
        let keys = attempt_card_keys
            .get(round)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for finding in &attempt.findings {
            let final_index = match finding.card_index {
                None => None,
                Some(old_index) => {
                    let Some(new_index) =
                        resolve_final_card_index(old_index, keys, final_card_keys)
                    else {
                        continue;
                    };
                    Some(new_index)
                }
            };
            let identity = finding_identity(finding, final_index);
            if remaining_identities.contains(&identity) || cleared_identities.contains(&identity) {
                continue;
            }
            cleared.push(map_repaired_finding(finding, final_index));
            cleared_identities.push(identity);
        }
    }
    cleared
}

/// The repair instruction the loop sends back: a typed reason per finding, so
/// the model is told which card failed and how, not that something "was wrong".
fn repair_prompt(target: AuthoringTarget, findings: &[DraftFinding]) -> String {
    let mut prompt = match target {
        AuthoringTarget::Report => String::from(
            "The data check ran your draft through the real report path and it cannot be \
             drawn:\n",
        ),
        AuthoringTarget::Dashboard => String::from(
            "The data check ran your dashboard through the real report path and it cannot \
             be drawn:\n",
        ),
    };
    for finding in findings {
        prompt.push_str(&format!("- {}: {}\n", finding.kind, finding.message));
    }
    prompt.push_str(match target {
        AuthoringTarget::Report => {
            "\nAnswer again with a corrected JSON object of the same shape. Change only what \
             the findings name: a window the data can fill, a dimension the chart can plot, a \
             stat with one measure, or a table for what is left.\n"
        }
        AuthoringTarget::Dashboard => {
            "\nAnswer again with the full corrected dashboard JSON object of the same shape \
             (every card and the arrangement). Change only what the findings name: a window \
             the data can fill, a dimension the chart can plot, a stat with one measure, or \
             a table for what is left.\n"
        }
    });
    prompt
}

// ---------------------------------------------------------------------------
// The authoring loop
// ---------------------------------------------------------------------------

/// The result of one authoring loop, transport-agnostic so it is unit-testable
/// without HTTP or a database.
#[derive(Debug, Clone)]
pub struct ReportAuthoringOutcome {
    /// Which target this run authored.
    pub target: AuthoringTarget,
    /// The validated draft, when the answer carried a valid spec + card pair.
    pub draft: Option<ReportDraft>,
    /// The normalized dashboard draft for a dashboard target.
    pub dashboard: Option<DashboardDraft>,
    /// Typed issues; empty means the draft is present and saveable.
    pub issues: Vec<ReportAuthoringIssue>,
    pub tool_calls: Vec<AuthoringToolCall>,
    pub steps: usize,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// Set when the loop ended because of a transport failure, so a caller can
    /// report honestly instead of pretending the model answered.
    pub transport_error: Option<String>,
    /// What the data check did: the classes, every round, what a repair
    /// cleared, and what survived.
    pub verification: DraftVerification,
}

impl ReportAuthoringOutcome {
    /// A draft is clean only when it exists, no registry issue survives, the
    /// data check actually ran and left no finding, and the model actually
    /// answered. A transport failure is never clean, an unchecked draft is
    /// never clean, and neither is a draft the data check could not draw.
    pub fn valid(&self) -> bool {
        (self.draft.is_some() || self.dashboard.is_some())
            && self.issues.is_empty()
            && self.verification.ran
            && self.verification.findings.is_empty()
            && self.transport_error.is_none()
    }
}

/// Builds the initial message list: the compact system prompt plus the
/// transcript (and the caller's current draft when editing).
pub fn build_messages(transcript: &str, base: Option<&CurrentDraft>) -> Vec<LoopMessage> {
    build_messages_for(AuthoringTarget::Report, transcript, base)
}

/// Builds the initial message list for one target. A dashboard is authored
/// from the transcript only; a report may carry the caller's current draft.
pub fn build_messages_for(
    target: AuthoringTarget,
    transcript: &str,
    base: Option<&CurrentDraft>,
) -> Vec<LoopMessage> {
    let mut messages = vec![LoopMessage {
        role: "system".to_string(),
        content: authoring_system_prompt(target),
        tool_calls: None,
        tool_call_id: None,
    }];
    let mut user = String::new();
    match target {
        AuthoringTarget::Report => {
            user.push_str("Describe the report you want:\n");
            user.push_str(transcript);
            if let Some(base) = base {
                user.push_str(
                    "\n\nThe report currently looks like this — edit it, keeping what works:\n",
                );
                let mut current = json!({ "name": base.name, "spec": base.spec });
                if let Some(card) = base.card {
                    current["card"] = json!(card);
                }
                user.push_str(&current.to_string());
            }
        }
        AuthoringTarget::Dashboard => {
            user.push_str("Describe the dashboard you want:\n");
            user.push_str(transcript);
        }
    }
    messages.push(LoopMessage {
        role: "user".to_string(),
        content: user,
        tool_calls: None,
        tool_call_id: None,
    });
    messages
}

/// One authoring call's inputs: what it authors from, for whom, anchored when,
/// and how much verification it may spend.
pub struct AuthoringRun<'a> {
    pub target: AuthoringTarget,
    pub transcript: &'a str,
    pub base: Option<&'a CurrentDraft>,
    pub scope: core_reports::Scope,
    pub now: chrono::DateTime<Utc>,
    pub max_steps: usize,
    pub verification: Verification<'a>,
}

/// The bounded authoring loop: model → tool-result feedback → repeat, then the
/// final answer is parsed, validated, and — when a verifier is wired — run
/// through the product's data path with a bounded number of repair rounds.
/// Mirrors `chat_runner::run_turn`'s loop shape (same transport seam, same tool
/// protocol) without the SSE framing — lane 17's loop, with this module's
/// tools, validator and verifier.
///
/// `verification` decides whether the data check happens at all: a caller with
/// no reporting pool passes [`Verification::none`] and the loop behaves as it
/// did before this lane, which is what the unit tests that only exercise the
/// transport do.
pub async fn run_authoring_loop(
    transport: &dyn ChatModelTransport,
    model: &str,
    run: AuthoringRun<'_>,
) -> ReportAuthoringOutcome {
    let AuthoringRun {
        target,
        transcript,
        base,
        scope,
        now,
        max_steps,
        verification,
    } = run;
    let mut tools = vec![view_columns_tool()];
    if verification.verifier.is_some() {
        tools.push(verify_draft_tool());
    }
    let mut messages = build_messages_for(target, transcript, base);
    let mut steps = 0usize;
    let mut prompt_tokens = 0u32;
    let mut completion_tokens = 0u32;
    let mut tool_calls: Vec<AuthoringToolCall> = Vec::new();
    let mut transport_error: Option<String> = None;
    let mut log = DraftVerification {
        ran: verification.verifier.is_some(),
        checked: if verification.verifier.is_some() {
            verification_checks()
        } else {
            Vec::new()
        },
        ..DraftVerification::default()
    };
    let mut draft: Option<ReportDraft> = None;
    let mut dashboard: Option<DashboardDraft> = None;
    let mut issues: Vec<ReportAuthoringIssue> = Vec::new();
    let mut surviving_findings: Vec<DraftFinding> = Vec::new();
    let mut attempt_card_keys: Vec<Vec<String>> = Vec::new();
    let mut final_card_keys: Vec<String> = Vec::new();

    'repair: loop {
        let mut final_content = String::new();
        loop {
            if steps >= max_steps.max(1) {
                break;
            }
            let ask = ModelCallRequest {
                model: Some(model.to_string()),
                messages: messages.clone(),
                tools: tools.clone(),
                response_format: Some(json!({ "type": "json_object" })),
            };
            let turn = match transport.call(&ask).await {
                Ok(turn) => turn,
                Err(error) => {
                    transport_error = Some(error.to_string());
                    break;
                }
            };
            steps += 1;
            prompt_tokens += turn.prompt_tokens;
            completion_tokens += turn.completion_tokens;

            if !turn.content.is_empty() {
                final_content = turn.content.clone();
            }
            messages.push(LoopMessage {
                role: "assistant".to_string(),
                content: turn.content.clone(),
                tool_calls: if turn.tool_calls.is_empty() {
                    None
                } else {
                    Some(tool_calls_wire(&turn.tool_calls))
                },
                tool_call_id: None,
            });
            if turn.tool_calls.is_empty() {
                break;
            }
            for call in turn.tool_calls {
                let (result, outcome) = handle_tool_call(&call, verification, scope, now).await;
                tool_calls.push(AuthoringToolCall {
                    name: call.name.clone(),
                    argument: tool_argument(&call.arguments),
                    outcome: outcome.to_string(),
                });
                messages.push(LoopMessage {
                    role: "tool".to_string(),
                    content: result,
                    tool_calls: None,
                    tool_call_id: Some(call.id.clone()),
                });
            }
        }

        if target == AuthoringTarget::Dashboard {
            let parsed = if final_content.is_empty() {
                ParsedDashboardDraft {
                    dashboard: None,
                    issues: vec![ReportAuthoringIssue::new(
                        "no_answer",
                        None,
                        "the model produced no final answer".to_string(),
                    )],
                    card_keys: Vec::new(),
                }
            } else {
                parse_dashboard_output(&final_content, scope, now)
            };
            let Some(candidate) = parsed.dashboard else {
                // A repair that did not yield a usable answer cannot clear the
                // findings the previous verified attempt left behind.
                log.findings = surviving_findings.clone();
                issues = parsed.issues;
                break;
            };
            let card_keys = parsed.card_keys;
            final_card_keys = card_keys.clone();
            let Some(verifier) = verification.verifier else {
                issues = parsed.issues;
                dashboard = Some(candidate);
                break;
            };
            let cards: Vec<DashboardCard> = candidate
                .cards
                .iter()
                .map(|card| DashboardCard {
                    spec: card.spec.clone(),
                    card: card.card,
                })
                .collect();
            let findings = verify_dashboard(verifier, &cards, scope, now).await;
            log.attempts.push(VerificationAttempt {
                round: log.attempts.len(),
                findings: findings.clone(),
            });
            attempt_card_keys.push(card_keys);
            surviving_findings = findings.clone();
            if findings.is_empty() && parsed.issues.is_empty() {
                dashboard = Some(candidate);
                break;
            }
            let mut reasons: Vec<DraftFinding> = findings.clone();
            for issue in &parsed.issues {
                let finding =
                    DraftFinding::new(&issue.code, issue.card_index, issue.message.clone());
                if !reasons.contains(&finding) {
                    reasons.push(finding);
                }
            }
            // The first check is not a repair round: the cap counts the repairs
            // after it. A transport that has already failed or an exhausted
            // step budget gets no further call.
            if log.attempts.len() > verification.rounds
                || transport_error.is_some()
                || steps >= max_steps.max(1)
            {
                log.findings = findings.clone();
                issues = merge_dashboard_issues(parsed.issues, &findings);
                dashboard = Some(candidate);
                break;
            }
            messages.push(LoopMessage {
                role: "user".to_string(),
                content: repair_prompt(target, &reasons),
                tool_calls: None,
                tool_call_id: None,
            });
            continue 'repair;
        }

        let parsed = if final_content.is_empty() {
            ParsedReportDraft {
                draft: None,
                issues: vec![ReportAuthoringIssue::new(
                    "no_answer",
                    None,
                    "the model produced no final answer".to_string(),
                )],
            }
        } else {
            parse_report_output(&final_content, scope, now)
        };

        let Some(candidate) = parsed.draft else {
            // The registry refused the answer: a repair prompt cannot help a
            // draft that never parsed, and the issues already say why. A
            // failed repair must not mark the previous verified findings as
            // repaired.
            log.findings = surviving_findings.clone();
            issues = parsed.issues;
            break;
        };
        let Some(verifier) = verification.verifier else {
            draft = Some(candidate);
            break;
        };

        let findings =
            verify_candidate(verifier, &candidate.spec, &candidate.card, scope, now, None).await;
        log.attempts.push(VerificationAttempt {
            round: log.attempts.len(),
            findings: findings.clone(),
        });
        surviving_findings = findings.clone();
        if findings.is_empty() {
            draft = Some(candidate);
            break;
        }
        // The first check is not a repair round: the cap counts the repairs
        // after it. A transport that has already failed or an exhausted step
        // budget gets no further call.
        if log.attempts.len() > verification.rounds
            || transport_error.is_some()
            || steps >= max_steps.max(1)
        {
            log.findings = findings.clone();
            issues = findings.iter().map(finding_as_issue).collect();
            draft = Some(candidate);
            break;
        }
        messages.push(LoopMessage {
            role: "user".to_string(),
            content: repair_prompt(target, &findings),
            tool_calls: None,
            tool_call_id: None,
        });
        continue 'repair;
    }

    if let Some(error) = &transport_error {
        // A failed call is never a clean draft, even when an earlier turn left
        // an answer behind: the reviewer is told the transport failed.
        issues.push(ReportAuthoringIssue::new(
            "transport_failed",
            None,
            format!("the model transport failed: {error}"),
        ));
    }

    log.repaired = repaired_findings(
        &log.attempts,
        &attempt_card_keys,
        &final_card_keys,
        &log.findings,
    );
    ReportAuthoringOutcome {
        target,
        draft,
        dashboard,
        issues,
        tool_calls,
        steps,
        prompt_tokens,
        completion_tokens,
        transport_error,
        verification: log,
    }
}

/// The tool call's own argument, for the ledger: the view a column fetch asked
/// for, or the view of the spec a verification asked about.
fn tool_argument(arguments: &Value) -> String {
    arguments
        .get("view")
        .and_then(Value::as_str)
        .or_else(|| {
            arguments
                .get("spec")
                .and_then(|spec| spec.get("view"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_string()
}

/// A surviving finding as a registry-shaped issue, so a client that reads only
/// `issues` still tells the reviewer the draft is not clean.
fn finding_as_issue(finding: &DraftFinding) -> ReportAuthoringIssue {
    ReportAuthoringIssue {
        code: finding.kind.clone(),
        path: finding.card_index.map(|index| format!("cards[{index}]")),
        card_index: finding.card_index,
        message: finding.message.clone(),
    }
}

/// Merges parsed issues with surviving findings as issues, deduped by
/// `(code, card_index, message)` so a card validation issue is printed once.
fn merge_dashboard_issues(
    parsed: Vec<ReportAuthoringIssue>,
    findings: &[DraftFinding],
) -> Vec<ReportAuthoringIssue> {
    let mut issues = parsed;
    for finding in findings {
        let issue = finding_as_issue(finding);
        let duplicate = issues.iter().any(|existing| {
            existing.code == issue.code
                && existing.card_index == issue.card_index
                && existing.message == issue.message
        });
        if !duplicate {
            issues.push(issue);
        }
    }
    issues
}

/// Dispatches one tool call. The column fetch and the verification are the two
/// tools this loop answers; anything else is answered typed (the model cannot
/// invent a tool that does work).
async fn handle_tool_call(
    call: &ToolCallReq,
    verification: Verification<'_>,
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
) -> (String, &'static str) {
    if call.name == VIEW_COLUMNS_TOOL {
        let result = run_view_columns_tool(&call.arguments);
        let outcome = if result.contains("\"found\":true") {
            "ok"
        } else {
            "not_found"
        };
        return (result, outcome);
    }
    if call.name == VERIFY_DRAFT_TOOL {
        let Some(verifier) = verification.verifier else {
            return (
                json!({
                    "checked": false,
                    "reason": "no verifier is wired on this deployment; answer without it"
                })
                .to_string(),
                "unavailable",
            );
        };
        let spec = call
            .arguments
            .get("spec")
            .and_then(|value| serde_json::from_value::<ReportSpec>(value.clone()).ok());
        let card = call
            .arguments
            .get("card")
            .and_then(|value| serde_json::from_value::<CardSpec>(value.clone()).ok());
        let (Some(spec), Some(card)) = (spec, card) else {
            return (
                json!({
                    "checked": false,
                    "error": "spec and card are both required, as JSON objects in this schema"
                })
                .to_string(),
                "rejected",
            );
        };
        let findings = verify_candidate(verifier, &spec, &card, scope, now, None).await;
        let clean = findings.is_empty();
        let body = json!({ "checked": true, "clean": clean, "findings": findings });
        return (body.to_string(), if clean { "clean" } else { "findings" });
    }
    (
        json!({ "error": format!("unknown tool {:?}", call.name) }).to_string(),
        "rejected",
    )
}

// ---------------------------------------------------------------------------
// Measurement
// ---------------------------------------------------------------------------

/// One candidate model answer in the measurement corpus.
#[derive(Debug, Clone)]
pub struct AuthoringSample {
    pub name: String,
    pub candidate: String,
}

/// The measured rates. `valid_json_rate` is the share of candidates from which a
/// JSON object was extracted; `boundary_rejection_rate` is the share of those
/// the REAL registry refused. Both are computed against the live catalog and
/// compile path by [`parse_report_output`].
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AuthoringMeasurement {
    pub total: usize,
    pub json_extracted: usize,
    pub boundary_valid: usize,
    pub boundary_rejected: usize,
    pub valid_json_rate: f64,
    pub boundary_rejection_rate: f64,
    /// Rejections per typed issue code, so a failure rate per class is readable
    /// instead of one aggregate the corpus cannot explain.
    pub issue_classes: BTreeMap<String, usize>,
}

/// Runs a corpus through the real parse+validate path and reports the rates.
/// Pure — no model, no I/O — so it is deterministic evidence, not a hope.
pub fn measure_corpus(
    samples: &[AuthoringSample],
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
) -> AuthoringMeasurement {
    let total = samples.len();
    let mut json_extracted = 0usize;
    let mut boundary_valid = 0usize;
    let mut issue_classes: BTreeMap<String, usize> = BTreeMap::new();
    for sample in samples {
        let parsed = parse_report_output(&sample.candidate, scope, now);
        for issue in &parsed.issues {
            *issue_classes.entry(issue.code.clone()).or_default() += 1;
        }
        // A candidate that never reached the boundary (not JSON, no spec/card)
        // is not "extracted"; the codes below are the ones that mean the model
        // produced a draft-shaped answer.
        let reached_boundary = !matches!(
            parsed.issues.first().map(|i| i.code.as_str()),
            Some("not_json") | Some("no_draft")
        );
        if reached_boundary {
            json_extracted += 1;
            if parsed.issues.is_empty() {
                boundary_valid += 1;
            }
        }
    }
    let boundary_rejected = json_extracted - boundary_valid;
    let rate = |n: usize| {
        if total == 0 {
            0.0
        } else {
            n as f64 / total as f64
        }
    };
    AuthoringMeasurement {
        total,
        json_extracted,
        boundary_valid,
        boundary_rejected,
        valid_json_rate: rate(json_extracted),
        boundary_rejection_rate: rate(boundary_rejected),
        issue_classes,
    }
}

/// The measured rates for the dashboard corpus. Counts the JSON extraction
/// step, the real dashboard boundary, each refusal class, and how many cards a
/// parsed dashboard carried.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DashboardCorpusMeasurement {
    pub total: usize,
    pub json_extracted: usize,
    pub boundary_valid: usize,
    pub boundary_rejected: usize,
    pub valid_json_rate: f64,
    pub boundary_rejection_rate: f64,
    pub issue_classes: BTreeMap<String, usize>,
    pub card_counts: BTreeMap<usize, usize>,
}

/// Runs a dashboard corpus through the real parse+validate+normalize path.
/// Pure — no model, no I/O.
pub fn measure_dashboard_corpus(
    samples: &[AuthoringSample],
    scope: core_reports::Scope,
    now: chrono::DateTime<Utc>,
) -> DashboardCorpusMeasurement {
    let total = samples.len();
    let mut json_extracted = 0usize;
    let mut boundary_valid = 0usize;
    let mut issue_classes: BTreeMap<String, usize> = BTreeMap::new();
    let mut card_counts: BTreeMap<usize, usize> = BTreeMap::new();
    for sample in samples {
        let parsed = parse_dashboard_output(&sample.candidate, scope, now);
        for issue in &parsed.issues {
            *issue_classes.entry(issue.code.clone()).or_default() += 1;
        }
        let not_json = parsed
            .issues
            .first()
            .is_some_and(|issue| issue.code == "not_json");
        if !not_json {
            json_extracted += 1;
            if parsed.issues.is_empty() && parsed.dashboard.is_some() {
                boundary_valid += 1;
            }
        }
        if let Some(dashboard) = parsed.dashboard {
            *card_counts.entry(dashboard.cards.len()).or_default() += 1;
        }
    }
    let boundary_rejected = json_extracted - boundary_valid;
    let rate = |n: usize| {
        if total == 0 {
            0.0
        } else {
            n as f64 / total as f64
        }
    };
    DashboardCorpusMeasurement {
        total,
        json_extracted,
        boundary_valid,
        boundary_rejected,
        valid_json_rate: rate(json_extracted),
        boundary_rejection_rate: rate(boundary_rejected),
        issue_classes,
        card_counts,
    }
}

/// The verification rates a set of loop outcomes can prove. Deterministic: it
/// counts what the loop recorded, so it is evidence about the loop and the
/// boundary, not about a live model's intent.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct VerificationMeasurement {
    /// Drafts that reached a verification round.
    pub drafts: usize,
    /// Drafts whose first check found something.
    pub failed: usize,
    pub failure_rate: f64,
    /// Failed drafts per finding kind, across every round.
    pub by_class: BTreeMap<String, usize>,
    /// Drafts a repair round made clean.
    pub repaired: usize,
    pub repair_rate: f64,
    /// How many verification rounds each repaired draft needed.
    pub rounds_to_repair: Vec<usize>,
    /// Drafts handed back with a finding still attached.
    pub unrepairable: usize,
}

/// Counts those rates from loop outcomes.
#[must_use]
pub fn measure_verification(outcomes: &[ReportAuthoringOutcome]) -> VerificationMeasurement {
    let mut measure = VerificationMeasurement::default();
    let mut repaired_rounds = Vec::new();
    for outcome in outcomes {
        let verification = &outcome.verification;
        if verification.attempts.is_empty() {
            continue;
        }
        measure.drafts += 1;
        for attempt in &verification.attempts {
            for finding in &attempt.findings {
                *measure.by_class.entry(finding.kind.clone()).or_default() += 1;
            }
        }
        let first = &verification.attempts[0].findings;
        if !first.is_empty() {
            measure.failed += 1;
        }
        if !verification.repaired.is_empty() && verification.findings.is_empty() {
            measure.repaired += 1;
            repaired_rounds.push(verification.attempts.len());
        }
        if !verification.findings.is_empty() {
            measure.unrepairable += 1;
        }
    }
    let rate = |n: usize| {
        if measure.drafts == 0 {
            0.0
        } else {
            n as f64 / measure.drafts as f64
        }
    };
    measure.failure_rate = rate(measure.failed);
    measure.repair_rate = rate(measure.repaired);
    measure.rounds_to_repair = repaired_rounds;
    measure
}

/// The prompt-footprint measurement that motivates on-demand columns. Returns
/// `(prompt_chars, column_inventory_chars, view_count)`:
///
/// - `prompt_chars` is what this lane sends — it does not change when a column
///   is added to a view.
/// - `column_inventory_chars` is what inlining every view's projected and
///   filterable columns would ADD to that prompt. That number grows with the
///   registry; the prompt does not. The honest comparison is
///   `prompt_chars + column_inventory_chars` against `prompt_chars`, not
///   "the catalogue is smaller than the columns", which at a small catalogue
///   it is not (the rules prose dominates).
pub fn measure_prompt_footprint() -> (usize, usize, usize) {
    prompt_footprint(&report_authoring_system_prompt())
}

/// The dashboard prompt's footprint, measured the same way as the report
/// prompt so the extra multi-card instructions are visible as a number.
pub fn measure_dashboard_prompt_footprint() -> (usize, usize, usize) {
    prompt_footprint(&dashboard_authoring_system_prompt())
}

fn prompt_footprint(prompt: &str) -> (usize, usize, usize) {
    let compact = prompt.len();
    let mut inline = String::new();
    let mut views = 0usize;
    for view in authorable_views() {
        views += 1;
        inline.push_str(view.slug());
        inline.push_str(view_blurb(view));
        for column in view.columns() {
            inline.push_str(column.name);
            inline.push_str(value_type_slug(column.value_type));
        }
        inline.push_str(&view.filterable().join(","));
    }
    (compact, inline.len(), views)
}

// ---------------------------------------------------------------------------
// The HTTP endpoint
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, ToSchema)]
pub struct AuthorReportRequest {
    /// The AI surface the call is admitted on (e.g. `general_chat`). The org
    /// grants it like any other; there is no report-specific surface and no new
    /// admission path. Trimmed and required.
    #[schema(
        min_length = 1,
        pattern = "[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]"
    )]
    pub surface_key: String,
    /// The transcript to author from. TEXT ONLY: speech is turned into text in
    /// the browser, and this endpoint has no audio member to send one through.
    #[schema(
        min_length = 1,
        pattern = "^[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000](?:[\\s\\S]{0,7998}[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000])?[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*$"
    )]
    pub transcript: String,
    /// What to author: `report` (the default, one spec + card) or `dashboard`
    /// (a multi-card draft from the transcript only).
    #[serde(default)]
    pub target: AuthoringTarget,
    /// The spec of the report being edited. Validated first, so the returned
    /// diff is against a spec the reviewer could have saved.
    #[serde(default)]
    pub spec: Option<ReportSpec>,
    /// The card of the report being edited, when the definition has one. A
    /// definition may store a card (migration 0180) and may legitimately have
    /// none, so this is optional: without it the diff shows the card members
    /// as additions rather than pretending a card was already there.
    #[serde(default)]
    pub card: Option<CardSpec>,
    /// The current definition's name, when editing. Advisory: it seeds the diff
    /// so a rename is visible, and the model may propose its own.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub max_steps: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthorReportCatalogue {
    /// How many views the prompt catalogued. A draft is validated against the
    /// same registry, so this is also how much of the registry it could name.
    pub views: usize,
    /// How many card shapes the prompt described.
    pub shapes: usize,
    /// How many card rules the prompt carried.
    pub rules: usize,
    /// The size of the system prompt in characters — the honest measure of what
    /// the model was told, and the number the on-demand-columns posture keeps
    /// small as columns grow.
    pub prompt_chars: usize,
    /// The dashboard card cap, when this request target is a dashboard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cards: Option<usize>,
    /// The authoring step cap that applied to this request.
    pub max_steps: usize,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthorReportResponse {
    /// True only when `draft` or `dashboard` is present, `issues` is empty,
    /// `verification.ran` is true with no findings, and no transport error
    /// occurred. An unchecked draft is never valid.
    pub valid: bool,
    /// Always false — this endpoint never writes.
    pub saved: bool,
    /// The validated draft, when the model produced one. Always absent for a
    /// dashboard target, which answers in `dashboard`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<ReportDraft>,
    /// The normalized multi-card draft, when the target was `dashboard`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dashboard: Option<DashboardDraft>,
    /// Typed validation issues; empty means `draft`/`dashboard` is present and
    /// saveable.
    pub issues: Vec<ReportAuthoringIssue>,
    /// The changes the draft makes against the caller's current draft (or an
    /// empty base when generating fresh).
    pub diff: Vec<ReportDiffEntry>,
    pub tool_calls: Vec<AuthoringToolCall>,
    pub usage: AuthorUsage,
    pub model_info: AuthorModelInfo,
    /// The catalogue the draft was validated against.
    pub catalogue: AuthorReportCatalogue,
    /// What the data check did: the classes it checked, every round, what a
    /// repair cleared, and the findings that survive. A draft with findings is
    /// handed back with them named, never presented as clean.
    pub verification: DraftVerification,
    /// Set when the model transport failed; the caller reports this honestly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Checks the view gate for every card of a dashboard draft, so a forbidden
/// card is refused before any part of the draft is returned.
pub(crate) fn require_dashboard_view_gates(
    principal: &core_domain::entities::Principal,
    dashboard: &DashboardDraft,
) -> ApiResult<()> {
    for card in &dashboard.cards {
        crate::routes::report_defs::require_view_gate(principal, card.spec.view)?;
    }
    Ok(())
}

/// The report-definitions slice of the authoring surface, built per generation
/// so both mounts (`/api/v1` canonical + `/api` legacy alias) register the route
/// through one merge line in `routes::mod`.
pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    Router::new().route(&format!("{}/reports/author", gen.base()), post(author))
}

/// POST /api/reports/author — author a report or dashboard draft from a
/// transcript. `target` defaults to `report`; a `dashboard` request is
/// transcript-only (a spec or card with it is a typed 422). Issues and
/// verification findings from a dashboard carry `card_index` when they belong
/// to one card; dashboard-wide issues (for example `no_cards`) may omit it. A
/// draft is `valid` only after the data check ran and left nothing failing.
///
/// Reporting-create gated: the permission the save route needs is the
/// permission a draft needs, so a viewer can never be handed a proposal they
/// cannot accept. NOT a write: it returns a draft, its issues, a read-back and
/// the diff, and persists nothing. The completion rides the shared AI admission
/// path with the completion + tool-calling edges.
#[utoipa::path(
    operation_id = "report_author",
    post,
    path = "/api/reports/author",
    tag = "reports",
    security(("bearer" = [])),
    request_body = AuthorReportRequest,
    responses(
        (status = 200, body = AuthorReportResponse),
        (status = 422, description = "the request or the base draft did not validate (including a spec/card sent with target dashboard)"),
        (status = 403, description = "AI admission refused (typed reason in the envelope) or a card's view gate is forbidden")
    )
)]
pub async fn author(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<AuthorReportRequest>,
) -> ApiResult<Json<AuthorReportResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(
        &authed.principal,
        Permission::Matrix {
            module: Module::Reporting,
            action: Action::Create,
        },
    )?;
    // The verification step runs the draft through the product's own report
    // query, so authoring needs the read half too. Without this a principal
    // holding create but not view could learn whether a card returns rows by
    // asking the verifier — a read of data the run path refuses them.
    require_permission(
        &authed.principal,
        Permission::Matrix {
            module: Module::Reporting,
            action: Action::View,
        },
    )?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;

    let surface_key = req.surface_key.trim().to_string();
    if surface_key.is_empty() {
        return Err(ApiError::Validation("surface_key is required".into()));
    }
    let transcript = req.transcript.trim().to_string();
    if transcript.is_empty() {
        return Err(ApiError::Validation("transcript is required".into()));
    }
    if transcript.chars().count() > MAX_TRANSCRIPT_CHARS {
        return Err(ApiError::Validation(format!(
            "transcript must be at most {MAX_TRANSCRIPT_CHARS} characters"
        )));
    }
    let target = req.target;
    if target == AuthoringTarget::Dashboard && (req.spec.is_some() || req.card.is_some()) {
        return Err(ApiError::Validation(
            "dashboard drafts build from the transcript only; send no spec or card".into(),
        ));
    }

    // The compile check runs with the caller's own scope, so a draft that would
    // be narrowed differently for this user is checked as this user.
    let scope = if authed.principal.is_owner_or_admin() {
        core_reports::Scope::OrgWide
    } else {
        core_reports::Scope::Self_(user_id)
    };
    let now = Utc::now();

    // A base draft must itself be saveable, so the diff is meaningful. A report
    // definition may store a card and may not, so the card half is optional:
    // half a card with no spec is not a report and is refused as a caller bug.
    // A dashboard is authored from the transcript only and has no edit base.
    let base = if target == AuthoringTarget::Dashboard {
        None
    } else {
        match (req.spec.clone(), req.card) {
            (Some(spec), card) => {
                let issues = validate_candidate(&spec, card.as_ref(), scope, now);
                if !issues.is_empty() {
                    return Err(ApiError::Validation(format!(
                        "the current draft does not validate: {}",
                        issues
                            .iter()
                            .map(|i| i.message.clone())
                            .collect::<Vec<_>>()
                            .join("; ")
                    )));
                }
                Some(CurrentDraft {
                    name: req.name.clone(),
                    spec,
                    card,
                })
            }
            (None, Some(_)) => {
                return Err(ApiError::Validation(
                    "a card without a spec is not a report; send the spec too".into(),
                ))
            }
            (None, None) => None,
        }
    };
    if let Some(base) = base.as_ref() {
        crate::routes::report_defs::require_view_gate(&authed.principal, base.spec.view)?;
    }

    // --- admission, on the existing path -----------------------------------
    let mut tx = org_bound_tx(&state, org_id, user_id).await?;
    let call = authorize_surface_call(
        &state,
        &mut tx,
        AiAdmissionAsk {
            org_id,
            user_id,
            surface_key: &surface_key,
            provider_ask: req.provider.as_deref(),
            model_ask: req.model.as_deref(),
            required_capabilities: &[AiEdge::Completion, AiEdge::ToolCall],
            internal_core_call: false,
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;

    // --- the loop, on the shared transport seam ----------------------------
    let transport = chat_runner::resolve_transport(org_id, &call);
    let step_cap = match target {
        AuthoringTarget::Report => MAX_AUTHORING_STEPS,
        AuthoringTarget::Dashboard => MAX_DASHBOARD_AUTHORING_STEPS,
    };
    let max_steps = req
        .max_steps
        .map(|n| n as usize)
        .unwrap_or(step_cap)
        .min(step_cap)
        .max(1);
    // The verifier is the production port: it runs a candidate through
    // `report_defs::run_inline_spec`, the function `POST /api/reports/run-spec`
    // runs, on this request's reporting pool.
    let verifier = crate::routes::report_defs::ReportExecutionVerifier {
        pool: state.reporting.clone(),
        org_id,
        principal: authed.principal.clone(),
    };
    let outcome = run_authoring_loop(
        transport.as_ref(),
        &call.model,
        AuthoringRun {
            target,
            transcript: &transcript,
            base: base.as_ref(),
            scope,
            now,
            max_steps,
            verification: Verification::new(&verifier),
        },
    )
    .await;

    // Usage ledger (caps bind across calls, exactly as the chat runner's do).
    record_authoring_usage(&state, &call, org_id, user_id, &outcome).await;

    if let Some(draft) = outcome.draft.as_ref() {
        crate::routes::report_defs::require_view_gate(&authed.principal, draft.spec.view)?;
    }
    // Every card's view gate is checked before any dashboard draft is handed
    // back, so one forbidden card cannot leak its shape or data through a
    // permitted neighbour.
    if let Some(dashboard) = outcome.dashboard.as_ref() {
        require_dashboard_view_gates(&authed.principal, dashboard)?;
    }

    let diff = match &outcome.draft {
        Some(draft) => diff_drafts(base.as_ref(), draft),
        None => Vec::new(),
    };
    let response = AuthorReportResponse {
        valid: outcome.valid(),
        saved: false,
        draft: outcome.draft.clone(),
        dashboard: outcome.dashboard.clone(),
        issues: outcome.issues.clone(),
        diff,
        tool_calls: outcome.tool_calls.clone(),
        usage: AuthorUsage {
            prompt_tokens: outcome.prompt_tokens,
            completion_tokens: outcome.completion_tokens,
            steps: outcome.steps,
        },
        model_info: AuthorModelInfo {
            provider: call.provider.clone(),
            model: call.model.clone(),
            resolution: call.resolution.to_string(),
        },
        catalogue: AuthorReportCatalogue {
            views: authorable_views().count(),
            shapes: core_reports::shape_catalogue().len(),
            rules: core_reports::rules().len(),
            prompt_chars: authoring_system_prompt(target).len(),
            max_cards: match target {
                AuthoringTarget::Report => None,
                AuthoringTarget::Dashboard => Some(MAX_DASHBOARD_CARDS),
            },
            max_steps,
        },
        verification: outcome.verification.clone(),
        error: outcome.transport_error.clone(),
    };
    Ok(Json(response))
}

/// Writes the usage ledger + a provenance audit row for the authoring call.
/// Best-effort: a failure to record never fails the response (the draft is
/// already produced), and the admission hard cap remains the primary gate.
async fn record_authoring_usage(
    state: &AppState,
    call: &crate::routes::ai_policy::AuthorizedAiCall,
    org_id: Uuid,
    user_id: Uuid,
    outcome: &ReportAuthoringOutcome,
) {
    let mut tx = match state.pool.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            tracing::warn!(%error, "report authoring usage ledger begin failed");
            return;
        }
    };
    if core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .is_err()
    {
        return;
    }
    let _ = record_usage(
        &mut tx,
        &AiUsageNew {
            id: Uuid::now_v7(),
            org_id,
            user_id,
            surface: call.surface_key.clone(),
            provider: call.provider.clone(),
            model: call.model.clone(),
            prompt_tokens: outcome.prompt_tokens as i32,
            completion_tokens: outcome.completion_tokens as i32,
            cost_weight: call.cost_weight,
            request_id: Some(format!("report_author:{}", Uuid::now_v7())),
        },
    )
    .await;
    let _ = core_db::audit::insert(
        &mut *tx,
        &AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor: Actor::Agent(format!("report_authoring/user:{user_id}")),
            action: "ai.report_author".into(),
            entity_type: Some("report_definition".into()),
            entity_id: None,
            detail: json!({
                "surface": call.surface_key,
                "provider": call.provider,
                "model": call.model,
                "target": outcome.target.slug(),
                "cards": outcome
                    .dashboard
                    .as_ref()
                    .map(|dashboard| dashboard.cards.len())
                    .unwrap_or(0),
                "steps": outcome.steps,
                "valid": outcome.valid(),
                "verification_ran": outcome.verification.ran,
                "verification_rounds": outcome.verification.attempts.len(),
                "verification_findings": outcome.verification.findings.len(),
                "verification_classes": outcome
                    .verification
                    .attempts
                    .iter()
                    .flat_map(|attempt| attempt.findings.iter())
                    .map(|finding| finding.kind.clone())
                    .collect::<Vec<_>>(),
                "finding_cards": outcome
                    .verification
                    .attempts
                    .iter()
                    .flat_map(|attempt| attempt.findings.iter())
                    .filter(|finding| finding.card_index.is_some())
                    .map(|finding| json!({
                        "card_index": finding.card_index,
                        "kind": finding.kind,
                    }))
                    .collect::<Vec<_>>(),
            }),
            ip: None,
            occurred_at: chrono::Utc::now(),
        },
    )
    .await;
    let _ = tx.commit().await;
}

#[cfg(test)]
mod tests;
