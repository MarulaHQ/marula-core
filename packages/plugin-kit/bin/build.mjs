#!/usr/bin/env node
// @marula-core/plugin-kit — validate + build a Marula plugin bundle.
//
// Usage: node bin/build.mjs <plugin-dir>
//
// Validates <plugin-dir>/manifest.json against the v2 shape (closed
// capability vocabulary, closed surface vocabularies, JSON-Schema
// subsets) the SAME way crates/plugin-host does at ingest, then zips
// manifest.json + plugin.wasm into <plugin-dir>/dist/<name>-<version>.zip
// — the layout `ingest_local_zip` / registry entries consume.
//
// Exit 0 = clean bundle; any validation failure prints and exits 1
// (fail-closed: a bundle the host would refuse is never built).

import { createHash } from "node:crypto";
import { readFileSync, existsSync, mkdirSync, rmSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { basename, join } from "node:path";
import { validateModuleAbi } from "../pdk/marula-abi.mjs";

//
// The closed vocabulary is `PluginCapability` in
// crates/core-domain/src/entities/plugins.rs — the HOST is the source of
// truth. This Set is the mirror it validates against, and it must agree with
// the host exactly: a capability in the host but missing here means a valid
// manifest is rejected by this local pre-validation while the host's
// `PluginCapability::parse` accepts it, so the two disagree about what a
// valid plugin is.
//
// The parity that used to be a promise in this comment is now enforced:
// `plugin_capability_mirror_matches_the_plugin_kit` in the plugins.rs test
// module reads this file and asserts the Set equals `PluginCapability::ALL`.
// A capability added to the Rust enum without its wire string here fails that
// test, and so does a wire string here with no enum variant.
const KNOWN_CAPABILITIES = new Set([
  "tickets.read", "tickets.write", "clients.read", "clients.write",
  "time.read", "time.write", "projects.read", "projects.write",
  "kb.read", "kb.write", "documents.read", "documents.write",
  "reporting.read", "financial.read", "vault:ingress",
  "routing.matrix", "routing.route", "routing.geocode", "routing.isochrone",
  "ui.widgets", "automation.actions", "reports.render", "fields.validate",
  "automation.triggers", "automation.reads", "events.emit",
  "service_accounts.manage", "org_usage.read",
  // Wave 45 RAG namespace, the Wave 47 A8 domain surface, the Wave 47 A7
  // suspension notice, the Wave 52 R12 observability read scope, the
  // Wave 52 R16 directory pair, and the payroll provider surface. All 36 wire
  // strings must be here.
  "rag.read", "rag.write", "org_custom_domain.manage", "org_suspension.read",
  "observability.read", "directory_groups.read", "directory_groups.write",
  "payroll.providers",
]);
const SLOTS = new Set(["dashboard", "ticket_pane"]);
const WIDGET_KINDS = new Set(["stat", "metric", "list"]);
const EFFECTS = new Set(["add_internal_comment"]);
const SCHEMA_TYPES = new Set(["string", "number", "integer", "boolean"]);
const INTERFACE_VERSION = 1;
const MAX_PER_SECTION = 8;
// ADR 0023 Decision 3 / crates/core-domain `ConnectorProfile::validate`.
const ARTIFACT_KINDS = new Set(["wasm", "http_connector"]);
const EGRESS_PROFILE = /^[a-z][a-z0-9_-]{0,63}$/;
const MAX_EGRESS_PROFILES = 8;
const MAX_EGRESS_SCOPE_BYTES = 512;
const MAX_EGRESS_SCOPES = 32;

const fail = (msg) => {
  console.error(`plugin-kit: ${msg}`);
  process.exit(1);
};

const idOk = (id) =>
  typeof id === "string" && /^[a-z][a-z0-9_]{0,63}$/.test(id);

const labelOk = (label) =>
  typeof label === "string" && label.trim().length > 0 && Buffer.byteLength(label) <= 120;

/** The JSON-Schema subset SettingsSchema accepts server-side. */
function checkSchema(schema, what) {
  if (schema === undefined || schema === null) return;
  if (typeof schema !== "object" || Array.isArray(schema)) fail(`${what}: must be an object`);
  if (schema.type !== "object") fail(`${what}: must declare "type": "object"`);
  const props = schema.properties ?? {};
  for (const [key, spec] of Object.entries(props)) {
    if (!SCHEMA_TYPES.has(spec?.type)) fail(`${what}.${key}: unsupported or missing type`);
    const { minLength, maxLength, minimum, maximum } = spec;
    if (minLength !== undefined && maxLength !== undefined && maxLength < minLength)
      fail(`${what}.${key}: maxLength < minLength`);
    if (minimum !== undefined && maximum !== undefined && maximum < minimum)
      fail(`${what}.${key}: maximum < minimum`);
  }
}

/** ADR 0023 Decision 3 (used with `ConnectorProfile::validate` on the host). */
function checkOutboundScopes(scopes, where) {
  if (typeof scopes !== "object" || scopes === null || Array.isArray(scopes))
    fail(`${where} must be an object of profile -> scope list`);
  const names = Object.keys(scopes);
  if (names.length > MAX_EGRESS_PROFILES)
    fail(`${where}: max ${MAX_EGRESS_PROFILES} egress profiles`);
  let total = 0;
  for (const [name, list] of Object.entries(scopes)) {
    if (!EGRESS_PROFILE.test(name))
      fail(`${where}.${name}: profile name must match [a-z][a-z0-9_-]{0,63}`);
    if (!Array.isArray(list) || list.length === 0)
      fail(`${where}.${name}: an egress profile declares at least one scope`);
    total += list.length;
    const seen = new Set();
    for (const scope of list) {
      if (typeof scope !== "string" || Buffer.byteLength(scope) > MAX_EGRESS_SCOPE_BYTES)
        fail(`${where}.${name}: scope must be a string of at most ${MAX_EGRESS_SCOPE_BYTES} bytes`);
      let url;
      try {
        url = new URL(scope);
      } catch {
        fail(`${where}.${name}: ${JSON.stringify(scope)} is not an absolute URL`);
      }
      if (url.protocol !== "https:")
        fail(`${where}.${name}: ${JSON.stringify(scope)} must be https`);
      if (url.username !== "" || url.password !== "")
        fail(`${where}.${name}: ${JSON.stringify(scope)} must not carry credentials`);
      if (url.hostname === "") fail(`${where}.${name}: ${JSON.stringify(scope)} is missing a host`);
      if (url.hostname.includes("*"))
        fail(`${where}.${name}: ${JSON.stringify(scope)} must name an exact host — wildcards are not consent`);
      if (url.search !== "" || url.hash !== "")
        fail(`${where}.${name}: ${JSON.stringify(scope)} must not carry a query or fragment`);
      if (seen.has(scope)) fail(`${where}.${name}: ${JSON.stringify(scope)} is declared twice`);
      seen.add(scope);
    }
  }
  if (total > MAX_EGRESS_SCOPES) fail(`${where}: max ${MAX_EGRESS_SCOPES} scopes in total`);
}

const dir = process.argv[2];
if (!dir) fail("usage: node bin/build.mjs <plugin-dir>");
const manifestPath = join(dir, "manifest.json");
if (!existsSync(manifestPath)) fail(`${manifestPath} not found`);

let m;
try {
  m = JSON.parse(readFileSync(manifestPath, "utf8"));
} catch (e) {
  fail(`manifest.json is not valid JSON: ${e.message}`);
}

if (typeof m.name !== "string" || m.name.trim() === "") fail("manifest.name must be a non-empty string");
if (typeof m.version !== "string" || !/^\d+\.\d+\.\d+$/.test(m.version)) fail("manifest.version must be semver");
if (m.interface_version !== INTERFACE_VERSION) fail(`manifest.interface_version must be ${INTERFACE_VERSION}`);
if (!Array.isArray(m.capabilities) || m.capabilities.length === 0) fail("manifest.capabilities must be a non-empty array");
for (const cap of m.capabilities) {
  if (!KNOWN_CAPABILITIES.has(cap)) fail(`unknown capability ${JSON.stringify(cap)} — the vocabulary is closed`);
}

const kind = m.artifact_kind ?? "wasm";
if (!ARTIFACT_KINDS.has(kind))
  fail(`manifest.artifact_kind must be "wasm" or "http_connector", got ${JSON.stringify(m.artifact_kind)}`);

// ADR 0023 Decision 3 (Wave 53 lane 2): the egress allowlist is legal on any
// artifact kind — a wasm guest's `http_request` reads it. The two
// connector-only members stay refused here, exactly as
// `PluginManifestV2::validate` refuses them, because the kit and the host are
// mirrors of one vocabulary.
if (m.connector_profile !== undefined && m.connector_profile !== null) {
  const profile = m.connector_profile;
  if (typeof profile !== "object" || Array.isArray(profile))
    fail("manifest.connector_profile must be an object");
  if (kind !== "http_connector") {
    if (Array.isArray(profile.webhook_endpoints) && profile.webhook_endpoints.length > 0)
      fail(
        "wasm manifests must not declare connector webhook_endpoints (connector-only); " +
          "a wasm manifest may declare only connector_profile.outbound_scopes",
      );
    if (profile.routing !== undefined && profile.routing !== null)
      fail("wasm manifests must not declare a routing profile (connector-only)");
  }
  if (profile.outbound_scopes !== undefined) {
    checkOutboundScopes(profile.outbound_scopes, "connector_profile.outbound_scopes");
  }
}

const profile = m.surface_profile ?? {};
const sections = ["widgets", "actions", "render_kinds", "field_validators"];
for (const section of sections) {
  const entries = profile[section];
  if (entries === undefined) continue;
  if (!Array.isArray(entries)) fail(`surface_profile.${section} must be an array`);
  if (entries.length > MAX_PER_SECTION) fail(`surface_profile.${section}: max ${MAX_PER_SECTION} entries`);
}
const seen = new Set();
for (const w of profile.widgets ?? []) {
  if (!idOk(w.id)) fail(`widget id ${JSON.stringify(w.id)} must match [a-z][a-z0-9_]{0,63}`);
  if (seen.has(`w:${w.id}`)) fail(`widget id ${w.id} declared twice`);
  seen.add(`w:${w.id}`);
  if (!labelOk(w.title)) fail(`widget ${w.id}: title must be 1..120 bytes`);
  if (!SLOTS.has(w.slot)) fail(`widget ${w.id}: slot must be dashboard or ticket_pane`);
  if (!WIDGET_KINDS.has(w.kind)) fail(`widget ${w.id}: kind must be stat, metric, or list`);
  checkSchema(w.props_schema, `widget ${w.id}.props_schema`);
  if (w.default_props !== undefined) {
    if (w.props_schema === undefined) fail(`widget ${w.id}: default_props without props_schema`);
    const props = Object.entries(w.default_props ?? {});
    const specs = w.props_schema?.properties ?? {};
    for (const [k, v] of props) {
      const spec = specs[k];
      if (spec === undefined) fail(`widget ${w.id}: default_props.${k} is not in props_schema`);
      const t = spec?.type;
      const ok =
        (t === "string" && typeof v === "string") ||
        ((t === "number" || t === "integer") && typeof v === "number") ||
        (t === "boolean" && typeof v === "boolean");
      if (!ok) fail(`widget ${w.id}: default_props.${k} violates its declared type`);
    }
  }
}
for (const a of profile.actions ?? []) {
  if (!idOk(a.id)) fail(`action id ${JSON.stringify(a.id)} must match [a-z][a-z0-9_]{0,63}`);
  if (seen.has(`a:${a.id}`)) fail(`action id ${a.id} declared twice`);
  seen.add(`a:${a.id}`);
  if (!labelOk(a.label)) fail(`action ${a.id}: label must be 1..120 bytes`);
  if (typeof a.description !== "string" || a.description.trim() === "" || a.description.length > 400)
    fail(`action ${a.id}: description must be 1..400 bytes`);
  if (!EFFECTS.has(a.effect)) fail(`action ${a.id}: effect must be add_internal_comment`);
  checkSchema(a.params_schema, `action ${a.id}.params_schema`);
}
for (const r of profile.render_kinds ?? []) {
  if (!idOk(r.id)) fail(`render kind id ${JSON.stringify(r.id)} must match [a-z][a-z0-9_]{0,63}`);
  if (seen.has(`r:${r.id}`)) fail(`render kind id ${r.id} declared twice`);
  seen.add(`r:${r.id}`);
  if (!labelOk(r.label)) fail(`render kind ${r.id}: label must be 1..120 bytes`);
  if (typeof r.description !== "string" || r.description.trim() === "") fail(`render kind ${r.id}: description required`);
}
for (const v of profile.field_validators ?? []) {
  if (!idOk(v.id)) fail(`field validator id ${JSON.stringify(v.id)} must match [a-z][a-z0-9_]{0,63}`);
  if (seen.has(`v:${v.id}`)) fail(`field validator id ${v.id} declared twice`);
  seen.add(`v:${v.id}`);
  if (!labelOk(v.label)) fail(`field validator ${v.id}: label must be 1..120 bytes`);
  checkSchema(v.schema, `field validator ${v.id}.schema`);
}

// Payroll provider surfaces: the closed declaration the core validates in
// `PluginSurfaceProfile::validate` and derives into `plugin_surface_entries`
// under the `payroll.providers` grant.
const HANDOFF_MODES = new Set(["file_artifact", "api_submission"]);
const WORKER_ID_FORMATS = new Set(["text", "digits", "alphanumeric", "slug"]);
const PAY_CODE_FORMATS = new Set(["text", "slug"]);
const SETTING_FORMATS = new Set(["text", "alphanumeric", "digits"]);
const CREDENTIAL_FORMATS = new Set(["header_value", "token"]);
const RESERVED_PROVIDER_KEYS = new Set(["generic_csv", "stub_api", "adp", "deel", "gusto"]);
const BUNDLED_DIR_PROVIDER_KEYS = new Map([
  ["adp-payroll", new Set(["adp"])],
  ["deel-payroll", new Set(["deel"])],
  ["gusto-payroll", new Set(["gusto"])],
]);
const pluginDirName = basename(dir);
const allowedReservedKeys = BUNDLED_DIR_PROVIDER_KEYS.get(pluginDirName) ?? new Set();
const RESERVED_HEADERS = new Set([
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
  "upgrade",
  "proxy-connection",
  "te",
  "trailer",
]);
const SECRET_FIELD_RE = /^[A-Za-z0-9_-]{1,64}$/;
const SETTING_KEY_RE = /^[A-Za-z][A-Za-z0-9_-]{0,63}$/;
const PROFILE_RE = /^[a-z][a-z0-9_-]{0,63}$/;
const HEADER_NAME_RE = /^[a-z0-9!#$%&'*+.^_`|~-]{1,64}$/;
const PAYROLL_PROVIDERS_MAX = 8;
const PAY_TYPES_MAX = 32;
const providers = profile.payroll_providers;
if (providers !== undefined) {
  if (!Array.isArray(providers)) fail("surface_profile.payroll_providers must be an array");
  if (providers.length > PAYROLL_PROVIDERS_MAX)
    fail(`surface_profile.payroll_providers: max ${PAYROLL_PROVIDERS_MAX} entries`);
  if (providers.length > 0 && kind !== "wasm")
    fail("http_connector manifests may not declare payroll_providers (wasm-only surface)");
  const providerIds = new Set();
  const boundProfiles = new Set();
  let anyApi = false;
  for (const p of providers) {
    if (typeof p !== "object" || p === null || Array.isArray(p))
      fail("payroll provider declaration must be an object");
    if (!idOk(p.id) || p.id.length < 2 || p.id.length > 48)
      fail(`payroll provider id ${JSON.stringify(p.id)} must be 2..48 characters matching [a-z][a-z0-9_]{0,63}`);
    if (providerIds.has(p.id)) fail(`payroll provider id ${p.id} declared twice`);
    if (RESERVED_PROVIDER_KEYS.has(p.id) && !allowedReservedKeys.has(p.id))
      fail(`payroll provider id ${p.id} is reserved for a core bundled provider`);
    providerIds.add(p.id);
    if (!labelOk(p.display_name)) fail(`payroll provider ${p.id}: display_name must be 1..120 bytes`);
    if (typeof p.description !== "string" || p.description.trim() === "" || Buffer.byteLength(p.description) > 400)
      fail(`payroll provider ${p.id}: description must be 1..400 bytes`);
    if (p.setup_guidance !== undefined && (typeof p.setup_guidance !== "string" || Buffer.byteLength(p.setup_guidance) > 2000))
      fail(`payroll provider ${p.id}: setup_guidance must be a string of at most 2000 bytes`);
    for (const field of ["worker_identifier_label", "worker_identifier_hint", "pay_code_hint"]) {
      const value = p[field];
      if (value !== undefined) {
        if (typeof value !== "string" || Buffer.byteLength(value) > 400 || /[\u0000-\u001f\u007f-\u009f]/.test(value))
          fail(`payroll provider ${p.id}: ${field} must be a string of at most 400 bytes without control characters`);
      }
    }
    if (!HANDOFF_MODES.has(p.handoff_mode))
      fail(`payroll provider ${p.id}: handoff_mode must be file_artifact or api_submission`);
    const format = p.worker_identifier_format === undefined ? "text" : p.worker_identifier_format;
    if (!WORKER_ID_FORMATS.has(format))
      fail(`payroll provider ${p.id}: worker_identifier_format must be text, digits, alphanumeric or slug`);
    if (p.worker_identifier_max_len !== undefined) {
      if (!Number.isInteger(p.worker_identifier_max_len) || p.worker_identifier_max_len < 1 || p.worker_identifier_max_len > 200)
        fail(`payroll provider ${p.id}: worker_identifier_max_len must be an integer 1..200`);
    }
    if (p.worker_identifier_safe_prefix !== undefined && typeof p.worker_identifier_safe_prefix !== "boolean")
      fail(`payroll provider ${p.id}: worker_identifier_safe_prefix must be a boolean`);
    if (p.pay_code_format !== undefined && !PAY_CODE_FORMATS.has(p.pay_code_format))
      fail(`payroll provider ${p.id}: pay_code_format must be text or slug`);
    if (p.pay_code_max_len !== undefined) {
      if (!Number.isInteger(p.pay_code_max_len) || p.pay_code_max_len < 1 || p.pay_code_max_len > 120)
        fail(`payroll provider ${p.id}: pay_code_max_len must be an integer 1..120`);
    }
    if (p.pay_code_safe_prefix !== undefined && typeof p.pay_code_safe_prefix !== "boolean")
      fail(`payroll provider ${p.id}: pay_code_safe_prefix must be a boolean`);
    for (const field of ["supports_connection_test", "supports_mapping_validation", "supports_status_reconciliation", "supports_worker_refresh"]) {
      if (p[field] !== undefined && typeof p[field] !== "boolean")
        fail(`payroll provider ${p.id}: ${field} must be a boolean`);
    }
    const secrets = p.secret_fields === undefined ? [] : p.secret_fields;
    if (!Array.isArray(secrets) || secrets.length > 32)
      fail(`payroll provider ${p.id}: secret_fields must be an array of at most 32 entries`);
    const seenSecrets = new Set();
    for (const name of secrets) {
      if (typeof name !== "string" || !SECRET_FIELD_RE.test(name))
        fail(`payroll provider ${p.id}: secret field ${JSON.stringify(name)} must match [A-Za-z0-9_-]{1,64}`);
      if (seenSecrets.has(name)) fail(`payroll provider ${p.id}: secret field ${name} declared twice`);
      seenSecrets.add(name);
    }
    const settingsFields = p.settings_fields === undefined ? [] : p.settings_fields;
    if (!Array.isArray(settingsFields) || settingsFields.length > 16)
      fail(`payroll provider ${p.id}: settings_fields must be an array of at most 16 entries`);
    const seenSettingKeys = new Set();
    for (const f of settingsFields) {
      if (typeof f !== "object" || f === null || Array.isArray(f))
        fail(`payroll provider ${p.id}: setting field must be an object`);
      if (typeof f.key !== "string" || !SETTING_KEY_RE.test(f.key))
        fail(`payroll provider ${p.id}: setting key ${JSON.stringify(f.key)} must match [A-Za-z][A-Za-z0-9_-]{0,63}`);
      if (seenSettingKeys.has(f.key)) fail(`payroll provider ${p.id}: setting ${f.key} declared twice`);
      seenSettingKeys.add(f.key);
      if (!labelOk(f.label)) fail(`payroll provider ${p.id}: setting ${f.key} label must be 1..120 bytes`);
      if (f.hint !== undefined && (typeof f.hint !== "string" || Buffer.byteLength(f.hint) > 400 || /[\u0000-\u001f\u007f-\u009f]/.test(f.hint)))
        fail(`payroll provider ${p.id}: setting ${f.key} hint must be at most 400 bytes without control characters`);
      if (f.required !== undefined && typeof f.required !== "boolean")
        fail(`payroll provider ${p.id}: setting ${f.key} required must be a boolean`);
      if (f.uppercase !== undefined && typeof f.uppercase !== "boolean")
        fail(`payroll provider ${p.id}: setting ${f.key} uppercase must be a boolean`);
      const sformat = f.format === undefined ? "text" : f.format;
      if (!SETTING_FORMATS.has(sformat)) fail(`payroll provider ${p.id}: setting ${f.key} format must be text, alphanumeric or digits`);
      const minLen = f.min_len === undefined ? 1 : f.min_len;
      const maxLen = f.max_len === undefined ? 120 : f.max_len;
      if (!Number.isInteger(minLen) || !Number.isInteger(maxLen) || minLen < 1 || maxLen > 256 || minLen > maxLen)
        fail(`payroll provider ${p.id}: setting ${f.key} bounds must satisfy 1 <= min_len <= max_len <= 256`);
      if (f.default !== undefined && f.default !== null) {
        if (typeof f.default !== "string") fail(`payroll provider ${p.id}: setting ${f.key} default must be a string`);
        const len = [...f.default].length;
        if (len < minLen || len > maxLen)
          fail(`payroll provider ${p.id}: setting ${f.key} default length must be ${minLen}..${maxLen}`);
        if (sformat === "alphanumeric" && ![...f.default].every((c) => /[A-Za-z0-9]/.test(c)))
          fail(`payroll provider ${p.id}: setting ${f.key} default must be alphanumeric`);
        if (sformat === "digits" && ![...f.default].every((c) => /[0-9]/.test(c)))
          fail(`payroll provider ${p.id}: setting ${f.key} default must be digits`);
        if (sformat === "text" && /[\u0000-\u001f\u007f]|,/.test(f.default))
          fail(`payroll provider ${p.id}: setting ${f.key} default must not contain control characters or commas`);
      }
    }
    const bindings = p.credential_bindings === undefined ? [] : p.credential_bindings;
    if (!Array.isArray(bindings) || bindings.length > 8)
      fail(`payroll provider ${p.id}: credential_bindings must be an array of at most 8 entries`);
    for (const b of bindings) {
      if (typeof b !== "object" || b === null || Array.isArray(b))
        fail(`payroll provider ${p.id}: credential binding must be an object`);
      if (typeof b.field !== "string" || !seenSecrets.has(b.field))
        fail(`payroll provider ${p.id}: credential binding field ${JSON.stringify(b.field)} is not a declared secret field`);
      if (typeof b.header_name !== "string" || !HEADER_NAME_RE.test(b.header_name) || RESERVED_HEADERS.has(b.header_name))
        fail(`payroll provider ${p.id}: credential binding header_name must be a lowercase HTTP token not owned by the transport`);
      if (b.prefix !== undefined && (typeof b.prefix !== "string" || Buffer.byteLength(b.prefix) > 32 || /[\u0000-\u001f\u007f]/.test(b.prefix)))
        fail(`payroll provider ${p.id}: credential binding prefix must be at most 32 printable characters without control characters`);
      if (b.value_format !== undefined && !CREDENTIAL_FORMATS.has(b.value_format))
        fail(`payroll provider ${p.id}: credential binding value_format must be header_value or token`);
      if (!Array.isArray(b.profiles) || b.profiles.length === 0 || b.profiles.length > 8)
        fail(`payroll provider ${p.id}: credential binding profiles must name 1..=8 egress profiles`);
      for (const name of b.profiles) {
        if (typeof name !== "string" || !PROFILE_RE.test(name))
          fail(`payroll provider ${p.id}: credential binding profile ${JSON.stringify(name)} must match [a-z][a-z0-9_-]{0,63}`);
        if (boundProfiles.has(name))
          fail(`payroll provider ${p.id}: egress profile ${name} is bound more than once`);
        boundProfiles.add(name);
      }
    }
    const payTypes = p.pay_types === undefined ? [] : p.pay_types;
    if (!Array.isArray(payTypes))
      fail(`payroll provider ${p.id}: pay_types must be an array`);
    if (payTypes.length > PAY_TYPES_MAX)
      fail(`payroll provider ${p.id}: pay_types max ${PAY_TYPES_MAX} entries`);
    const seenCodes = new Set();
    const seenColumns = new Set();
    for (const t of payTypes) {
      if (typeof t !== "object" || t === null || Array.isArray(t))
        fail(`payroll provider ${p.id}: pay type declaration must be an object`);
      if (typeof t.code !== "string" || !/^[A-Za-z][A-Za-z0-9_]{0,63}$/.test(t.code))
        fail(`payroll provider ${p.id}: pay type code ${JSON.stringify(t.code)} must match [A-Za-z][A-Za-z0-9_]{0,63}`);
      if (seenCodes.has(t.code)) fail(`payroll provider ${p.id}: pay type code ${t.code} declared twice`);
      seenCodes.add(t.code);
      if (!labelOk(t.label)) fail(`payroll provider ${p.id}/${t.code}: label must be 1..120 bytes`);
      const column = t.column;
      if (
        typeof column !== "string" ||
        column.trim() === "" ||
        Buffer.byteLength(column) > 120 ||
        /[\u0000-\u001f\u007f-\u009f]/.test(column)
      )
        fail(`payroll provider ${p.id}/${t.code}: column must be 1..120 printable characters`);
      if (seenColumns.has(column)) fail(`payroll provider ${p.id}: pay type column ${JSON.stringify(column)} declared twice`);
      seenColumns.add(column);
    }
    if (p.handoff_mode === "api_submission") {
      anyApi = true;
      if (secrets.length === 0) fail(`payroll provider ${p.id}: api_submission must declare secret_fields`);
      if (bindings.length === 0) fail(`payroll provider ${p.id}: api_submission must declare credential_bindings`);
      for (const field of secrets) {
        if (!bindings.some((b) => b.field === field))
          fail(`payroll provider ${p.id}: secret field ${field} has no credential binding`);
      }
    }
  }
  const outbound = m.connector_profile?.outbound_scopes ?? {};
  for (const name of boundProfiles) {
    if (!Object.prototype.hasOwnProperty.call(outbound, name))
      fail(`payroll credential binding names egress profile ${name}, which connector_profile.outbound_scopes does not declare`);
  }
  if (anyApi && Object.keys(outbound).length === 0)
    fail("api_submission payroll providers require connector_profile.outbound_scopes");
  for (const name of Object.keys(outbound)) {
    if (!boundProfiles.has(name))
      fail(`connector_profile.outbound_scopes profile ${name} is not bound by any payroll credential binding`);
  }
}

const wasmPath = join(dir, "plugin.wasm");
if (!existsSync(wasmPath)) fail(`plugin.wasm not found — build it first (see README)`);
const wasm = readFileSync(wasmPath);
if (wasm.length < 4 || wasm.subarray(0, 4).toString("hex") !== "0061736d")
  fail("plugin.wasm is not a WASM module (missing \\0asm magic)");
if (wasm.length > 4 * 1024 * 1024) fail("plugin.wasm exceeds the 4 MiB member cap");

// ADR 0023 Decision 1: the v1 ABI is a core module, not a component. A module
// with WASI, an unknown import, or a missing/wrong `marula_*` export would be
// refused at instantiation; refusing it here keeps a broken bundle unbuilt.
const abi = validateModuleAbi(wasm);
if (!abi.ok) fail(`plugin.wasm does not match ABI v1:\n  - ${abi.errors.join("\n  - ")}`);

const slug = m.name.trim().toLowerCase().replace(/[^a-z0-9_-]/g, "-");
const outDir = join(dir, "dist");
rmSync(outDir, { recursive: true, force: true });
mkdirSync(outDir, { recursive: true });
const out = join(outDir, `${slug}-${m.version}.zip`);
execFileSync("zip", ["-j", "-q", out, manifestPath, wasmPath]);
const zip = readFileSync(out);
const digest = createHash("sha256").update(zip).digest("hex");
console.log(`plugin-kit: built ${out}`);
console.log(`plugin-kit: sha256 ${digest}`);
