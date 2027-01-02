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
  // Wave 52 R16 directory pair, the payroll provider surface, and the
  // e-signature provider surface. All 37 wire strings must be here.
  "rag.read", "rag.write", "org_custom_domain.manage", "org_suspension.read",
  "observability.read", "directory_groups.read", "directory_groups.write",
  "payroll.providers", "esign.providers",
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

// Payroll provider surfaces (issue #486): the closed declaration the core
// validates in `PluginSurfaceProfile::validate` and derives into
// `plugin_surface_entries` under the `payroll.providers` grant.
const HANDOFF_MODES = new Set(["file_artifact"]);
const WORKER_ID_FORMATS = new Set(["text", "digits", "alphanumeric"]);
const RESERVED_PROVIDER_KEYS = new Set(["generic_csv", "stub_api"]);
const SECRET_FIELD_RE = /^[A-Za-z0-9_-]{1,64}$/;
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
  for (const p of providers) {
    if (typeof p !== "object" || p === null || Array.isArray(p))
      fail("payroll provider declaration must be an object");
    if (!idOk(p.id) || p.id.length < 2 || p.id.length > 48)
      fail(`payroll provider id ${JSON.stringify(p.id)} must be 2..48 characters matching [a-z][a-z0-9_]{0,63}`);
    if (providerIds.has(p.id)) fail(`payroll provider id ${p.id} declared twice`);
    if (RESERVED_PROVIDER_KEYS.has(p.id))
      fail(`payroll provider id ${p.id} is reserved for a built-in provider`);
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
      fail(`payroll provider ${p.id}: handoff_mode must be file_artifact (plugin API submission is not implemented)`);
    const format = p.worker_identifier_format === undefined ? "text" : p.worker_identifier_format;
    if (!WORKER_ID_FORMATS.has(format))
      fail(`payroll provider ${p.id}: worker_identifier_format must be text, digits or alphanumeric`);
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
    const payTypes = p.pay_types;
    if (!Array.isArray(payTypes) || payTypes.length === 0)
      fail(`payroll provider ${p.id}: pay_types must be a non-empty array`);
    if (payTypes.length > PAY_TYPES_MAX)
      fail(`payroll provider ${p.id}: pay_types max ${PAY_TYPES_MAX} entries`);
    const seenCodes = new Set();
    const seenColumns = new Set();
    for (const t of payTypes) {
      if (typeof t !== "object" || t === null || Array.isArray(t))
        fail(`payroll provider ${p.id}: pay type declaration must be an object`);
      if (typeof t.code !== "string" || !idOk(t.code)) fail(`payroll provider ${p.id}: pay type code ${JSON.stringify(t.code)} must match [a-z][a-z0-9_]{0,63}`);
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
  }
}

