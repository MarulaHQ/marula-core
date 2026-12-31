// Pure model helpers for the BI export connector settings page (issue 424).
//
// Purpose: local request/response types for the connector routes, config form
// helpers, and the copyable BI connection recipes. No React and no fetching
// here, so the rules can be tested under `lib/*.test.ts`.
//
// Non-purpose: no credential material is stored or derived beyond the one-time
// raw key stripped out by `withoutRawKey`.

export type BiTargetKind =
  | "metabase"
  | "superset"
  | "power_bi"
  | "generic_http"
  | "generic_csv";

export interface BiConnectionView {
  id: string;
  label: string;
  target_kind: BiTargetKind;
  config: Record<string, unknown>;
  enabled: boolean;
  credential_key_id: string | null;
  credential_prefix: string | null;
  credential_scopes: string[];
  credential_active: boolean;
  created_by: string | null;
  created_at: string;
  updated_at: string;
  last_tested_at: string | null;
  last_test_ok: boolean | null;
  last_test_detail: unknown;
}

export interface BiConnectionList {
  connections: BiConnectionView[];
}

export interface BiConnectionIssued extends BiConnectionView {
  /** Raw bearer material, returned once at create/rotation and never stored. */
  raw_key: string;
}

export interface BiTestCheck {
  name: string;
  passed: boolean;
  detail: string | null;
}

export interface BiTestResult {
  ok: boolean;
  checks: BiTestCheck[];
  tested_at: string;
}

export interface DatasetTimeAnchor {
  column: string;
  value_type: string;
}

export interface DatasetColumn {
  name: string;
  value_type: string;
  filterable: boolean;
  additive: boolean;
  description: string;
}

export interface DatasetMeasure {
  name: string;
  label: string;
  aggregate: string;
  column?: string;
  description: string;
  unit?: string;
}

export interface MetricDefinition {
  key: string;
  title: string;
  definition: string;
  formula: string;
  currency?: string;
  time_bucket?: string;
  source_views: string[];
}

export interface DatasetDefinition {
  view: string;
  slug: string;
  qualified_name: string;
  description: string;
  grain: string;
  primary_key: string[];
  time_anchor: DatasetTimeAnchor | null;
  columns: DatasetColumn[];
  filterable: string[];
  measures: DatasetMeasure[];
  metric_refs: string[];
  coverage: string;
  gate: string;
  permissions: string[];
  authorable: boolean;
  example_sql: string;
}

export interface DatasetManifest {
  manifest_version: string;
  datasets: DatasetDefinition[];
  metric_definitions: MetricDefinition[];
}

export const TARGET_KINDS: ReadonlyArray<{ value: BiTargetKind; label: string }> = [
  { value: "metabase", label: "Metabase" },
  { value: "superset", label: "Superset" },
  { value: "power_bi", label: "Power BI" },
  { value: "generic_http", label: "Generic HTTP" },
  { value: "generic_csv", label: "Generic CSV" },
];

export function targetKindLabel(kind: string): string {
  return TARGET_KINDS.find((candidate) => candidate.value === kind)?.label ?? kind;
}

export const CONFIG_FIELD_KEYS = [
  "base_url",
  "workspace",
  "project",
  "sync_mode",
  "notes",
] as const;

export type ConfigFieldKey = (typeof CONFIG_FIELD_KEYS)[number];

export interface ConfigFieldMeta {
  key: ConfigFieldKey;
  label: string;
  placeholder: string;
  hint?: string;
  multiline?: boolean;
}

export const CONFIG_FIELDS: ReadonlyArray<ConfigFieldMeta> = [
  {
    key: "base_url",
    label: "Base URL",
    placeholder: "https://bi.example.com",
    hint: "Optional. Must start with http:// or https://.",
  },
  { key: "workspace", label: "Workspace", placeholder: "e.g. Operations" },
  { key: "project", label: "Project", placeholder: "e.g. Marula reporting" },
  { key: "sync_mode", label: "Sync mode", placeholder: "e.g. pull" },
  {
    key: "notes",
    label: "Notes",
    placeholder: "Anything the next admin should know",
    multiline: true,
  },
];

export const CONFIG_FIELD_LABELS: Record<ConfigFieldKey, string> = {
  base_url: "Base URL",
  workspace: "Workspace",
  project: "Project",
  sync_mode: "Sync mode",
  notes: "Notes",
};

export interface ConfigDraft {
  label: string;
  base_url: string;
  workspace: string;
  project: string;
  sync_mode: string;
  notes: string;
}

export const EMPTY_CONFIG_DRAFT: ConfigDraft = {
  label: "",
  base_url: "",
  workspace: "",
  project: "",
  sync_mode: "",
  notes: "",
};

