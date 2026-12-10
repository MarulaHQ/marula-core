#!/usr/bin/env node
/**
 * select-specs.mjs — which Playwright specs a diff should run.
 *
 * A changed path is matched against the globs in `e2e/surface-map.json`; each
 * surface names the specs that carry its `@surface:<id>` tag. A path under the
 * watch roots that matches no surface is printed as UNCLASSIFIED and the exit
 * code is 2: the selector returns the whole suite so nothing is silently
 * unswept, but the run is visibly not the targeted one until the map learns
 * the new path (or `--allow-unclassified` accepts the fallback).
 *
 * Usage:
 *   node e2e/select-specs.mjs --base origin/main          # specs for a branch diff
 *   node e2e/select-specs.mjs --paths apps/web/app/tickets/page.tsx
 *   node e2e/select-specs.mjs --all                       # every spec
 *   node e2e/select-specs.mjs --base main --format args    # one shell argument
 *   node e2e/select-specs.mjs --cov
 *   node e2e/select-specs.mjs --self-test
 *
 * Exit: 0 selected · 2 unclassified path(s) (fallback printed) · 1 usage/config
 */
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";
import * as path from "node:path";
import { fileURLToPath } from "node:url";
import {
  classifyPath,
  selectSpecs,
  surfaceTagsInSource,
  validateSurfaceMap,
} from "./helpers/suite-registry-core.cjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "..");

function git(args) {
  return execFileSync("git", ["-C", REPO, ...args], { encoding: "utf8" });
}

function parseArgs(argv) {
  const options = { base: "", paths: [], all: false, format: "lines", allowUnclassified: false, coverage: false, selfTest: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--base") options.base = argv[(i += 1)] || "";
    else if (arg === "--paths") {
      while (argv[i + 1] && !argv[i + 1].startsWith("--")) options.paths.push(argv[(i += 1)]);
    } else if (arg === "--all") options.all = true;
    else if (arg === "--format") {
      const value = argv[i + 1];
      if (!value || value.startsWith("--")) throw new Error("--format needs a value: lines, args or json");
      options.format = value;
      i += 1;
    }
    else if (arg === "--allow-unclassified") options.allowUnclassified = true;
    else if (arg === "--cov" || arg === "--coverage") options.coverage = true;
    else if (arg === "--self-test") options.selfTest = true;
    else if (arg === "--help" || arg === "-h") options.help = true;
    else throw new Error(`unknown argument: ${arg}`);
  }
  if (!["lines", "args", "json"].includes(options.format)) {
    throw new Error(`--format must be lines, args or json (got "${options.format}")`);
  }
  return options;
}

/** Load and validate the committed map; a bad map is a configuration error. */
export function loadMap(root = REPO) {
  const file = path.join(root, "e2e", "surface-map.json");
  const parsed = JSON.parse(readFileSync(file, "utf8"));
  const verdict = validateSurfaceMap(parsed, "e2e/surface-map.json");
  if (!verdict.ok) throw new Error(`invalid surface map:\n  ${verdict.problems.join("\n  ")}`);
  return { map: { ...parsed, shared: verdict.shared, surfaces: verdict.surfaces }, file };
}

/** Every spec under e2e/flows and the surface ids it declares. */
export function readSpecSurfaces(root = REPO) {
  const dir = path.join(root, "e2e", "flows");
  const specs = [];
  const specsBySurface = {};
  for (const name of readdirSync(dir).sort()) {
    if (!name.endsWith(".spec.ts")) continue;
    const rel = `e2e/flows/${name}`;
    const ids = surfaceTagsInSource(readFileSync(path.join(dir, name), "utf8"));
    specs.push(rel);
    for (const id of ids) (specsBySurface[id] ??= []).push(rel);
  }
  return { specs, specsBySurface };
}

