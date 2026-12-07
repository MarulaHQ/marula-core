#!/usr/bin/env node
// Quality coverage report — what the suite actually exercised.
//
// Purpose: turn the run artifacts into the numbers the testing strategy is
// judged by: how many routes exist, how many a browser test opened, how many
// carry an axe scan, how many carry layout checks, and which roles and
// viewports were covered. It reads, it never runs a test.
//
// Inputs (all optional except the inventory):
//   e2e/quality/surface-inventory.json   the canonical route list
//   <run>/visits.json                    what a spec actually visited
//   <run>/axe-results.json               e2e/helpers/axe.ts output
//   <run>/layout-*.json                  the sweep's layout findings
//   e2e/axe-baseline.json                historical axe surface coverage
//   apps/web/coverage/coverage-summary.json
//   packages/ui/coverage/coverage-summary.json
//
// visits.json contract (Phase 1 emits it, nothing else has to):
//   { "visits": [ { "path": "/tickets/[id]", "role": "technician",
//                   "viewport": "1440x900", "checks": ["axe", "layout"] } ] }
//
// layout-*.json contract:
//   { "surfaces": [ { "id": "tickets", "path": "/tickets" } ], "findings": [] }
//
// Usage:
//   node scripts/quality-report.mjs
//   node scripts/quality-report.mjs --run design/qa-q0-instrument --out design/qa-q0-instrument/coverage.md
//   node scripts/quality-report.mjs --json
//
// Exit codes: 0 report written, 1 the inventory or an evidence file could not
// be read or parsed.

import { existsSync, readFileSync, readdirSync, statSync, writeFileSync, mkdirSync } from "node:fs";
import * as path from "node:path";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const INVENTORY = path.join(REPO, "e2e/quality/surface-inventory.json");

function arg(name, fallback = "") {
  const i = process.argv.indexOf(name);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}

function readJson(file) {
  let text;
  try {
    text = readFileSync(file, "utf8");
  } catch (error) {
    // A missing optional input is legitimate; anything else is evidence the
    // report was asked to read and could not. Saying "zero visits" for a
    // truncated visits.json would present damage as a clean result.
    if (error.code === "ENOENT") return null;
    console.error(`quality-report: cannot read ${path.relative(REPO, file)}: ${error.message}`);
    process.exit(1);
  }
  try {
    return JSON.parse(text);
  } catch (error) {
    console.error(`quality-report: invalid JSON in ${path.relative(REPO, file)}: ${error.message}`);
    process.exit(1);
  }
}

function get(obj, ...keys) {
  for (const key of keys) {
    if (obj == null) return undefined;
    obj = obj[key];
  }
  return obj;
}

const inventory = readJson(INVENTORY);
if (!inventory?.surfaces?.length) {
  console.error(`quality-report: cannot read ${path.relative(REPO, INVENTORY)}`);
  process.exit(1);
}
const surfaces = inventory.surfaces;

// Surfaces the breadth sweep deliberately does not open, from the same registry
// its accounting test enforces (e2e/quality/sweep-skips.json). Reported beside
// the visited count so a coverage number is never quoted without what it
// excludes; each entry names an owner and an expiry there.
const SKIPS = path.join(REPO, "e2e/quality/sweep-skips.json");
const skipRegistry = readJson(SKIPS);
if (skipRegistry !== null && !Array.isArray(skipRegistry?.skips)) {
  console.error(`quality-report: ${path.relative(REPO, SKIPS)} has no \`skips\` array`);
  process.exit(1);
}
const skips = skipRegistry?.skips ?? [];
const skipped = skips
  .map((skip) => ({ skip, surface: surfaces.find((surface) => surface.id === skip.id) }))
  .filter((entry) => entry.surface !== undefined);

// ── Where the run artifacts live ────────────────────────────────────────────
// Explicit --run wins; otherwise the newest design/qa-* directory that holds
// at least one input artifact this report understands. Only inputs count
// toward "newest": the report writes coverage.md into the same directory, and
// a generated report must not make an older run look current.
const ROOT_INPUT = /^(visits\.json|axe-results\.json|layout-.*\.json)$/;

