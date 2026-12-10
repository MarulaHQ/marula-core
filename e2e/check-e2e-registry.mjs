#!/usr/bin/env node
/**
 * check-e2e-registry.mjs — the gate on the two registries the suite reads.
 *
 * It answers three questions a reviewer should never have to:
 *   1. Is every quarantine entry owned, reasoned and dated, with a test that
 *      carries its tag — and has none of them expired?
 *   2. Does every spec declare exactly one known `@surface:<id>` tag, and does
 *      every surface still select at least one spec?
 *   3. Is every tracked file under the watch roots classified by the map, so a
 *      new surface cannot be silently unswept?
 *
 * Stdlib only: it runs before `pnpm install` and never needs a browser, a
 * stack or Playwright.
 *
 *   node e2e/check-e2e-registry.mjs              # gate
 *   node e2e/check-e2e-registry.mjs --self-test  # prove the failures above
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { fileURLToPath } from "node:url";
import {
  classifyPath,
  isExpired,
  quarantineTag,
  quarantineTagsInSource,
  surfaceTagsInSource,
  validateQuarantine,
  validateSurfaceMap,
} from "./helpers/suite-registry-core.cjs";
import { loadMap, readSpecSurfaces } from "./select-specs.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "..");

function readJson(file) {
  return JSON.parse(readFileSync(file, "utf8"));
}

function listSpecs(root) {
  const dir = path.join(root, "e2e", "flows");
  try {
    return readdirSync(dir).filter((name) => name.endsWith(".spec.ts")).sort();
  } catch {
    return [];
  }
}

/**
 * True only when the spec imports the shared `test` binding from the harness.
 * Importing a helper (`seedAuth`, `loginContext`) is not enough: a spec that
 * uses Playwright's own `test` beside a harness helper would bypass the
 * quarantine fixture.
 */
function importsHarnessTest(source) {
  const match = /import\s*\{([^}]*)\}\s*from\s*"\.\.\/helpers\/harness"/.exec(source);
  if (!match) return false;
  return match[1]
    .split(",")
    .map((part) => part.trim())
    .some((part) => part === "test" || /^test\s+as\s+\w+$/.test(part));
}

/**
 * Every problem with one checkout, as readable lines. `today` is injectable so
 * the self-test can age an entry without touching the clock.
 */