function changedPathsFromGit(base) {
  // A ref, not an option: `--base --output=...` would otherwise reach `git
  // diff` as a flag. The selector is developer-run, but the shape is cheap to
  // refuse. `--no-renames` reports the old path and the new one as a delete
  // plus an add, so a file moved out of a surface still selects that surface.
  // `-z` keeps a path with a newline intact.
  if (!base || base.startsWith("-")) {
    throw new Error("--base <ref> is required when --paths is not given, and must not start with '-'");
  }
  return git(["diff", "--name-only", "--no-renames", "-z", `${base}...HEAD`])
    .split("\0")
    .filter(Boolean);
}

/** Tracked files under the map's watch roots, for the coverage check. */
function watchedFiles(map) {
  const tracked = git(["ls-files", "-z"]).split("\0").filter(Boolean);
  return tracked.filter((file) => {
    const verdict = classifyPath(file, map);
    return verdict.kind !== "ignored";
  });
}

function emit(selection, format) {
  if (format === "json") {
    console.log(JSON.stringify(selection, null, 2));
    return;
  }
  if (format === "args") {
    console.log(selection.specs.join(" "));
    return;
  }
  for (const spec of selection.specs) console.log(spec);
}

function report(selection, { allowUnclassified }) {
  // stdout is the selection alone, so `--format args` composes in a command
  // substitution. The human-facing line goes to stderr with the warnings.
  if (selection.shared) {
    console.error(`[select-specs] a shared path changed: the whole suite (${selection.specs.length} specs)`);
  } else if (selection.surfaces.length > 0) {
    console.error(`[select-specs] surfaces: ${selection.surfaces.join(", ")} → ${selection.specs.length} specs`);
  }
  if (selection.unclassified.length === 0) return 0;
  for (const file of selection.unclassified) {
    console.error(
      `[select-specs] UNCLASSIFIED ${file} — add it to a surface in e2e/surface-map.json, ` +
        `or to shared.paths when it reaches every surface.`,
    );
  }
  if (allowUnclassified) {
    console.error(`[select-specs] --allow-unclassified: running the whole suite instead`);
    return 0;
  }
  console.error('[select-specs] refusing the targeted selection; the whole suite was printed above');
  return 2;
}

function coverage() {
  const { map } = loadMap();
  const files = watchedFiles(map);
  const unclassified = files.filter((file) => classifyPath(file, map).kind === "unclassified");
  for (const file of unclassified) {
    console.error(`UNCLASSIFIED ${file} — no surface in e2e/surface-map.json matches it`);
  }
  console.log(`[select-specs] ${files.length} watched files, ${unclassified.length} unclassified`);
  return unclassified.length === 0 ? 0 : 2;
}