/** Modification times of the recognized input artifacts in one run dir. */
function inputArtifactTimes(dir) {
  const times = [];
  const add = (file) => {
    try {
      const info = statSync(file);
      if (info.isFile()) times.push(info.mtimeMs);
    } catch {
      // A file that vanished mid-scan does not affect the choice.
    }
  };
  try {
    for (const name of readdirSync(dir)) {
      if (ROOT_INPUT.test(name)) add(path.join(dir, name));
    }
  } catch {
    return times;
  }
  const quality = path.join(dir, "quality");
  if (existsSync(quality)) {
    try {
      for (const name of readdirSync(quality)) {
        if (name.endsWith(".json")) add(path.join(quality, name));
      }
    } catch {
      // A directory that vanished mid-scan contributes nothing.
    }
  }
  return times;
}

function newestRunDir() {
  const design = path.join(REPO, "design");
  if (!existsSync(design)) return null;
  const candidates = readdirSync(design)
    .filter((name) => name.startsWith("qa-"))
    .map((name) => path.join(design, name))
    .filter((dir) => {
      try {
        return statSync(dir).isDirectory() && inputArtifactTimes(dir).length > 0;
      } catch {
        return false;
      }
    });
  const latest = (dir) => Math.max(0, ...inputArtifactTimes(dir));
  candidates.sort((a, b) => latest(a) - latest(b));
  return candidates.at(-1) ?? null;
}

const runDir = arg("--run") ? path.resolve(REPO, arg("--run")) : newestRunDir();

// ── Visits ──────────────────────────────────────────────────────────────────
const visits = runDir ? readJson(path.join(runDir, "visits.json"))?.visits ?? [] : [];
const visitedPaths = new Set();
const roles = new Set();
const viewports = new Set();
const visitChecks = [];
for (const visit of visits) {
  const route = surfaces.find((s) => s.path === visit.path || s.id === visit.path);
  if (route) visitedPaths.add(route.path);
  if (route && Array.isArray(visit.checks)) visitChecks.push({ path: route.path, checks: visit.checks });
  if (visit.role) roles.add(visit.role);
  if (visit.viewport) viewports.add(visit.viewport);
}

// ── Surface records from the sweep ─────────────────────────────────────────
// One JSON per surface per theme, written by e2e/flows/quality-sweep.spec.ts.
// These are what turn "a browser opened this route" into evidence.
const sweepRecords = [];
if (runDir) {
  const dir = path.join(runDir, "quality");
  if (existsSync(dir)) {
    for (const file of readdirSync(dir)) {
      if (!file.endsWith(".json")) continue;
      const record = readJson(path.join(dir, file));
      if (!record?.surface || !record?.path) continue;
      sweepRecords.push(record);
      const route = surfaces.find((s) => s.id === record.surface || s.path === record.path);
      if (route) visitedPaths.add(route.path);
      if (record.actor) roles.add(record.actor);
      for (const entry of record.viewports ?? []) {
        if (entry.viewport) viewports.add(entry.viewport);
      }
    }
  }
}

