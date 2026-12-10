// The QA studio pack: one static page that shows captures and collector
// findings for one run.
//
// The collectors already judge. This module never re-measures a page: it reads
// what the breadth sweep, the account matrix and the affordance probe wrote,
// joins those findings to the screenshots the capture pass took, and renders a
// single HTML file with the JSON inlined so `open pack.html` needs no server.
//
// Everything here is pure or filesystem-read only, so the fixture test can
// exercise the whole builder without a stack, a browser or a capture.

import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import * as path from "node:path";

/** The order a review walks roles in: who has the most to who has the least. */
export const ROLE_ORDER = [
  "owner",
  "admin",
  "dispatcher",
  "technician",
  "senior_tech",
  "bookkeeper",
  "auditor",
  "read_only",
  "portal",
  "public",
];

const THEME_ORDER = ["light", "dark", "sand"];

/** Cell width keys are `1440x900`, the shape both collectors write. */
function widthRank(width) {
  const match = /^(\d+)x(\d+)$/.exec(String(width));
  return match ? Number(match[1]) * 10_000 + Number(match[2]) : Number.MAX_SAFE_INTEGER;
}

export function slug(value) {
  return String(value ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 120);
}

export function escapeHtml(value) {
  return String(value ?? "").replace(
    /[&<>"']/g,
    (char) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char],
  );
}

/** JSON is safe inside <script type="application/json"> once `<` is escaped. */
function jsonForScript(value) {
  return JSON.stringify(value)
    .replace(/</g, "\\u003c")
    .replace(/\u2028/g, "\\u2028")
    .replace(/\u2029/g, "\\u2029");
}

export function readJson(file, fallback = null) {
  try {
    return JSON.parse(readFileSync(file, "utf8"));
  } catch {
    return fallback;
  }
}

/**
 * The tour ids seeded into localStorage so an auto-start tour does not sit
 * over a capture. The list is authored as data in the web app; a plain node
 * script cannot import the TypeScript, so it reads the literal `id:` lines
 * inside the exported TOURS array. The fixture test fails when this stops
 * finding them, so a move is caught before a capture is reviewed with a tour
 * covering the page.
 */
export function readTourIds(repo) {
  const file = path.join(repo, "apps/web/lib/tours/tours.ts");
  let text = "";
  try {
    text = readFileSync(file, "utf8");
  } catch {
    return [];
  }
  const start = text.indexOf("export const TOURS");
  if (start < 0) return [];
  const end = text.indexOf("\n];", start);
  const block = text.slice(start, end < 0 ? text.length : end);
  const ids = [];
  for (const match of block.matchAll(/^\s*id:\s*"([^"]+)",\s*$/gm)) ids.push(match[1]);
  return ids;
}

/** The stack env script writes E2E_API_URL / E2E_WEB_URL here. */
export function readStackEnv(repo) {
  const file = path.join(repo, "e2e", ".e2e-stack.env");
  const env = {};
  try {
    for (const line of readFileSync(file, "utf8").split("\n")) {
      const match = /^([A-Z0-9_]+)=(.*)$/.exec(line.trim());
      if (match) env[match[1]] = match[2];
    }
  } catch {
    // No stack file: the caller falls back to the historical defaults.
  }
  return env;
}

export function stackUrls(repo) {
  const env = readStackEnv(repo);
  return {
    apiUrl: (env.E2E_API_URL ?? process.env.E2E_API_URL ?? "http://localhost:8080").replace(/\/+$/, ""),
    webUrl: (env.E2E_WEB_URL ?? process.env.E2E_WEB_URL ?? "http://localhost:3000").replace(/\/+$/, ""),
    runId: (env.MARULA_RUN_ID ?? process.env.MARULA_RUN_ID ?? "").trim(),
  };
}

/**
 * The sweep's baseline key (e2e/quality/findings.ts) rebuilt here because the
 * baseline is plain JSON and this script is plain node. An axe finding adds
 * its rule id; the pre-rule key still matches, so an entry written before the
 * discriminator existed still reads as known.
 */
function baselineKeys(surface, theme, viewport, finding) {
  const base = `${surface}|${theme}|${viewport}|${finding.check}|${finding.selector}`;
  const rule = finding.check === "axe-critical" ? finding.detail?.rule : "";
  return typeof rule === "string" && rule.length > 0 ? [`${base}|${rule}`, base] : [base];
}

function valueOr(value, fallback) {
  return value === undefined || value === null || value === "" ? fallback : value;
}

/**
 * Read the evidence directory. Nothing here judges a page: a missing file is a
 * warning, never a crash, because a pack built from a partial run is still
 * more useful than no pack.
 */
export function readEvidence({ repo, out }) {
  const warnings = [];
  const surfacesFile = path.join(repo, "e2e/quality/surface-inventory.json");
  const inventory = readJson(surfacesFile);
  if (!inventory?.surfaces?.length) {
    throw new Error(`qa-studio: cannot read the surface inventory at ${surfacesFile}`);
  }

  const qualityDir = path.join(out, "quality");
  const sweepRecords = [];
  const roleRecords = [];
  let affordance = null;
  let qualityFiles = [];
  if (existsSync(qualityDir)) {
    qualityFiles = readdirSync(qualityDir).filter((name) => name.endsWith(".json")).sort();
    for (const name of qualityFiles) {
      const file = path.join(qualityDir, name);
      const record = readJson(file);
      if (record === null) {
        warnings.push(`unreadable record: quality/${name}`);
        continue;
      }
      if (name.startsWith("roles-")) {
        roleRecords.push(record);
      } else if (name === "affordance-parity.json") {
        affordance = record;
      } else if (record?.surface && record?.path) {
        sweepRecords.push(record);
      } else {
        warnings.push(`unrecognised record: quality/${name}`);
      }
    }
  } else {
    warnings.push(`no quality/ directory under the pack at ${out}`);
  }

  const capturesFile = path.join(out, "captures.json");
  const captures = readJson(capturesFile);
  if (captures === null && !existsSync(capturesFile)) {
    warnings.push("no captures.json: this pack lists collector findings without screenshots");
  } else if (captures === null) {
    warnings.push("captures.json is not valid JSON: screenshots cannot be matched to cells");
  }

  const collect = readJson(path.join(out, "collect.json"));
  const baseline = readJson(path.join(repo, "e2e/quality/baseline.json"));

  return {
    out,
    repo,
    surfaces: inventory.surfaces,
    sweepRecords,
    roleRecords,
    affordance,
    captures: captures?.shots ? captures : { shots: [], skipped: [], failures: [] },
    collect,
    baseline: baseline?.entries ?? {},
    qualityFiles,
    warnings,
  };
}

