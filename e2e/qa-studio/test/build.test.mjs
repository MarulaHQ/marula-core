// The builder is verifiable with no stack: a small committed evidence fixture
// (JSON only, no screenshots) is copied to a temp directory, the test creates
// the capture files that fixture names, and the generated HTML is checked for
// the filters, the findings and the links between them.
//
// Run: node --test e2e/qa-studio/test/build.test.mjs

import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { buildModel, readCharters, readEvidence, readTourIds, renderPack, renderWalk, selectSurfaces, writePack } from "../lib.mjs";

const REPO = path.resolve(import.meta.dirname, "..", "..", "..");
const FIXTURE = path.join(import.meta.dirname, "..", "fixtures", "evidence");
/** A 1x1 transparent PNG; the fixture manifest only needs a real file to link. */
const PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
  "base64",
);

function prepareRun() {
  const dir = mkdtempSync(path.join(tmpdir(), "qa-studio-"));
  cpSync(FIXTURE, dir, { recursive: true });
  // Three of the four manifest entries exist; the billing one is deliberately
  // absent so the builder proves it reports a hole instead of linking nothing.
  for (const file of [
    "captures/approvals/owner-light-1440x900.png",
    "captures/approvals/owner-dark-1440x900.png",
    "captures/approvals/owner-light-390x844.png",
  ]) {
    const target = path.join(dir, file);
    mkdirSync(path.dirname(target), { recursive: true });
    writeFileSync(target, PNG);
  }
  return dir;
}

function packData(html) {
  const match = /<script type="application\/json" id="pack-data">([\s\S]*?)<\/script>/.exec(html);
  assert.ok(match, "the page carries its data for the compare grid");
  return JSON.parse(match[1]);
}