export function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function textValue(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** Build an edit/create draft from a stored connection's non-secret config. */
export function draftFromConfig(label: string, config: unknown): ConfigDraft {
  const source = isRecord(config) ? config : {};
  return {
    label,
    base_url: textValue(source.base_url),
    workspace: textValue(source.workspace),
    project: textValue(source.project),
    sync_mode: textValue(source.sync_mode),
    notes: textValue(source.notes),
  };
}

/** Trim the draft into the backend's allowed non-secret config object. */
export function buildConfig(draft: ConfigDraft): Record<string, string> {
  const config: Record<string, string> = {};
  for (const key of CONFIG_FIELD_KEYS) {
    const value = draft[key].trim();
    if (value !== "") config[key] = value;
  }
  return config;
}

/** Counts Unicode scalar values (code points), matching Rust's `chars().count()`. */
export function codePointLength(value: string): number {
  return Array.from(value).length;
}

/** Mirrors the server's label and config validation before a round trip. */
export function validateConfigDraft(draft: ConfigDraft): string | null {
  const label = draft.label.trim();
  if (codePointLength(label) === 0 || codePointLength(label) > 120) {
    return "Label must be 1–120 characters.";
  }
  for (const key of CONFIG_FIELD_KEYS) {
    if (codePointLength(draft[key].trim()) > 500) {
      return `${CONFIG_FIELD_LABELS[key]} must be 500 characters or fewer.`;
    }
  }
  const baseUrl = draft.base_url.trim();
  if (baseUrl !== "" && !/^https?:\/\//.test(baseUrl)) {
    return "Base URL must start with http:// or https://.";
  }
  return null;
}

export function draftsEqual(a: ConfigDraft, b: ConfigDraft): boolean {
  return (
    a.label === b.label &&
    a.base_url === b.base_url &&
    a.workspace === b.workspace &&
    a.project === b.project &&
    a.sync_mode === b.sync_mode &&
    a.notes === b.notes
  );
}

/** Drop the one-time raw key before a connection enters list state. */
export function withoutRawKey(issued: BiConnectionIssued): BiConnectionView {
  const { raw_key: rawKey, ...connection } = issued;
  void rawKey;
  return connection;
}

/** Read the stored `last_test_detail` or a test response's checks defensively. */
export function parseTestChecks(value: unknown): BiTestCheck[] {
  if (!Array.isArray(value)) return [];
  const checks: BiTestCheck[] = [];
  for (const item of value) {
    if (!isRecord(item)) continue;
    const name = item.name;
    const passed = item.passed;
    if (typeof name !== "string" || typeof passed !== "boolean") continue;
    checks.push({
      name,
      passed,
      detail: typeof item.detail === "string" ? item.detail : null,
    });
  }
  return checks;
}

export interface GateDisplay {
  label: string;
  tone: "success" | "warning" | "danger" | "neutral";
  description: string;
}

export function gateDisplay(gate: string): GateDisplay {
  switch (gate) {
    case "financial":
      return {
        label: "financial gate",
        tone: "warning",
        description:
          "Requires invoicing:view and financial:read (analytics:financial:read on a BI connection key).",
      };
    case "clients_view":
      return {
        label: "clients view",
        tone: "neutral",
        description: "Requires clients:view in addition to reporting:view.",
      };
    default:
      return {
        label: "reporting view",
        tone: "neutral",
        description: "Requires reporting:view.",
      };
  }
}

export function metricRefLabel(manifest: DatasetManifest | null, ref: string): string {
  const definition = manifest?.metric_definitions.find((metric) => metric.key === ref);
  return definition === undefined ? ref : `${definition.title} (${ref})`;
}

export const FINANCIAL_SCOPE_NOTE =
  "Credentials hold analytics:read by default. Financial datasets additionally require analytics:financial:read, which is only on credentials minted with “Allow financial datasets” enabled.";

export interface DatasetRecipe {
  id: "metabase" | "superset" | "power_bi";
  title: string;
  body: string;
}

export function datasetDataUrl(
  dataset: Pick<DatasetDefinition, "slug">,
  format: "json" | "csv" | "ndjson",
  baseUrl = "",
): string {
  const base = baseUrl.trim().replace(/\/+$/, "");
  const slug = encodeURIComponent(dataset.slug);
  return `${base}/api/v1/analytics/datasets/${slug}/data?format=${format}`;
}

/** Copyable Metabase, Superset and Power BI pull recipes for one dataset. */
export function buildDatasetRecipes(
  dataset: DatasetDefinition,
  baseUrl = "",
): DatasetRecipe[] {
  // Paged exports need a stable primary key; `client_margin` has none.
  if (dataset.primary_key.length === 0) return [];
  const jsonUrl = datasetDataUrl(dataset, "json", baseUrl);
  const csvUrl = datasetDataUrl(dataset, "csv", baseUrl);
  const base = baseUrl.trim().replace(/\/+$/, "");
  const escapedBase = base.replace(/"/g, '""');
  const relativePath = `api/v1/analytics/datasets/${encodeURIComponent(dataset.slug)}/data`;
  return [
    {
      id: "metabase",
      title: "Metabase — JSON data source",
      body: [
        `Request URL: ${jsonUrl}`,
        "Request header: x-api-key: <BI_CONNECTION_KEY>",
        'Rows are in "rows"; send "next_cursor" back as &cursor=<value> for the next page.',
      ].join("\n"),
    },
    {
      id: "superset",
      title: "Superset — CSV feed",
      body: [
        `Dataset URL: ${csvUrl}`,
        "Request header: x-api-key: <BI_CONNECTION_KEY>",
        "Format: CSV with a header row; the next cursor is in the x-next-cursor response header.",
      ].join("\n"),
    },
    {
      id: "power_bi",
      title: "Power BI — Power Query (Web)",
      body: [
        "let",
        `  BaseUrl = "${escapedBase}",`,
        `  RelativePath = "${relativePath}",`,
        "  GetPage = (cursor as nullable text) as record =>",
        "    Json.Document(",
        "      Web.Contents(",
        "        BaseUrl,",
        "        [",
        "          RelativePath = RelativePath,",
        '          Query = [format = "json"] & (if cursor = null then [] else [cursor = cursor]),',
        '          Headers = [#"x-api-key" = "<BI_CONNECTION_KEY>"]',
        "        ]",
        "      )",
        "    ),",
        "  AllPages = List.Generate(",
        "    () => GetPage(null),",
        "    each _ <> null,",
        '    each if Record.HasFields(_, "next_cursor") then GetPage(_[next_cursor]) else null,',
        "    each _[rows]",
        "  ),",
        "  Rows = List.Combine(AllPages),",
        "  Table = Table.FromRecords(Rows)",
        "in",
        "  Table",
      ].join("\n"),
    },
  ];
}