/** Resolve a route (or `route:control`) to an inventory surface. */
function surfaceForRoute(surfacesByPath, route) {
  const raw = String(route ?? "").split(":")[0].split("?")[0].split("#")[0];
  if (raw.length === 0) return null;
  const candidates = [raw, raw.replace(/\/$/, "") || "/", `${raw.replace(/\/$/, "")}/`];
  for (const candidate of candidates) {
    const surface = surfacesByPath.get(candidate);
    if (surface) return surface;
  }
  return null;
}

/**
 * Which surfaces a capture pass opens.
 *
 *   critical  the inventory's critical static surfaces
 *   all       every static surface
 *   a list    ids or paths
 *
 * A dynamic route needs a concrete path (a record id the pack cannot invent),
 * so it is skipped with a reason unless `--resolved` supplies one. A one-time
 * token surface never reaches evidence, resolved or not.
 *
 * Pure and exported so the fixture test can prove `all` is not `critical`.
 */
export function selectSurfaces(inventory, spec, resolved = {}) {
  const byId = new Map(inventory.map((surface) => [surface.id, surface]));
  const byPath = new Map(inventory.map((surface) => [surface.path, surface]));
  const every = spec === "all";
  const critical = spec === "critical";
  const wanted = every || critical ? null : String(spec ?? "").split(",").map((entry) => entry.trim()).filter(Boolean);
  const picked = [];
  const skipped = [];
  for (const surface of inventory) {
    const selected = every ? true : critical ? surface.critical : wanted.some((entry) => entry === surface.id || entry === surface.path);
    if (!selected) continue;
    if (surface.dynamic) {
      const concrete = resolved?.[surface.id];
      if (typeof concrete !== "string" || concrete.length === 0) {
        skipped.push({
          surface: surface.id,
          reason: "dynamic route: the pack cannot invent a record id, so this surface has findings but no capture",
        });
      } else if (concrete.startsWith("/s/")) {
        skipped.push({ surface: surface.id, reason: "one-time token surface: not captured into evidence" });
      } else {
        picked.push({ ...surface, path: concrete, inventoryPath: surface.path });
      }
      continue;
    }
    if (surface.path.startsWith("/s/")) {
      skipped.push({ surface: surface.id, reason: "one-time token surface: not captured into evidence" });
      continue;
    }
    picked.push(surface);
  }
  if (wanted !== null) {
    const unknown = wanted.filter((entry) => !byId.has(entry) && !byPath.has(entry));
    for (const entry of unknown) skipped.push({ surface: entry, reason: "not in the surface inventory" });
  }
  return { surfaces: picked, skipped };
}

/**
 * Join the collectors and the captures into cells.
 *
 * A cell is one (surface, role, theme, width). Findings create cells even when
 * the capture matrix did not reach that width, so the pack never hides a
 * finding behind a screenshot that does not exist.
 */