test("the pack carries the filters, the findings and the links between them", () => {
  const dir = prepareRun();
  try {
    const evidence = readEvidence({ repo: REPO, out: dir });
    const model = buildModel(evidence, { repo: REPO, out: dir });
    const html = renderPack(model);

    for (const id of ["filter-surface", "filter-role", "filter-width", "filter-theme", "filter-severity", "filter-search"]) {
      assert.ok(html.includes(`id="${id}"`), `filter ${id} is present`);
    }
    for (const attribute of ["data-surface", "data-role", "data-width", "data-theme", "data-severity", "data-search"]) {
      assert.ok(html.includes(attribute), `cells carry ${attribute} for the filters`);
    }
    assert.match(html, /<option value="390x844">390x844<\/option>/, "widths come from the cells");
    assert.match(html, /<option value="technician">technician<\/option>/, "roles come from the cells");
    assert.match(html, /<option value="dark">dark<\/option>/, "themes come from the cells");

    // The finding's surface, selector and measured amount.
    assert.ok(html.includes("the page scrolls sideways by 12px"));
    assert.match(html, /<code>html<\/code>/);
    assert.ok(html.includes("20×20px is below the 24px minimum at 390px"));
    assert.ok(html.includes("technician billing shows INV-1001"));
    assert.ok(html.includes("technician sees receive but /me does not grant stock:write"));
    assert.ok(html.includes("technician rail is /today, /tickets"));

    // A finding links to its cell, and the cell links to the relative capture.
    assert.ok(html.includes('id="cell-approvals-owner-light-1440x900"'));
    assert.ok(html.includes('href="#cell-approvals-owner-light-1440x900"'));
    assert.ok(html.includes('href="captures/approvals/owner-light-1440x900.png"'));
    assert.ok(html.includes('src="captures/approvals/owner-light-1440x900.png"'));

    // A capture that landed on the login page is flagged, not presented as the
    // surface.
    assert.ok(html.includes("landed on the login page: the session was lost"));

    // A manifest entry whose file is missing is a reported hole, not a broken
    // image and not a silent omission.
    assert.ok(html.includes("capture listed but missing on disk"));
    assert.ok(html.includes("No capture for this cell."));
    assert.ok(html.includes("Timeout 30000ms exceeded"), "the failure reason reaches the cell");

    // Filters route a role finding to the route's surface and a rail finding to
    // the app shell (the inventory's root surface).
    assert.ok(html.includes('id="cell-billing-technician-light-1440x900"'));
    assert.ok(html.includes('id="cell-root-technician-light-1440x900"'));

    // The collection panel names the collector exits rather than hiding a red
    // sweep: its findings are the pack's content.
    assert.ok(html.includes("pnpm run e2e:quality"));
    assert.ok(html.includes("exit 1"));

    const data = packData(html);
    assert.equal(data.cells.length, model.cells.length);
    assert.ok(data.surfaces.some((surface) => surface.id === "approvals"));
    assert.ok(data.cells.some((cell) => cell.shot === "captures/approvals/owner-light-1440x900.png"));

    // Stats are the reviewer's first read.
    assert.equal(model.stats.findings, 6);
    assert.equal(model.stats.errors, 4);
    assert.equal(model.stats.warnings, 2);
    assert.equal(model.stats.captured, 3);
    assert.ok(model.warnings.some((warning) => warning.includes("billing/technician-light-1440x900.png")));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("writePack writes the page, the JSON and the walk sheet", () => {
  const dir = prepareRun();
  try {
    const model = buildModel(readEvidence({ repo: REPO, out: dir }), { repo: REPO, out: dir });
    const files = writePack(model, { repo: REPO });
    assert.ok(existsSync(files.htmlFile));
    assert.ok(existsSync(files.jsonFile));
    assert.ok(existsSync(files.walkFile));
    const walk = readFileSync(files.walkFile, "utf8");
    assert.match(walk, /## Verdict format/);
    assert.match(walk, /## Charters/);
    assert.match(walk, /## Worst cells/);
    assert.ok(walk.includes("cell-approvals-owner-light-1440x900"));
    assert.ok(walk.includes("pack.html"));
    const json = JSON.parse(readFileSync(files.jsonFile, "utf8"));
    assert.equal(json.stats.findings, 6);
    assert.ok(renderWalk(model, readCharters(REPO)).includes("verdict.md"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the one command builds a pack from existing evidence with no stack", () => {
  const dir = prepareRun();
  try {
    const result = spawnSync(
      process.execPath,
      [path.join(REPO, "e2e/qa-studio/build.mjs"), "--out", dir, "--skip-collect", "--skip-capture"],
      { cwd: REPO, encoding: "utf8" },
    );
    assert.equal(result.status, 0, result.stderr || result.stdout);
    assert.ok(existsSync(path.join(dir, "pack.html")));
    assert.match(result.stdout, /pack ready/);
    assert.match(result.stdout, /6 findings: 4 errors/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the command refuses to write a pack inside the repository", () => {
  const result = spawnSync(
    process.execPath,
    [
      path.join(REPO, "e2e/qa-studio/build.mjs"),
      "--out",
      path.join("e2e", "qa-studio", "fixtures", "refused-output"),
      "--skip-collect",
      "--skip-capture",
    ],
    { cwd: REPO, encoding: "utf8" },
  );
  assert.equal(result.status, 1);
  assert.match(result.stderr, /refusing to write a pack inside the repository/);
  assert.ok(!existsSync(path.join(REPO, "e2e/qa-studio/fixtures/refused-output")));
});

test("an empty evidence directory is a hole, not a clean pack", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "qa-studio-empty-"));
  try {
    const result = spawnSync(
      process.execPath,
      [path.join(REPO, "e2e/qa-studio/build.mjs"), "--out", dir, "--skip-collect", "--skip-capture"],
      { cwd: REPO, encoding: "utf8" },
    );
    assert.equal(result.status, 1);
    assert.match(result.stderr, /the pack is empty/);
    assert.ok(existsSync(path.join(dir, "pack.html")), "the page is still written so the warning can be read");
    assert.match(readFileSync(path.join(dir, "pack.html"), "utf8"), /no captures\.json/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the surface spec selects what it says", () => {
  const inventory = JSON.parse(
    readFileSync(path.join(REPO, "e2e/quality/surface-inventory.json"), "utf8"),
  ).surfaces;
  const critical = selectSurfaces(inventory, "critical");
  const all = selectSurfaces(inventory, "all");
  const staticCount = inventory.filter((surface) => !surface.dynamic).length;

  // The bug a real run exposed: `all` used to select the critical set.
  assert.equal(all.surfaces.length, staticCount, "all selects every static surface");
  assert.ok(
    all.surfaces.length > critical.surfaces.length * 3,
    `all (${all.surfaces.length}) must be much wider than critical (${critical.surfaces.length})`,
  );
  assert.ok(critical.surfaces.every((surface) => surface.critical));
  assert.ok(all.surfaces.some((surface) => !surface.critical));
  assert.ok(all.surfaces.every((surface) => !surface.dynamic));

  const picked = selectSurfaces(inventory, "billing,/stock");
  assert.deepEqual(picked.surfaces.map((surface) => surface.id).sort(), ["billing", "stock"]);

  const unresolved = selectSurfaces(inventory, "tickets-id");
  assert.equal(unresolved.surfaces.length, 0);
  assert.match(unresolved.skipped[0].reason, /dynamic route/);

  const resolved = selectSurfaces(inventory, "tickets-id", { "tickets-id": "/tickets/abc" });
  assert.equal(resolved.surfaces[0].path, "/tickets/abc");
  assert.equal(resolved.surfaces[0].inventoryPath, "/tickets/[id]");

  const token = selectSurfaces(inventory, "s-token", { "s-token": "/s/raw-token" });
  assert.equal(token.surfaces.length, 0, "a one-time token never reaches evidence");
  assert.match(token.skipped[0].reason, /token surface/);
});

test("the tour list the capture pass seeds still parses from the app source", () => {
  const ids = readTourIds(REPO);
  assert.ok(ids.length > 10, `expected the shipped tours, found ${ids.join(", ")}`);
  assert.equal(new Set(ids).size, ids.length, "no duplicate tour id");
});

test("the shipped charters are found and titled", () => {
  const charters = readCharters(REPO);
  assert.ok(charters.length >= 5, `expected the studio charters, found ${charters.length}`);
  for (const charter of charters) {
    assert.ok(charter.title.length > 0, `${charter.file} has a title`);
    assert.ok(existsSync(path.join(REPO, "docs/qa/charters", charter.file)));
  }
});