function selfTest() {
  const map = {
    watch: { roots: ["apps/web/**"] },
    shared: { paths: ["apps/web/lib/**"] },
    surfaces: [
      { id: "tickets", description: "tickets", paths: ["apps/web/app/tickets/**", "apps/web/app/today/**"] },
      { id: "auth", description: "auth", paths: ["apps/web/app/login/**"] },
      { id: "scheduling", description: "scheduling", paths: ["apps/web/app/today/**"] },
      { id: "sweep", description: "suite", paths: [], crossCutting: true },
    ],
  };
  const specsBySurface = {
    tickets: ["e2e/flows/a.spec.ts", "e2e/flows/b.spec.ts"],
    auth: ["e2e/flows/c.spec.ts"],
    scheduling: ["e2e/flows/e.spec.ts"],
    sweep: ["e2e/flows/d.spec.ts"],
  };
  const allSpecs = [
    "e2e/flows/a.spec.ts",
    "e2e/flows/b.spec.ts",
    "e2e/flows/c.spec.ts",
    "e2e/flows/d.spec.ts",
    "e2e/flows/e.spec.ts",
  ];
  const cases = [];
  const check = (label, actual, expected) => {
    const ok = JSON.stringify(actual) === JSON.stringify(expected);
    cases.push({ label, ok, actual, expected });
  };

  check(
    "a tickets path selects the tickets specs",
    selectSpecs(["apps/web/app/tickets/page.tsx"], map, specsBySurface, allSpecs).specs,
    ["e2e/flows/a.spec.ts", "e2e/flows/b.spec.ts"],
  );
  check(
    "a path matching two surfaces selects the union",
    selectSpecs(["apps/web/app/today/page.tsx"], map, specsBySurface, allSpecs).specs,
    ["e2e/flows/a.spec.ts", "e2e/flows/b.spec.ts", "e2e/flows/e.spec.ts"],
  );
  check(
    "a shared path selects the whole suite",
    selectSpecs(["apps/web/lib/api.tsx"], map, specsBySurface, allSpecs).specs,
    allSpecs,
  );
  check(
    "a changed spec selects itself",
    selectSpecs(["e2e/flows/c.spec.ts"], map, specsBySurface, allSpecs).specs,
    ["e2e/flows/c.spec.ts"],
  );
  check(
    "a deleted spec is not selected",
    selectSpecs(["e2e/flows/gone.spec.ts"], map, specsBySurface, allSpecs).specs,
    [],
  );
  const unknown = selectSpecs(["apps/web/app/not-mapped/page.tsx"], map, specsBySurface, allSpecs);
  check("an unclassified path is named", unknown.unclassified, ["apps/web/app/not-mapped/page.tsx"]);
  check("an unclassified path falls back to the whole suite", unknown.specs, allSpecs);
  check(
    "a path outside the watch roots is ignored",
    selectSpecs(["crates/core-api/src/lib.rs"], map, specsBySurface, allSpecs).specs,
    [],
  );
  check("a surface with no paths must be cross-cutting", validateSurfaceMap({
    watch: { roots: ["apps/web/**"] },
    shared: { paths: ["apps/web/lib/**"] },
    surfaces: [{ id: "sweep", description: "s", paths: [] }],
  }).ok, false);
  check("a non-array paths value fails without throwing", validateSurfaceMap({
    watch: { roots: ["apps/web/**"] },
    shared: { paths: ["apps/web/lib/**"] },
    surfaces: [{ id: "x", description: "x", paths: "apps/web/app/x/**" }],
  }).ok, false);
  check("a non-string watch root fails", validateSurfaceMap({
    watch: { roots: [123] },
    shared: { paths: ["apps/web/lib/**"] },
    surfaces: [],
  }).ok, false);
  check("a non-string shared path fails", validateSurfaceMap({
    watch: { roots: ["apps/web/**"] },
    shared: { paths: [null] },
    surfaces: [],
  }).ok, false);
  check("a valid map passes", validateSurfaceMap(map).ok, true);

  for (const item of cases) {
    console.log(`${item.ok ? "ok" : "FAIL"} — ${item.label}`);
    if (!item.ok) console.log(`  actual:   ${JSON.stringify(item.actual)}\n  expected: ${JSON.stringify(item.expected)}`);
  }
  const failed = cases.filter((item) => !item.ok).length;
  console.log(failed === 0 ? `[self-test] ${cases.length} passed` : `[self-test] ${failed} failed`);
  return failed === 0 ? 0 : 1;
}

function main() {
  let options;
  try {
    options = parseArgs(process.argv.slice(2));
  } catch (error) {
    console.error(`[select-specs] ${error.message}`);
    return 1;
  }
  if (options.help) {
    console.log(readFileSync(fileURLToPath(import.meta.url), "utf8").split("*/")[0]);
    return 0;
  }
  if (options.selfTest) return selfTest();
  if (options.coverage) return coverage();

  let changed;
  try {
    changed = options.all ? [] : options.paths.length > 0 ? options.paths : changedPathsFromGit(options.base);
  } catch (error) {
    console.error(`[select-specs] ${error.message}`);
    return 1;
  }
  const { map } = loadMap();
  const { specs, specsBySurface } = readSpecSurfaces();
  const selection = options.all
    ? { specs, selectedSpecs: specs, surfaces: [], unclassified: [], shared: false }
    : selectSpecs(changed, map, specsBySurface, specs);
  const code = report(selection, options);
  emit(selection, options.format);
  return code;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