export function buildModel(evidence, { repo, out, now = new Date() }) {
  const warnings = [...evidence.warnings];
  const surfacesById = new Map(evidence.surfaces.map((surface) => [surface.id, surface]));
  const surfacesByPath = new Map(evidence.surfaces.map((surface) => [surface.path, surface]));
  const cells = new Map();
  const notes = [];

  function pseudoSurface(id, surfacePath) {
    return {
      id: id || slug(surfacePath) || "unmapped",
      path: surfacePath ?? "",
      area: "unmapped",
      auth: "staff",
      dynamic: false,
      critical: false,
    };
  }

  function surfaceFor(id, surfacePath) {
    return (id ? surfacesById.get(id) : null) ?? (surfacePath ? surfacesByPath.get(surfacePath) : null) ?? pseudoSurface(id, surfacePath);
  }

  function addCell(surface, role, theme, width) {
    const id = `cell-${slug(surface.id)}-${slug(role)}-${slug(theme)}-${slug(width)}`;
    if (!cells.has(id)) {
      cells.set(id, {
        id,
        surfaceId: surface.id,
        surfacePath: surface.path,
        area: surface.area,
        auth: surface.auth,
        dynamic: Boolean(surface.dynamic),
        role,
        theme,
        width,
        shot: null,
        captureNote: "",
        findings: [],
      });
    }
    return cells.get(id);
  }

  function addFinding(cell, finding, source) {
    const severity = finding.severity === "error" ? "error" : "warn";
    const knownEntry = Object.keys(evidence.baseline)
      .filter((key) => baselineKeys(cell.surfaceId, cell.theme, cell.width, finding).includes(key))
      .map((key) => evidence.baseline[key])[0];
    cell.findings.push({
      check: valueOr(finding.check, "unknown"),
      severity,
      selector: valueOr(finding.selector, "document"),
      message: valueOr(finding.message, ""),
      detail: finding.detail ?? null,
      source,
      known: knownEntry ? { owner: knownEntry.owner ?? "", expires: knownEntry.expires ?? "" } : null,
    });
  }

  // ── The breadth sweep ────────────────────────────────────────────────────
  for (const record of evidence.sweepRecords) {
    const surface = surfaceFor(record.surface, record.path);
    const role = valueOr(record.actor, surface.auth === "portal" ? "portal" : surface.auth === "public" ? "public" : "owner");
    if (record.redirectedTo) {
      notes.push(`${surface.path || surface.id} redirects to ${record.redirectedTo}; the destination is its own surface`);
    }
    for (const entry of record.viewports ?? []) {
      const cell = addCell(surface, role, valueOr(record.theme, "light"), valueOr(entry.viewport, "unknown"));
      for (const finding of entry.findings ?? []) addFinding(cell, finding, "sweep");
    }
  }

  // ── The account matrix ───────────────────────────────────────────────────
  // The matrix logs in at one viewport and one theme; a route finding's
  // selector is the route, and a rail/affordance finding names its surface
  // before the colon.
  for (const record of evidence.roleRecords) {
    const role = valueOr(record.actor, "unknown");
    for (const finding of record.findings ?? []) {
      const surface =
        surfaceForRoute(surfacesByPath, finding.selector) ??
        surfacesByPath.get("/") ??
        pseudoSurface(null, "/");
      const cell = addCell(surface, role, "light", "1440x900");
      addFinding(cell, finding, "roles");
    }
    if (record.routes?.length && record.findings?.length === 0) {
      notes.push(`${role}: ${record.routes.length} routes opened with no account-matrix finding`);
    }
  }

  // ── Affordance parity ────────────────────────────────────────────────────
  // Two selector shapes reach here: `surface:control` for a leak or a drift,
  // and the baseline key `surface|control|permission|actor` for an entry that
  // stopped matching. The probe's own record names the actor for a leak; the
  // baseline key ends with it, and the message usually starts with it.
  const affordanceActors = new Map();
  for (const record of evidence.affordance?.records ?? []) {
    const key = `${record.surface}:${record.control}`;
    const actors = affordanceActors.get(key) ?? new Set();
    if (record.actor) actors.add(record.actor);
    affordanceActors.set(key, actors);
  }
  for (const finding of evidence.affordance?.findings ?? []) {
    const surface =
      surfaceForRoute(surfacesByPath, finding.selector) ??
      surfacesByPath.get("/") ??
      pseudoSurface(null, "/");
    const selectorKey = String(finding.selector ?? "");
    const recorded = affordanceActors.get(selectorKey);
    const keyParts = selectorKey.split("|");
    const keyActor = keyParts.length === 4 ? keyParts[3] : "";
    const messageActor = /^([a-z_]+)[:\s]/.exec(String(finding.message ?? ""))?.[1] ?? "";
    const role =
      recorded?.size === 1
        ? [...recorded][0]
        : ROLE_ORDER.includes(keyActor)
          ? keyActor
          : ROLE_ORDER.includes(messageActor)
            ? messageActor
            : "unknown";
    const cell = addCell(surface, role, "light", "1440x900");
    addFinding(cell, finding, "affordance");
  }

  // ── Captures ─────────────────────────────────────────────────────────────
  const outRoot = path.resolve(out);
  const failureByKey = new Map();
  for (const failure of evidence.captures.failures ?? []) {
    failureByKey.set(`${failure.surface}|${failure.role}|${failure.theme}|${failure.width}`, failure.error);
  }
  let shots = 0;
  for (const shot of evidence.captures.shots ?? []) {
    const surface = surfaceFor(shot.surface, shot.path);
    const cell = addCell(surface, valueOr(shot.role, "owner"), valueOr(shot.theme, "light"), valueOr(shot.width, "unknown"));
    const relative = String(shot.file ?? "");
    const absolute = path.resolve(outRoot, relative);
    // Evidence is local, but a manifest is still input: never let one point
    // the page at a file outside the pack.
    if (!absolute.startsWith(outRoot + path.sep)) {
      warnings.push(`capture outside the pack ignored: ${relative}`);
      continue;
    }
    if (!existsSync(absolute)) {
      warnings.push(`capture listed but missing on disk: ${path.relative(outRoot, absolute)}`);
      continue;
    }
    cell.shot = {
      file: relative.split(path.sep).join("/"),
      status: shot.status ?? null,
      landed: shot.landed ?? "",
      bytes: shot.bytes ?? null,
      sessionLost: Boolean(shot.sessionLost),
    };
    shots += 1;
  }

  const orderedCells = [...cells.values()].map((cell) => {
    if (!cell.shot) {
      cell.captureNote = failureByKey.get(`${cell.surfaceId}|${cell.role}|${cell.theme}|${cell.width}`) ?? "";
    }
    const errors = cell.findings.filter((finding) => finding.severity === "error").length;
    const warns = cell.findings.length - errors;
    return {
      ...cell,
      errors,
      warns,
      severity: errors > 0 ? "error" : warns > 0 ? "warn" : "none",
      search: [
        cell.surfacePath,
        cell.surfaceId,
        cell.area,
        cell.role,
        cell.theme,
        cell.width,
        ...cell.findings.map((finding) => `${finding.check} ${finding.selector} ${finding.message}`),
      ]
        .join(" ")
        .toLowerCase(),
    };
  });

  orderedCells.sort(
    (a, b) =>
      a.surfacePath.localeCompare(b.surfacePath) ||
      (ROLE_ORDER.indexOf(a.role) + 1 || 99) - (ROLE_ORDER.indexOf(b.role) + 1 || 99) ||
      (THEME_ORDER.indexOf(a.theme) + 1 || 99) - (THEME_ORDER.indexOf(b.theme) + 1 || 99) ||
      widthRank(a.width) - widthRank(b.width),
  );

  const findings = orderedCells.flatMap((cell) => {
    // Give each finding the identity the page links with: its cell, its own
    // anchor, and the surface/role/theme/width it was measured in.
    cell.findings = cell.findings.map((finding, index) => ({
      ...finding,
      id: `finding-${slug(cell.surfaceId)}-${slug(cell.role)}-${slug(cell.theme)}-${slug(cell.width)}-${index}`,
      cell: cell.id,
      surface: cell.surfacePath || cell.surfaceId,
      surfaceId: cell.surfaceId,
      role: cell.role,
      theme: cell.theme,
      width: cell.width,
      shot: cell.shot ? cell.shot.file : null,
    }));
    return cell.findings;
  });

  const roleSet = new Set(orderedCells.map((cell) => cell.role));
  const roles = [...roleSet].sort((a, b) => {
    const ai = ROLE_ORDER.indexOf(a);
    const bi = ROLE_ORDER.indexOf(b);
    return (ai < 0 ? 99 : ai) - (bi < 0 ? 99 : bi) || a.localeCompare(b);
  });
  const widths = [...new Set(orderedCells.map((cell) => cell.width))]
    .filter((width) => /^\d+x\d+$/.test(width))
    .sort((a, b) => widthRank(a) - widthRank(b));
  const themes = [...new Set(orderedCells.map((cell) => cell.theme))].sort(
    (a, b) => (THEME_ORDER.indexOf(a) + 1 || 99) - (THEME_ORDER.indexOf(b) + 1 || 99) || a.localeCompare(b),
  );
  const surfaceList = [...new Map(orderedCells.map((cell) => [cell.surfaceId, cell])).values()]
    .map((cell) => ({ id: cell.surfaceId, path: cell.surfacePath, area: cell.area }))
    .sort((a, b) => a.path.localeCompare(b.path) || a.id.localeCompare(b.id));

  const errorCount = findings.filter((finding) => finding.severity === "error").length;
  const newErrors = findings.filter((finding) => finding.severity === "error" && !finding.known).length;
  const stats = {
    cells: orderedCells.length,
    captured: orderedCells.filter((cell) => cell.shot).length,
    missingCaptures: orderedCells.filter((cell) => !cell.shot).length,
    findings: findings.length,
    errors: errorCount,
    warnings: findings.length - errorCount,
    newErrors,
    knownFindings: findings.filter((finding) => finding.known).length,
    surfaces: surfaceList.length,
  };

  if (evidence.captures.failures?.length) {
    warnings.push(`${evidence.captures.failures.length} capture(s) failed; the cell says why`);
  }
  for (const [key, reason] of failureByKey) {
    if (!orderedCells.some((cell) => `${cell.surfaceId}|${cell.role}|${cell.theme}|${cell.width}` === key)) {
      warnings.push(`capture failed for a cell with no other record: ${key} (${reason})`);
    }
  }

  return {
    generated: now.toISOString(),
    out,
    repo,
    runLabel: String(out).startsWith(path.resolve(repo) + path.sep)
      ? path.relative(path.resolve(repo), out)
      : String(out),
    generatedFromQualityFiles: evidence.qualityFiles,
    collect: evidence.collect,
    capturesMatrix: evidence.captures.matrix ?? null,
    cells: orderedCells,
    findings,
    roles,
    widths,
    themes,
    surfaces: surfaceList,
    notes: [...new Set(notes)],
    warnings: [...new Set(warnings)],
    stats,
  };
}