// E-signature provider surfaces (issue #406): the closed declaration the core
// validates in `PluginSurfaceProfile::validate_esign_providers` and derives
// into `plugin_surface_entries` under the `esign.providers` grant. An injected
// secret names an egress profile from `connector_profile.outbound_scopes`; the
// parent injects the decrypted value as that profile's header and the guest
// never sees it.
const INJECTIONS = new Set(["raw", "bearer", "basic"]);
const ESIGN_PROVIDERS_MAX = 8;
const ESIGN_SECRETS_MAX = 8;
const ESIGN_PROFILE_RE = /^[a-z][a-z0-9_-]{0,63}$/;
const ESIGN_HEADER_RE = /^[a-z0-9-]{1,64}$/;
const HOST_OWNED_HEADERS = new Set([
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
  "upgrade",
  "proxy-connection",
  "te",
  "trailer",
]);
const esignProviders = profile.esign_providers;
if (esignProviders !== undefined) {
  if (!Array.isArray(esignProviders)) fail("surface_profile.esign_providers must be an array");
  if (esignProviders.length > ESIGN_PROVIDERS_MAX)
    fail(`surface_profile.esign_providers: max ${ESIGN_PROVIDERS_MAX} entries`);
  if (esignProviders.length > 0 && kind !== "wasm")
    fail("http_connector manifests may not declare esign_providers (wasm-only surface)");
  const consentProfiles = new Set(
    Object.keys(m.connector_profile?.outbound_scopes ?? {}),
  );
  const providerIds = new Set();
  for (const p of esignProviders) {
    if (typeof p !== "object" || p === null || Array.isArray(p))
      fail("esign provider declaration must be an object");
    if (!idOk(p.id) || p.id.length < 2 || p.id.length > 48)
      fail(`esign provider id ${JSON.stringify(p.id)} must be 2..48 characters matching [a-z][a-z0-9_]{0,63}`);
    if (providerIds.has(p.id)) fail(`esign provider id ${p.id} declared twice`);
    providerIds.add(p.id);
    if (!labelOk(p.display_name)) fail(`esign provider ${p.id}: display_name must be 1..120 bytes`);
    if (typeof p.description !== "string" || p.description.trim() === "" || Buffer.byteLength(p.description) > 400)
      fail(`esign provider ${p.id}: description must be 1..400 bytes`);
    if (p.setup_guidance !== undefined && (typeof p.setup_guidance !== "string" || Buffer.byteLength(p.setup_guidance) > 2000))
      fail(`esign provider ${p.id}: setup_guidance must be a string of at most 2000 bytes`);
    if (p.provider_boundary !== undefined) {
      if (
        typeof p.provider_boundary !== "string" ||
        Buffer.byteLength(p.provider_boundary) > 400 ||
        /[\u0000-\u001f\u007f-\u009f]/.test(p.provider_boundary)
      )
        fail(`esign provider ${p.id}: provider_boundary must be a string of at most 400 bytes without control characters`);
    }
    for (const field of ["supports_connection_test", "supports_webhook"]) {
      if (p[field] !== undefined && typeof p[field] !== "boolean")
        fail(`esign provider ${p.id}: ${field} must be a boolean`);
    }
    const secrets = p.secret_fields;
    if (!Array.isArray(secrets) || secrets.length === 0)
      fail(`esign provider ${p.id}: secret_fields must be a non-empty array`);
    if (secrets.length > ESIGN_SECRETS_MAX)
      fail(`esign provider ${p.id}: secret_fields max ${ESIGN_SECRETS_MAX} entries`);
    const names = new Set();
    const profiles = new Set();
    for (const s of secrets) {
      if (typeof s !== "object" || s === null || Array.isArray(s))
        fail(`esign provider ${p.id}: secret field declaration must be an object`);
      if (typeof s.name !== "string" || !SECRET_FIELD_RE.test(s.name))
        fail(`esign provider ${p.id}: secret field ${JSON.stringify(s.name)} must match [A-Za-z0-9_-]{1,64}`);
      if (names.has(s.name)) fail(`esign provider ${p.id}: secret field ${s.name} declared twice`);
      names.add(s.name);
      if (!labelOk(s.label)) fail(`esign provider ${p.id}/${s.name}: label must be 1..120 bytes`);
      if (s.required !== undefined && typeof s.required !== "boolean")
        fail(`esign provider ${p.id}/${s.name}: required must be a boolean`);
      if (typeof s.profile !== "string" || !ESIGN_PROFILE_RE.test(s.profile))
        fail(`esign provider ${p.id}/${s.name}: profile must match [a-z][a-z0-9_-]{0,63}`);
      if (profiles.has(s.profile))
        fail(`esign provider ${p.id}: profile ${s.profile} declared twice — one secret per profile`);
      profiles.add(s.profile);
      if (s.injection === undefined || s.injection === null) {
        if (s.header_name !== undefined && s.header_name !== null)
          fail(`esign provider ${p.id}/${s.name}: header_name is only allowed with raw injection`);
      } else {
        if (!INJECTIONS.has(s.injection))
          fail(`esign provider ${p.id}/${s.name}: injection must be raw, bearer or basic`);
        if (!consentProfiles.has(s.profile))
          fail(`esign provider ${p.id}/${s.name}: profile ${s.profile} is not declared in connector_profile.outbound_scopes`);
        if (s.injection === "raw") {
          if (typeof s.header_name !== "string" || !ESIGN_HEADER_RE.test(s.header_name) || HOST_OWNED_HEADERS.has(s.header_name))
            fail(`esign provider ${p.id}/${s.name}: raw injection requires a lowercase header_name of 1-64 characters that is not transport-owned`);
        } else if (s.header_name !== undefined && s.header_name !== null) {
          fail(`esign provider ${p.id}/${s.name}: bearer and basic injection fix Authorization; header_name must be omitted`);
        }
      }
    }
    if (p.webhook_secret_field !== undefined && p.webhook_secret_field !== null) {
      if (typeof p.webhook_secret_field !== "string" || !names.has(p.webhook_secret_field))
        fail(`esign provider ${p.id}: webhook_secret_field is not a declared secret field`);
      if (!p.supports_webhook)
        fail(`esign provider ${p.id}: webhook_secret_field requires supports_webhook`);
      const webhook = secrets.find((s) => s.name === p.webhook_secret_field);
      if (webhook.injection !== undefined && webhook.injection !== null)
        fail(`esign provider ${p.id}: webhook_secret_field must be verify-only (no header injection)`);
    }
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