// ── Static fallback: routes a flow spec names ───────────────────────────────
// Until Phase 1's sweep writes visits.json, the only honest browser signal is
// which routes the flow suite literally navigates to. This is a static scan,
// not a run, and it never matches a dynamic route — so it is reported as its
// own line, never as "visited".
function staticNamedRoutes() {
  const dir = path.join(REPO, "e2e/flows");
  if (!existsSync(dir)) return new Set();
  const named = new Set();
  for (const file of readdirSync(dir)) {
    if (!file.endsWith(".spec.ts")) continue;
    const text = readFileSync(path.join(dir, file), "utf8");
    for (const match of text.matchAll(/\b(?:goto|authedPage|visit|open)\(\s*["'`](\/[^"'`?#$]*)/g)) {
      const route = surfaces.find((s) => s.path === match[1]);
      if (route) named.add(route.path);
    }
  }
  return named;
}
const staticPaths = staticNamedRoutes();

// ── Axe ─────────────────────────────────────────────────────────────────────
// The live run records outcomes by route; the committed baseline records
// surface ids. Both count as "this surface has an axe scan".
const axePaths = new Set();
const axeRun = runDir ? readJson(path.join(runDir, "axe-results.json")) : null;
for (const outcome of axeRun?.outcomes ?? []) {
  const route = surfaces.find(
    (s) => s.path === outcome.route || s.id === outcome.surface || s.path === `/${outcome.surface}`,
  );
  // A session-restore failure can land the audit on /login. It scanned that
  // page, not the requested surface, so neither the axe count nor the visit
  // count may claim the requested route. Evidence written before `landed`
  // existed cannot be verified, so it keeps the old behaviour.
  const normalize = (pathname) => (pathname || "/").replace(/\/$/, "") || "/";
  const landedOk = !outcome.landed || normalize(outcome.landed) === normalize(route?.path);
  if (route && landedOk) {
    axePaths.add(route.path);
    // The live audit navigated this route, so it is a browser visit even when
    // no visits.json or sweep record exists. Historical baseline entries below
    // stay out of the visit set: they record coverage, not a run.
    visitedPaths.add(route.path);
  }
}
for (const record of sweepRecords) {
  const route = surfaces.find((s) => s.id === record.surface || s.path === record.path);
  if (route && record.checks?.includes("axe")) axePaths.add(route.path);
}
const axeBaseline = readJson(path.join(REPO, "e2e/axe-baseline.json"));
for (const key of Object.keys(axeBaseline?.surfaces ?? {})) {
  const route = surfaces.find((s) => s.id === key || s.path === `/${key}` || s.path === key);
  if (route) axePaths.add(route.path);
}

// ── Layout ──────────────────────────────────────────────────────────────────
const layoutPaths = new Set();
for (const { path: visitPath, checks } of visitChecks) {
  if (checks.includes("axe")) axePaths.add(visitPath);
  if (checks.includes("layout")) layoutPaths.add(visitPath);
}
for (const record of sweepRecords) {
  const route = surfaces.find((s) => s.id === record.surface || s.path === record.path);
  if (route && record.checks?.includes("layout")) layoutPaths.add(route.path);
}
if (runDir && existsSync(runDir)) {
  for (const file of readdirSync(runDir)) {
    if (!file.startsWith("layout-") || !file.endsWith(".json")) continue;
    const data = readJson(path.join(runDir, file));
    for (const entry of data?.surfaces ?? []) {
      const route = surfaces.find(
        (s) => s.id === entry.id || s.path === entry.path || s.path === entry.surface,
      );
      if (route) layoutPaths.add(route.path);
    }
    for (const entry of data?.results ?? []) {
      const route = surfaces.find(
        (s) => s.id === entry.surface || s.path === entry.path || s.path === entry.route,
      );
      if (route) layoutPaths.add(route.path);
    }
  }
}

// ── JS/TS coverage (only when a coverage run has happened) ──────────────────
function lineCoverage(file) {
  const summary = readJson(path.join(REPO, file));
  const lines = get(summary, "total", "lines", "pct");
  return typeof lines === "number" ? lines : null;
}
const webCoverage = lineCoverage("apps/web/coverage/coverage-summary.json");
const uiCoverage = lineCoverage("packages/ui/coverage/coverage-summary.json");
function rustCoverage() {
  const data = readJson(path.join(REPO, "coverage/rust.json"));
  const percent = get(data, "data", 0, "totals", "lines", "percent");
  return typeof percent === "number" ? percent : null;
}
const rustLines = rustCoverage();

// ── Uncovered, grouped by area ──────────────────────────────────────────────
const uncovered = surfaces.filter((s) => !visitedPaths.has(s.path));
const byArea = new Map();
for (const surface of uncovered) {
  const list = byArea.get(surface.area) ?? [];
  list.push(surface.path);
  byArea.set(surface.area, list);
}

const total = surfaces.length;
const dyn = surfaces.filter((s) => s.dynamic).length;
const pct = (n) => `${((n / total) * 100).toFixed(1)}%`;
const covered = {
  total,
  dynamic: dyn,
  visited: visitedPaths.size,
  skipped: skipped.length,
  staticNamed: staticPaths.size,
  axe: axePaths.size,
  layout: layoutPaths.size,
  roles: [...roles].sort(),
  viewports: [...viewports].sort(),
  uncovered: uncovered.length,
  webLines: webCoverage,
  uiLines: uiCoverage,
  rustLines,
};

const stamp = new Date().toISOString().slice(0, 10);
const md = [
  `# Test coverage — ${stamp}`,
  "",
  runDir ? `Run artifacts: \`${path.relative(REPO, runDir)}\`` : "Run artifacts: none found (no `visits.json`, `axe-results.json` or `layout-*.json` under `design/qa-*`)",
  "",
  "| Metric | Value |",
  "|---|---|",
  `| Routes total | ${total} (${dyn} dynamic) |`,
  `| Routes visited by a browser test | ${covered.visited} (${pct(covered.visited)}) |`,
  `| Routes baselined as not visited (owner + expiry) | ${covered.skipped} (${pct(covered.skipped)}) |`,
  `| Routes named by a flow spec (static scan, not a run) | ${covered.staticNamed} (${pct(covered.staticNamed)}) |`,
  `| Routes with an axe scan | ${covered.axe} (${pct(covered.axe)}) |`,
  `| Routes with layout checks | ${covered.layout} (${pct(covered.layout)}) |`,
  `| Roles covered | ${roles.size ? [...roles].sort().join(", ") : "none recorded"} |`,
  `| Viewports covered | ${viewports.size ? [...viewports].sort().join(", ") : "none recorded"} |`,
  `| Web line coverage | ${webCoverage == null ? "no coverage run" : `${webCoverage}%`} |`,
  `| UI line coverage | ${uiCoverage == null ? "no coverage run" : `${uiCoverage}%`} |`,
  `| Rust line coverage | ${rustLines == null ? "no coverage run" : `${rustLines.toFixed(1)}%`} |`,
  "",
  ...(skipped.length === 0
    ? []
    : [
        `## Baselined as not visited (${skipped.length})`,
        "",
        ...skipped.map(
          ({ surface, skip }) =>
            `- \`${surface.path}\` — ${skip.reason} Owner: ${skip.owner}. Expires: ${skip.expires}.`,
        ),
        "",
      ]),
  `## Uncovered routes (${uncovered.length})`,
  "",
  ...[...byArea.entries()]
    .sort((a, b) => a[0].localeCompare(b[0]))
    .map(([area, paths]) => `- **${area}** (${paths.length}): ${paths.map((p) => `\`${p}\``).join(", ")}`),
  "",
];

const outFile = arg("--out", runDir ? path.join(runDir, "coverage.md") : path.join(REPO, "design/qa-quality/coverage.md"));
if (!process.argv.includes("--json")) {
  mkdirSync(path.dirname(outFile), { recursive: true });
  writeFileSync(outFile, `${md.join("\n")}\n`);
}

if (process.argv.includes("--json")) {
  console.log(JSON.stringify({ ...covered, runDir: runDir ? path.relative(REPO, runDir) : null }, null, 2));
} else {
  console.log(`Routes total: ${total} (${dyn} dynamic)`);
  console.log(`Routes visited by a browser test: ${covered.visited} (${pct(covered.visited)})`);
  console.log(`Routes named by a flow spec (static scan): ${covered.staticNamed} (${pct(covered.staticNamed)})`);
  console.log(`Routes with an axe scan: ${covered.axe} (${pct(covered.axe)})`);
  console.log(`Routes with layout checks: ${covered.layout} (${pct(covered.layout)})`);
  console.log(`Routes baselined as not visited: ${covered.skipped} (${pct(covered.skipped)})`);
  console.log(`Roles covered: ${roles.size ? [...roles].sort().join(", ") : "none recorded"}`);
  console.log(`Viewports covered: ${viewports.size ? [...viewports].sort().join(", ") : "none recorded"}`);
  console.log(`Web line coverage: ${webCoverage == null ? "no coverage run" : `${webCoverage}%`}`);
  console.log(`UI line coverage: ${uiCoverage == null ? "no coverage run" : `${uiCoverage}%`}`);
  console.log(`Rust line coverage: ${rustLines == null ? "no coverage run" : `${rustLines.toFixed(1)}%`}`);
  console.log(`Report: ${path.relative(REPO, outFile)}`);
}