function severityBadge(severity) {
  return `<span class="sev sev-${escapeHtml(severity)}">${escapeHtml(severity)}</span>`;
}

function findingHtml(finding) {
  const known = finding.known
    ? `<span class="known" title="Baseline entry">known${finding.known.owner ? ` · ${escapeHtml(finding.known.owner)}` : ""}${finding.known.expires ? ` · until ${escapeHtml(finding.known.expires)}` : ""}</span>`
    : `<span class="new">new</span>`;
  const detail = finding.detail
    ? `<details class="detail"><summary>detail</summary><pre>${escapeHtml(JSON.stringify(finding.detail, null, 2))}</pre></details>`
    : "";
  const shotLink = finding.shot
    ? `<a class="shot-link" href="${escapeHtml(finding.shot)}" target="_blank" rel="noreferrer">open capture</a>`
    : "";
  return `
      <li class="finding finding-${escapeHtml(finding.severity)}" id="${escapeHtml(finding.id)}" data-finding>
        <p class="finding-line">
          ${severityBadge(finding.severity)}
          <code class="check">${escapeHtml(finding.check)}</code>
          ${known}
          <span class="finding-surface">${escapeHtml(finding.surface)}</span>
          <a class="anchor" href="#${escapeHtml(finding.cell)}">cell</a>
          ${shotLink}
        </p>
        <p class="selector"><code>${escapeHtml(finding.selector)}</code></p>
        <p class="message">${escapeHtml(finding.message)}</p>
        ${detail}
      </li>`;
}

function cellHtml(cell) {
  const tags = [
    `<span class="tag tag-role">${escapeHtml(cell.role)}</span>`,
    `<span class="tag tag-theme">${escapeHtml(cell.theme)}</span>`,
    `<span class="tag tag-width">${escapeHtml(cell.width)}</span>`,
  ].join("");
  const badges = [
    cell.errors > 0 ? `<span class="count count-error">${cell.errors} error${cell.errors === 1 ? "" : "s"}</span>` : "",
    cell.warns > 0 ? `<span class="count count-warn">${cell.warns} warning${cell.warns === 1 ? "" : "s"}</span>` : "",
    cell.findings.length === 0 ? `<span class="count count-clean">no finding</span>` : "",
  ]
    .filter(Boolean)
    .join("");

  const figure = cell.shot
    ? `<figure class="shot">
        <a href="${escapeHtml(cell.shot.file)}" target="_blank" rel="noreferrer">
          <img src="${escapeHtml(cell.shot.file)}" alt="${escapeHtml(`${cell.surfacePath || cell.surfaceId} as ${cell.role} in ${cell.theme} at ${cell.width}`)}" loading="lazy">
        </a>
        <figcaption>
          <a href="${escapeHtml(cell.shot.file)}" target="_blank" rel="noreferrer">${escapeHtml(cell.shot.file)}</a>
          ${cell.shot.sessionLost ? `<span class="flag">landed on the login page: the session was lost, this capture is not the surface</span>` : ""}
        </figcaption>
      </figure>`
    : `<div class="no-shot">
        <p>No capture for this cell.</p>
        <p class="hint">${escapeHtml(cell.captureNote || "The capture matrix for this run did not include it; the findings are still the collector's.")}</p>
      </div>`;

  const findings = cell.findings.length
    ? `<ol class="findings">${cell.findings.map(findingHtml).join("")}</ol>`
    : `<p class="no-finding">No finding for this cell.</p>`;

  return `
    <article class="cell" id="${escapeHtml(cell.id)}" data-cell
      data-surface="${escapeHtml(cell.surfaceId)}" data-role="${escapeHtml(cell.role)}"
      data-theme="${escapeHtml(cell.theme)}" data-width="${escapeHtml(cell.width)}"
      data-severity="${escapeHtml(cell.severity)}" data-search="${escapeHtml(cell.search)}">
      <header class="cell-head">
        <h2><code>${escapeHtml(cell.surfacePath || cell.surfaceId)}</code></h2>
        <p class="tags">${tags}</p>
        <p class="badges">${badges}</p>
      </header>
      ${figure}
      ${findings}
    </article>`;
}

