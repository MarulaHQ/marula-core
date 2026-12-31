import { describe, expect, it } from "vitest";
import {
  EMPTY_CONFIG_DRAFT,
  buildConfig,
  buildDatasetRecipes,
  codePointLength,
  datasetDataUrl,
  draftFromConfig,
  draftsEqual,
  gateDisplay,
  parseTestChecks,
  validateConfigDraft,
  withoutRawKey,
  type BiConnectionIssued,
  type DatasetDefinition,
} from "../components/settings/bi-connections-model";

const issued: BiConnectionIssued = {
  id: "conn-1",
  label: "Finance",
  target_kind: "metabase",
  config: {},
  enabled: true,
  credential_key_id: "key-1",
  credential_prefix: "mrl_1234",
  credential_scopes: ["analytics:read"],
  credential_active: true,
  created_by: null,
  created_at: "2026-12-30T00:00:00Z",
  updated_at: "2026-12-30T00:00:00Z",
  last_tested_at: null,
  last_test_ok: null,
  last_test_detail: null,
  raw_key: "mrl_secret_raw_key",
};

const dataset: DatasetDefinition = {
  view: "tickets",
  slug: "tickets",
  qualified_name: "ops.v1_tickets",
  description: "Operational tickets",
  grain: "one row per ticket",
  primary_key: ["id"],
  time_anchor: null,
  columns: [],
  filterable: [],
  measures: [],
  metric_refs: [],
  coverage: "",
  gate: "none",
  permissions: ["reporting:view"],
  authorable: false,
  example_sql: "",
};

describe("BI connection config model", () => {
  it("builds a trimmed config with only populated allowed keys", () => {
    const draft = {
      ...EMPTY_CONFIG_DRAFT,
      base_url: "  https://bi.example.com  ",
      workspace: " Ops ",
      notes: "   ",
    };
    expect(buildConfig(draft)).toEqual({
      base_url: "https://bi.example.com",
      workspace: "Ops",
    });
  });

  it("rejects a base URL without an http(s) scheme", () => {
    expect(
      validateConfigDraft({ ...EMPTY_CONFIG_DRAFT, label: "Board", base_url: "bi.example.com" }),
    ).toMatch(/http/);
    expect(
      validateConfigDraft({
        ...EMPTY_CONFIG_DRAFT,
        label: "Board",
        base_url: "https://bi.example.com",
      }),
    ).toBeNull();
  });

  it("requires a label within 1..120 characters", () => {
    expect(validateConfigDraft({ ...EMPTY_CONFIG_DRAFT, label: "   " })).not.toBeNull();
    expect(
      validateConfigDraft({ ...EMPTY_CONFIG_DRAFT, label: "x".repeat(121) }),
    ).not.toBeNull();
    expect(validateConfigDraft({ ...EMPTY_CONFIG_DRAFT, label: "Board" })).toBeNull();
    expect(codePointLength("😀".repeat(120))).toBe(120);
    expect(validateConfigDraft({ ...EMPTY_CONFIG_DRAFT, label: "😀".repeat(120) })).toBeNull();
    expect(
      validateConfigDraft({ ...EMPTY_CONFIG_DRAFT, label: "😀".repeat(121) }),
    ).not.toBeNull();
  });

  it("round-trips a stored config into a comparable draft", () => {
    const before = {
      ...EMPTY_CONFIG_DRAFT,
      label: "Ops",
      base_url: "https://bi.example.com",
      sync_mode: "pull",
    };
    const loaded = draftFromConfig("Ops", buildConfig(before));
    expect(draftsEqual(loaded, before)).toBe(true);
    expect(draftsEqual(loaded, { ...loaded, notes: "changed" })).toBe(false);
    expect(draftsEqual(draftFromConfig("Ops", null), loaded)).toBe(false);
  });
});

describe("BI connection credentials and checks", () => {
  it("strips the one-time raw key before a connection enters list state", () => {
    const view = withoutRawKey(issued);
    expect(view).not.toHaveProperty("raw_key");
    expect(view.label).toBe("Finance");
    expect(view.credential_prefix).toBe("mrl_1234");
  });

  it("parses typed test checks and ignores malformed entries", () => {
    const checks = parseTestChecks([
      { name: "credential_present", passed: true, detail: "prefix mrl_1234" },
      { name: "credential_active", passed: false },
      { name: "broken", passed: "yes" },
      null,
    ]);
    expect(checks).toEqual([
      { name: "credential_present", passed: true, detail: "prefix mrl_1234" },
      { name: "credential_active", passed: false, detail: null },
    ]);
    expect(parseTestChecks({ not: "a list" })).toEqual([]);
  });

  it("labels the financial gate as a warning", () => {
    expect(gateDisplay("financial").tone).toBe("warning");
    expect(gateDisplay("financial").label).toBe("financial gate");
  });
});

describe("analytics dataset recipes", () => {
  it("builds Metabase, Superset and Power BI recipes with x-api-key headers", () => {
    const recipes = buildDatasetRecipes(dataset, "https://api.example.com/");
    expect(recipes.map((recipe) => recipe.id)).toEqual(["metabase", "superset", "power_bi"]);
    const bodies = recipes.map((recipe) => recipe.body).join("\n");
    expect(bodies).toContain(
      "https://api.example.com/api/v1/analytics/datasets/tickets/data?format=json",
    );
    expect(bodies).toContain(
      "https://api.example.com/api/v1/analytics/datasets/tickets/data?format=csv",
    );
    for (const recipe of recipes) {
      expect(recipe.body).toContain("x-api-key");
    }
    const powerBi = recipes.find((recipe) => recipe.id === "power_bi");
    expect(powerBi?.body).toContain("List.Generate");
    expect(powerBi?.body).toContain("next_cursor");
    expect(powerBi?.body).toContain("Record.HasFields");
    expect(powerBi?.body).toContain("List.Combine");
    expect(powerBi?.body).toContain("Table.FromRecords");
    expect(powerBi?.body).toContain('BaseUrl = "https://api.example.com"');
    expect(powerBi?.body).toContain(
      'RelativePath = "api/v1/analytics/datasets/tickets/data"',
    );
    expect(powerBi?.body).toContain("Web.Contents(\n        BaseUrl,");
    expect(powerBi?.body).toContain('Query = [format = "json"]');
    expect(powerBi?.body).not.toContain("BaseUrl &");
  });

  it("offers no export recipes for a dataset without a primary key", () => {
    const noPrimaryKey: DatasetDefinition = {
      ...dataset,
      slug: "client_margin",
      primary_key: [],
    };
    expect(buildDatasetRecipes(noPrimaryKey, "https://api.example.com")).toEqual([]);
  });

  it("uses relative paths when no origin is known", () => {
    expect(datasetDataUrl(dataset, "json")).toBe(
      "/api/v1/analytics/datasets/tickets/data?format=json",
    );
    expect(datasetDataUrl(dataset, "csv", "https://api.example.com")).toBe(
      "https://api.example.com/api/v1/analytics/datasets/tickets/data?format=csv",
    );
  });
});