export function check(root = REPO, { today = new Date().toISOString().slice(0, 10), coverage = true } = {}) {
  const problems = [];
  const warnings = [];

  // ── quarantine ────────────────────────────────────────────────────────────
  const registryFile = path.join(root, "e2e", "quarantine.json");
  let entries = [];
  try {
    const verdict = validateQuarantine(readJson(registryFile), "e2e/quarantine.json");
    problems.push(...verdict.problems);
    entries = verdict.entries;
  } catch (error) {
    problems.push(`e2e/quarantine.json: ${error.message}`);
  }

  const specs = listSpecs(root);
  const specSources = new Map(specs.map((name) => [name, readFileSync(path.join(root, "e2e", "flows", name), "utf8")]));
  const tagsInSpecs = new Map(specs.map((name) => [name, quarantineTagsInSource(specSources.get(name))]));
  const knownIds = new Set(entries.map((entry) => entry.id));

  for (const entry of entries) {
    // A malformed entry already produced its problem lines; do not turn it
    // into a crash while reading the fields it may not have.
    if (typeof entry.id !== "string" || typeof entry.spec !== "string") continue;
    if (isExpired(entry, today)) {
      problems.push(
        `e2e/quarantine.json: "${entry.id}" expired on ${entry.expires} ` +
          `(owner ${entry.owner}) — fix the test, or renew the entry with a fresh reason`,
      );
    }
    const name = entry.spec.replace(/^e2e\/flows\//, "");
    if (!specs.includes(name)) {
      problems.push(`e2e/quarantine.json: "${entry.id}" names ${entry.spec}, which does not exist`);
    } else if (!tagsInSpecs.get(name).includes(entry.id)) {
      problems.push(
        `e2e/quarantine.json: "${entry.id}" is not declared by ${entry.spec} ` +
          `(add ${quarantineTag(entry.id)} to the test title)`,
      );
    }
  }
  for (const [name, ids] of tagsInSpecs) {
    for (const id of ids) {
      if (!knownIds.has(id)) {
        problems.push(`e2e/flows/${name}: has ${quarantineTag(id)}, but e2e/quarantine.json has no entry "${id}"`);
      }
    }
  }

  // ── surface tags ──────────────────────────────────────────────────────────
  let map;
  try {
    ({ map } = loadMap(root));
  } catch (error) {
    problems.push(`e2e/surface-map.json: ${error.message}`);
    return { problems, warnings, coverage: 0 };
  }
  const knownSurfaces = new Set(map.surfaces.map((surface) => surface.id));
  const usedSurfaces = new Set();

  for (const name of specs) {
    const source = specSources.get(name);
    const usesSharedTest = importsHarnessTest(source);
    const usesQuarantineTest =
      source.includes('quarantineTest as test') && source.includes('from "../helpers/quarantine"');
    if (!usesSharedTest && !usesQuarantineTest) {
      problems.push(
        `e2e/flows/${name}: neither imports the shared harness test nor uses quarantineTest, ` +
          `so a live e2e/quarantine.json entry cannot skip it`,
      );
    }
    const ids = surfaceTagsInSource(source);
    if (ids.length === 0) {
      problems.push(`e2e/flows/${name}: no @surface:<id> tag — the changed-path map cannot select it`);
      continue;
    }
    // A spec may legitimately exercise more than one surface (a ticket overlay
    // closes on Escape, the dispatch modal keeps Tab inside). Each distinct
    // declared id must be known; the selector unions the files, so a test is
    // selected when any of its surfaces is touched.
    for (const id of ids) {
      if (!knownSurfaces.has(id)) {
        problems.push(`e2e/flows/${name}: @surface:${id} is not a surface in e2e/surface-map.json`);
      } else {
        usedSurfaces.add(id);
      }
    }
  }
  for (const surface of map.surfaces) {
    if (!usedSurfaces.has(surface.id)) {
      problems.push(
        `e2e/surface-map.json: surface "${surface.id}" is not declared by any spec — ` +
          `tag a spec @surface:${surface.id} or remove the surface`,
      );
    }
  }

  // ── coverage of the watched tree ──────────────────────────────────────────
  let checked = 0;
  if (coverage) {
    let tracked = [];
    try {
      tracked = execFileSync("git", ["-C", root, "ls-files", "-z"], { encoding: "utf8" }).split("\0").filter(Boolean);
    } catch {
      warnings.push("coverage: not a git checkout, so the watched tree was not enumerated");
    }
    for (const file of tracked) {
      const verdict = classifyPath(file, map);
      if (verdict.kind === "ignored") continue;
      checked += 1;
      if (verdict.kind === "unclassified") {
        problems.push(
          `e2e/surface-map.json: ${file} is under a watch root but matches no surface ` +
            `(add it to a surface, or to shared.paths when it reaches every surface)`,
        );
      }
    }
  }

  return { problems, warnings, coverage: checked };
}

function selfTest() {
  const root = mkdtempSync(path.join(tmpdir(), "e2e-registry-"));
  const specsDir = path.join(root, "e2e", "flows");
  const appDir = path.join(root, "apps", "web", "app", "tickets");
  mkdirSync(specsDir, { recursive: true });
  mkdirSync(appDir, { recursive: true });
  writeFileSync(path.join(appDir, "page.tsx"), "export default function Page() { return null; }\n");
  writeFileSync(path.join(root, "e2e", "flows", "one.spec.ts"), 'import { test } from "../helpers/harness";\ntest("one @surface:tickets @quarantine:known", () => {});\n');
  const map = {
    watch: { roots: ["apps/web/**", "e2e/flows/**"] },
    shared: { paths: ["apps/web/lib/**"] },
    surfaces: [{ id: "tickets", description: "tickets", paths: ["apps/web/app/tickets/**"] }],
  };
  const registry = {
    entries: [{ id: "known", spec: "e2e/flows/one.spec.ts", owner: "e2e-flows", reason: "r", expires: "2099-01-01" }],
  };
  writeFileSync(path.join(root, "e2e", "surface-map.json"), JSON.stringify(map));
  writeFileSync(path.join(root, "e2e", "quarantine.json"), JSON.stringify(registry));

  execFileSync("git", ["-C", root, "init", "-q"]);
  execFileSync("git", ["-C", root, "add", "."]);

  const cases = [];
  const run = (label, mutate, expected) => {
    const snapshot = {
      registry: readFileSync(path.join(root, "e2e", "quarantine.json"), "utf8"),
      map: readFileSync(path.join(root, "e2e", "surface-map.json"), "utf8"),
    };
    mutate();
    const result = check(root);
    cases.push({ label, ok: result.problems.some((p) => p.includes(expected)), problems: result.problems });
    writeFileSync(path.join(root, "e2e", "quarantine.json"), snapshot.registry);
    writeFileSync(path.join(root, "e2e", "surface-map.json"), snapshot.map);
  };

  cases.push({ label: "a valid tree passes", ok: check(root).problems.length === 0, problems: check(root).problems });

  run("an entry with no owner fails", () => {
    writeFileSync(
      path.join(root, "e2e", "quarantine.json"),
      JSON.stringify({ entries: [{ ...registry.entries[0], owner: "" }] }),
    );
  }, '"owner" is required');

  run("an expired entry fails", () => {
    writeFileSync(
      path.join(root, "e2e", "quarantine.json"),
      JSON.stringify({ entries: [{ ...registry.entries[0], expires: "2020-01-01" }] }),
    );
  }, "expired on 2020-01-01");

  run("a registry entry the spec does not declare fails", () => {
    writeFileSync(
      path.join(root, "e2e", "quarantine.json"),
      JSON.stringify({ entries: [{ ...registry.entries[0], id: "other" }] }),
    );
  }, "is not declared by");

  run("a quarantine tag with no entry fails", () => {
    writeFileSync(path.join(root, "e2e", "quarantine.json"), JSON.stringify({ entries: [] }));
  }, 'has @quarantine:known, but e2e/quarantine.json has no entry "known"');

  run("a spec with no surface tag fails", () => {
    writeFileSync(path.join(specsDir, "two.spec.ts"), 'test("two", () => {});\n');
  }, "no @surface:<id> tag");
  rmSync(path.join(specsDir, "two.spec.ts"), { force: true });

  run("a spec that bypasses the quarantine hook fails", () => {
    writeFileSync(path.join(specsDir, "two.spec.ts"), 'import { test } from "@playwright/test";\ntest("two @surface:tickets", () => {});\n');
  }, "cannot skip it");
  rmSync(path.join(specsDir, "two.spec.ts"), { force: true });

  run("a spec that imports a harness helper but not its test fails", () => {
    writeFileSync(
      path.join(specsDir, "two.spec.ts"),
      'import { test } from "@playwright/test";\nimport { seedAuth } from "../helpers/harness";\ntest("two @surface:tickets", () => {});\n',
    );
  }, "cannot skip it");
  rmSync(path.join(specsDir, "two.spec.ts"), { force: true });

  run("a malformed entry is reported without crashing", () => {
    writeFileSync(
      path.join(root, "e2e", "quarantine.json"),
      JSON.stringify({ entries: [{ id: "known", owner: "x", reason: "r", expires: "2099-01-01", spec: 123 }] }),
    );
  }, '"spec" must be');

  run("an unknown surface tag fails", () => {
    writeFileSync(path.join(specsDir, "two.spec.ts"), 'test("two @surface:ghost", () => {});\n');
  }, "@surface:ghost is not a surface");
  rmSync(path.join(specsDir, "two.spec.ts"), { force: true });

  run("an unclassified watched path fails", () => {
    mkdirSync(path.join(root, "apps", "web", "app", "new-surface"), { recursive: true });
    writeFileSync(path.join(root, "apps", "web", "app", "new-surface", "page.tsx"), "export default () => null;\n");
    execFileSync("git", ["-C", root, "add", "."]);
  }, "matches no surface");
  rmSync(path.join(root, "apps", "web", "app", "new-surface"), { recursive: true, force: true });

  run("an unused surface fails", () => {
    writeFileSync(
      path.join(root, "e2e", "surface-map.json"),
      JSON.stringify({ ...map, surfaces: [...map.surfaces, { id: "ghost", description: "g", paths: ["apps/web/app/ghost/**"] }] }),
    );
  }, 'surface "ghost" is not declared by any spec');

  for (const item of cases) {
    console.log(`${item.ok ? "ok" : "FAIL"} — ${item.label}`);
    if (!item.ok) console.log(`  problems: ${item.problems.join(" | ")}`);
  }
  rmSync(root, { recursive: true, force: true });
  const failed = cases.filter((item) => !item.ok).length;
  console.log(failed === 0 ? `[self-test] ${cases.length} passed` : `[self-test] ${failed} failed`);
  return failed === 0 ? 0 : 1;
}

function main() {
  const args = process.argv.slice(2);
  if (args.includes("--self-test")) return selfTest();
  const result = check(REPO);
  for (const warning of result.warnings) console.warn(`[registry] warn: ${warning}`);
  for (const problem of result.problems) console.error(`[registry] ${problem}`);
  if (result.problems.length > 0) {
    console.error(`[registry] FAIL — ${result.problems.length} problem(s)`);
    return 1;
  }
  const quarantine = readJson(path.join(REPO, "e2e", "quarantine.json")).entries.length;
  console.log(
    `[registry] PASS — ${quarantine} quarantined, ` +
      `${readSpecSurfaces(REPO).specs.length} specs tagged, ${result.coverage} watched files classified`,
  );
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