function collectHtml(collect) {
  if (!collect?.commands?.length) return "";
  const rows = collect.commands
    .map(
      (entry) =>
        `<tr><td><code>${escapeHtml(entry.command)}</code></td><td>${entry.status === 0 ? "exit 0" : `exit ${escapeHtml(entry.status ?? "?")}`}</td></tr>`,
    )
    .join("");
  return `
    <section class="panel">
      <h2>Collection</h2>
      <table class="plain">
        <thead><tr><th>Command</th><th>Result</th></tr></thead>
        <tbody>${rows}</tbody>
      </table>
      <p class="hint">A collector exit is not a verdict on this pack. The sweep fails on an unbaselined finding, and that finding is exactly what the gallery shows.</p>
    </section>`;
}

const PACK_CSS = `
/* The palette mirrors docs/theme.md §3.2 and §3.4. This page is a standalone
   evidence file with no build step, so it cannot import the packages/ui token
   layer; the values are copied here on purpose, and the page is not part of the
   product UI. */
:root {
  --canvas: #F8F7F4;
  --card: #FFFFFF;
  --ink: #2B2A33;
  --muted: #5F584F;
  --faint: #6F685D;
  --border: #E2E0DA;
  --input: #8C877C;
  --accent: #9A5B0F;
  --danger: #8F1C13;
  --danger-bg: #FBE1DE;
  --danger-border: #E5B4AE;
  --warn: #6B4308;
  --warn-bg: #FBEBBF;
  --warn-border: #E8DCB8;
  --ok: #3B5222;
  --mono: "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace;
  --sans: Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif;
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--canvas); color: var(--ink); font: 14px/1.5 var(--sans); }
a { color: var(--accent); }
code, pre { font-family: var(--mono); font-size: 12px; }
.wrap { max-width: 1400px; margin: 0 auto; padding: 24px; }
h1 { font-size: 24px; margin: 0 0 4px; }
h2 { font-size: 15px; margin: 0; }
.lede { color: var(--muted); margin: 0 0 16px; max-width: 70ch; }
.meta { display: flex; flex-wrap: wrap; gap: 8px 24px; margin: 0 0 16px; padding: 0; list-style: none; color: var(--muted); font-size: 13px; }
.meta strong { color: var(--ink); font-weight: 600; }
.stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(130px, 1fr)); gap: 8px; margin: 0 0 20px; }
.stat { background: var(--card); border: 1px solid var(--border); border-radius: 6px; padding: 10px 12px; }
.stat b { display: block; font-size: 20px; font-variant-numeric: tabular-nums; }
.stat span { color: var(--muted); font-size: 12px; }
.panel { background: var(--card); border: 1px solid var(--border); border-radius: 6px; padding: 14px 16px; margin: 0 0 20px; }
.panel h2 { margin-bottom: 8px; }
.hint { color: var(--faint); font-size: 13px; margin: 4px 0 0; }
.controls { display: flex; flex-wrap: wrap; gap: 10px; align-items: end; margin: 0 0 8px; }
.controls label { display: flex; flex-direction: column; gap: 3px; font-size: 12px; color: var(--muted); }
.controls select, .controls input { min-width: 150px; padding: 6px 8px; border: 1px solid var(--input); border-radius: 4px; background: var(--card); color: var(--ink); font: inherit; }
.controls label.grow { flex: 1 1 240px; }
.controls label.grow input { width: 100%; }
.controls button { padding: 7px 12px; border: 1px solid var(--input); border-radius: 4px; background: var(--card); color: var(--ink); font: inherit; cursor: pointer; }
.controls button:hover { background: var(--canvas); }
.count { flex-basis: 100%; color: var(--muted); font-size: 13px; margin: 0; }
.warnings { border-color: var(--warn-border); background: var(--warn-bg); }
.warnings ul { margin: 6px 0 0; padding-left: 20px; color: var(--warn); }
.gallery { display: grid; grid-template-columns: repeat(auto-fill, minmax(420px, 1fr)); gap: 14px; }
.cell { background: var(--card); border: 1px solid var(--border); border-radius: 6px; overflow: hidden; display: flex; flex-direction: column; }
.cell[hidden] { display: none; }
.cell-head { display: flex; flex-wrap: wrap; gap: 4px 10px; align-items: baseline; padding: 10px 12px; border-bottom: 1px solid var(--border); }
.cell-head h2 { margin-right: auto; }
.tags, .badges { margin: 0; display: flex; gap: 6px; flex-wrap: wrap; }
.tag, .count, .sev, .known, .new { font-size: 11px; border-radius: 999px; padding: 1px 8px; border: 1px solid var(--border); }
.tag { color: var(--muted); background: var(--canvas); }
.count-error, .sev-error { color: var(--danger); background: var(--danger-bg); border-color: var(--danger-border); }
.count-warn, .sev-warn { color: var(--warn); background: var(--warn-bg); border-color: var(--warn-border); }
.count-clean { color: var(--ok); }
.known { color: var(--muted); }
.new { color: var(--danger); border-color: var(--danger-border); }
.shot { margin: 0; padding: 10px 12px; background: var(--canvas); border-bottom: 1px solid var(--border); }
.shot img { display: block; width: 100%; max-height: 420px; object-fit: cover; object-position: top; border: 1px solid var(--border); background: var(--card); }
.shot figcaption { margin-top: 6px; font-size: 11px; color: var(--faint); display: flex; flex-wrap: wrap; gap: 4px 12px; }
.flag { color: var(--danger); }
.no-shot { padding: 18px 12px; background: var(--canvas); border-bottom: 1px solid var(--border); color: var(--muted); font-size: 13px; }
.no-shot p { margin: 0 0 4px; }
.findings { list-style: none; margin: 0; padding: 0; }
.finding { padding: 10px 12px; border-bottom: 1px solid var(--border); border-left: 3px solid transparent; }
.finding:last-child { border-bottom: 0; }
.finding-error { border-left-color: var(--danger); }
.finding-warn { border-left-color: var(--warn); }
.finding-line { margin: 0 0 2px; display: flex; flex-wrap: wrap; gap: 6px; align-items: baseline; font-size: 12px; }
.finding-surface { color: var(--faint); }
.anchor, .shot-link { font-size: 12px; }
.selector { margin: 0 0 2px; color: var(--muted); overflow-wrap: anywhere; }
.message { margin: 0; }
.no-finding { margin: 0; padding: 10px 12px; color: var(--faint); font-size: 13px; }
.detail { margin-top: 4px; font-size: 12px; color: var(--muted); }
.detail pre { margin: 4px 0 0; padding: 6px; background: var(--canvas); border: 1px solid var(--border); border-radius: 4px; overflow-x: auto; }
.plain { border-collapse: collapse; width: 100%; font-size: 13px; }
.plain th, .plain td { text-align: left; padding: 5px 8px; border-bottom: 1px solid var(--border); vertical-align: top; }
.table-wrap { overflow-x: auto; }
.compare table { border-collapse: collapse; font-size: 12px; }
.compare th, .compare td { border: 1px solid var(--border); padding: 4px; vertical-align: top; }
.compare th { background: var(--canvas); text-align: left; white-space: nowrap; }
.compare td { min-width: 180px; }
.compare .pair { display: flex; gap: 4px; }
.compare .pair a { display: block; width: 50%; }
.compare .pair img { width: 100%; height: 90px; object-fit: cover; object-position: top; border: 1px solid var(--border); background: var(--card); }
.compare .cell-none { color: var(--faint); font-size: 11px; }
.compare .cell-counts { display: flex; gap: 4px; margin-top: 3px; }
.footer { color: var(--faint); font-size: 12px; margin: 24px 0 40px; }
@media (max-width: 700px) { .gallery { grid-template-columns: 1fr; } .wrap { padding: 14px; } }
`;

const PACK_JS = `
(function () {
  var dataEl = document.getElementById("pack-data");
  if (!dataEl) return;
  var data = JSON.parse(dataEl.textContent);
  var cells = Array.prototype.slice.call(document.querySelectorAll("[data-cell]"));
  var byId = {};
  cells.forEach(function (cell) { byId[cell.id] = cell; });
  var surface = document.getElementById("filter-surface");
  var role = document.getElementById("filter-role");
  var width = document.getElementById("filter-width");
  var theme = document.getElementById("filter-theme");
  var severity = document.getElementById("filter-severity");
  var search = document.getElementById("filter-search");
  var count = document.getElementById("filter-count");
  var comparePanel = document.getElementById("compare-panel");
  var compareTable = document.getElementById("compare-table");
  var compareTitle = document.getElementById("compare-title");
  var reset = document.getElementById("filter-reset");

  function esc(value) {
    return String(value).replace(/[&<>"']/g, function (char) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[char];
    });
  }

  function passes(cell) {
    if (surface.value && cell.dataset.surface !== surface.value) return false;
    if (role.value && cell.dataset.role !== role.value) return false;
    if (width.value && cell.dataset.width !== width.value) return false;
    if (theme.value && cell.dataset.theme !== theme.value) return false;
    if (severity.value && cell.dataset.severity !== severity.value) return false;
    if (search.value.trim() && cell.dataset.search.indexOf(search.value.trim().toLowerCase()) < 0) return false;
    return true;
  }

  function apply() {
    var shown = 0;
    cells.forEach(function (cell) {
      var ok = passes(cell);
      cell.hidden = !ok;
      if (ok) shown += 1;
    });
    count.textContent = "Showing " + shown + " of " + cells.length + " cells.";
    renderCompare();
  }

  function renderCompare() {
    var surfaceId = surface.value;
    comparePanel.hidden = surfaceId === "";
    if (!surfaceId) { compareTable.textContent = ""; return; }
    var surfaceInfo = null;
    data.surfaces.forEach(function (entry) { if (entry.id === surfaceId) surfaceInfo = entry; });
    compareTitle.textContent = surfaceInfo ? surfaceInfo.path + " (" + surfaceInfo.area + ")" : surfaceId;
    var surfaceCells = data.cells.filter(function (cell) {
      return cell.surface === surfaceId && (!theme.value || cell.theme === theme.value);
    });
    var roles = [];
    var widths = [];
    surfaceCells.forEach(function (cell) {
      if (roles.indexOf(cell.role) < 0) roles.push(cell.role);
      if (widths.indexOf(cell.width) < 0) widths.push(cell.width);
    });
    widths.sort(function (a, b) {
      var pa = a.split("x"), pb = b.split("x");
      return Number(pa[0]) - Number(pb[0]) || Number(pa[1]) - Number(pb[1]);
    });
    var order = data.roles;
    roles.sort(function (a, b) { return order.indexOf(a) - order.indexOf(b); });
    var html = "<thead><tr><th>role</th>";
    widths.forEach(function (w) { html += "<th>" + esc(w) + "</th>"; });
    html += "</tr></thead><tbody>";
    roles.forEach(function (r) {
      html += "<tr><th>" + esc(r) + "</th>";
      widths.forEach(function (w) {
        var group = surfaceCells.filter(function (cell) { return cell.role === r && cell.width === w; });
        if (group.length === 0) { html += '<td class="cell-none">not in this run</td>'; return; }
        var pairs = group.map(function (cell) {
          var label = cell.theme;
          var body = cell.shot
            ? '<a href="#' + esc(cell.id) + '" title="' + esc(label) + '"><img src="' + esc(cell.shot) + '" alt="' + esc(label) + ' capture" loading="lazy"></a>'
            : '<a href="#' + esc(cell.id) + '" class="cell-none">' + esc(label) + ': no capture</a>';
          return body;
        }).join("");
        var counts = '<span class="cell-counts">' + group.map(function (cell) {
          return '<span class="sev sev-' + (cell.errors ? "error" : cell.warns ? "warn" : "none") + '">' + esc(cell.theme) + " " + (cell.errors ? cell.errors + "e" : "") + (cell.warns ? " " + cell.warns + "w" : "") + '</span>';
        }).join("") + "</span>";
        html += '<td><div class="pair">' + pairs + "</div>" + counts + "</td>";
      });
      html += "</tr>";
    });
    html += "</tbody>";
    compareTable.innerHTML = html;
  }

  [surface, role, width, theme, severity].forEach(function (el) { el.addEventListener("change", apply); });
  search.addEventListener("input", apply);
  reset.addEventListener("click", function () {
    [surface, role, width, theme, severity].forEach(function (el) { el.value = ""; });
    search.value = "";
    apply();
  });
  apply();
})();
`;

function optionsHtml(values) {
  return values
    .map((entry) => {
      const value = typeof entry === "string" ? entry : entry.value;
      const text = typeof entry === "string" ? entry : entry.label;
      return `<option value="${escapeHtml(value)}">${escapeHtml(text)}</option>`;
    })
    .join("");
}

/** The static page. Its data is inlined; its images are relative to this file. */
export function renderPack(model) {
  const payload = {
    generated: model.generated,
    run: model.runLabel,
    roles: model.roles,
    widths: model.widths,
    themes: model.themes,
    surfaces: model.surfaces,
    cells: model.cells.map((cell) => ({
      id: cell.id,
      surface: cell.surfaceId,
      path: cell.surfacePath,
      role: cell.role,
      theme: cell.theme,
      width: cell.width,
      errors: cell.errors,
      warns: cell.warns,
      shot: cell.shot ? cell.shot.file : null,
    })),
  };

  const warningBlock = model.warnings.length
    ? `<section class="panel warnings">
        <h2>Warnings (${model.warnings.length})</h2>
        <ul>${model.warnings.map((warning) => `<li>${escapeHtml(warning)}</li>`).join("")}</ul>
      </section>`
    : "";

  const noteBlock = model.notes.length
    ? `<section class="panel">
        <h2>Run notes</h2>
        <ul>${model.notes.map((note) => `<li>${escapeHtml(note)}</li>`).join("")}</ul>
      </section>`
    : "";

  const matrix = model.capturesMatrix
    ? `<li>Capture matrix <strong>${escapeHtml(model.capturesMatrix.roles?.join(", ") ?? "")}</strong> × <strong>${escapeHtml(model.capturesMatrix.widths?.join(", ") ?? "")}</strong> × <strong>${escapeHtml(model.capturesMatrix.themes?.join(", ") ?? "")}</strong> × <strong>${escapeHtml(model.capturesMatrix.surfaces ?? "")}</strong></li>`
    : "";

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>QA studio — ${escapeHtml(model.runLabel)}</title>
<style>${PACK_CSS}</style>
</head>
<body>
<div class="wrap">
  <h1>QA studio</h1>
  <p class="lede">Captures and collector findings from one run. Every finding below was judged by the breadth sweep, the account matrix or the affordance probe; the capture pass only took the screenshots. Filter the gallery, or pick a surface to compare its roles, widths and themes side by side.</p>
  <ul class="meta">
    <li>Run <strong>${escapeHtml(model.runLabel)}</strong></li>
    <li>Built <strong>${escapeHtml(model.generated)}</strong></li>
    <li>Sources <strong>${escapeHtml(model.generatedFromQualityFiles.length ? `${model.generatedFromQualityFiles.length} collector record(s)` : "no collector records")}</strong></li>
    ${matrix}
  </ul>
  <div class="stats">
    <p class="stat"><b>${model.stats.captured}</b><span>captures across ${model.stats.cells} cells</span></p>
    <p class="stat"><b>${model.stats.missingCaptures}</b><span>cells without a capture</span></p>
    <p class="stat"><b>${model.stats.findings}</b><span>findings from the collectors</span></p>
    <p class="stat"><b>${model.stats.errors}</b><span>errors (${model.stats.newErrors} new against the baseline)</span></p>
    <p class="stat"><b>${model.stats.warnings}</b><span>warnings</span></p>
    <p class="stat"><b>${model.stats.surfaces}</b><span>surfaces in the pack</span></p>
  </div>
  ${warningBlock}
  ${collectHtml(model.collect)}
  ${noteBlock}

  <section class="panel">
    <h2>Filters</h2>
    <div class="controls" role="group" aria-label="Filter the gallery">
      <label>Surface
        <select id="filter-surface"><option value="">All surfaces</option>${optionsHtml(
          model.surfaces.map((surface) => ({ value: surface.id, label: surface.path || surface.id })),
          "surface",
        )}</select>
      </label>
      <label>Role
        <select id="filter-role"><option value="">All roles</option>${optionsHtml(model.roles, "role")}</select>
      </label>
      <label>Width
        <select id="filter-width"><option value="">All widths</option>${optionsHtml(model.widths, "width")}</select>
      </label>
      <label>Theme
        <select id="filter-theme"><option value="">All themes</option>${optionsHtml(model.themes, "theme")}</select>
      </label>
      <label>Severity
        <select id="filter-severity">
          <option value="">Any severity</option>
          <option value="error">Errors</option>
          <option value="warn">Warnings</option>
          <option value="none">No finding</option>
        </select>
      </label>
      <label class="grow">Search
        <input id="filter-search" type="search" placeholder="path, selector, message">
      </label>
      <button id="filter-reset" type="button">Reset</button>
      <p class="count" id="filter-count" aria-live="polite"></p>
    </div>
  </section>

  <section class="panel compare" id="compare-panel" hidden>
    <h2>Compare <span id="compare-title"></span></h2>
    <p class="hint">Rows are roles, columns are widths. Each width shows the captured themes side by side; click a thumbnail to jump to its cell.</p>
    <div class="table-wrap"><table id="compare-table"></table></div>
  </section>

  <section class="gallery" id="gallery">
    ${model.cells.map(cellHtml).join("\n")}
  </section>

  <p class="footer">Local evidence. Nothing here is committed: the pack lives under a git-ignored evidence directory, images are relative to this file, and the JSON is inlined so <code>open pack.html</code> is enough. The judgment calls the scripts cannot make live in <code>docs/qa/charters/</code>; the walk sheet beside this file lists what to look at.</p>
</div>
<script type="application/json" id="pack-data">${jsonForScript(payload)}</script>
<script>${PACK_JS}</script>
</body>
</html>
`;
}

/** Charters are prose the gallery cannot automate; the walk sheet links them. */
export function readCharters(repo) {
  const dir = path.join(repo, "docs/qa/charters");
  if (!existsSync(dir)) return [];
  return readdirSync(dir)
    .filter((name) => name.endsWith(".md") && name !== "README.md")
    .sort()
    .map((name) => {
      let text = "";
      try {
        text = readFileSync(path.join(dir, name), "utf8");
      } catch {
        return null;
      }
      const title = /^#\s+(.+)$/m.exec(text)?.[1]?.trim() ?? name;
      const paragraph = text
        .split("\n")
        .map((line) => line.trim())
        .find((line) => line.length > 0 && !line.startsWith("#") && !line.startsWith("```"));
      return { file: name, title, summary: paragraph ?? "" };
    })
    .filter(Boolean);
}

/** The short sheet an agent reads before writing its verdict. */
export function renderWalk(model, charters) {
  const worst = [...model.cells]
    .filter((cell) => cell.errors > 0 || cell.warns > 0)
    .sort((a, b) => b.errors - a.errors || b.warns - a.warns || a.surfacePath.localeCompare(b.surfacePath))
    .slice(0, 20);
  const rows = worst
    .map(
      (cell) =>
        `| \`${cell.id}\` | ${cell.surfacePath || cell.surfaceId} | ${cell.role} | ${cell.theme} | ${cell.width} | ${cell.errors} | ${cell.warns} | ${cell.shot ? "yes" : "no"} |`,
    )
    .join("\n");

  return `# QA walk — ${model.generated.slice(0, 10)}

The pack is \`pack.html\` in this directory. The scripts measured layout, console,
accessibility and role access; they cannot judge whether what rendered is the
right thing to show that person. That is this walk.

Run: ${model.stats.captured} captures across ${model.stats.cells} cells;
${model.stats.findings} findings (${model.stats.errors} errors, ${model.stats.newErrors} of them new against the baseline; ${model.stats.warnings} warnings).
${model.warnings.length ? `Warnings: ${model.warnings.length} — read them first; a missing capture is a hole in the evidence.\n` : ""}
## Read first

1. Open \`pack.html\` and read the warnings and the summary line.
2. Filter to the surfaces your charters name, then compare the same surface
   across roles, widths and themes with the compare grid.
3. For each finding you keep, read its selector and measured amount, then judge
   the capture beside it. A finding with no capture is not reviewable: say so.
4. Write \`verdict.md\` in this directory. Keep it short.

## Charters

${charters.length ? charters.map((charter, index) => `${index + 1}. **${charter.title}** — \`docs/qa/charters/${charter.file}\`${charter.summary ? `\n   ${charter.summary}` : ""}`).join("\n") : "No charters found under `docs/qa/charters/`; the repository should have shipped them with the studio."}

## Worst cells

| cell | surface | role | theme | width | errors | warnings | capture |
|---|---|---|---|---|---|---|---|
${rows || "| — | no finding in this run | | | | | | |"}

## Verdict format

Write \`verdict.md\` with:

- **verdict**: pass, pass with notes, or fail.
- **per charter**: the charter file, the cell ids you opened, what you saw, and
  the decision.
- **holes**: cells with no capture, and findings you could not judge from the
  capture.
- **follow-ups**: at most three, each naming a surface, a selector and the
  measured amount.

Do not file an issue from a pack alone. Reproduce the surface first, then use
the pack as evidence of what you saw.
`;
}

/** Write pack.html, pack.json and walk.md. Returns the file paths. */
export function writePack(model, { repo }) {
  mkdirSync(model.out, { recursive: true });
  const htmlFile = path.join(model.out, "pack.html");
  const jsonFile = path.join(model.out, "pack.json");
  const walkFile = path.join(model.out, "walk.md");
  writeFileSync(htmlFile, renderPack(model));
  writeFileSync(jsonFile, `${JSON.stringify(model, null, 2)}\n`);
  writeFileSync(walkFile, renderWalk(model, readCharters(repo)));
  return { htmlFile, jsonFile, walkFile };
}
