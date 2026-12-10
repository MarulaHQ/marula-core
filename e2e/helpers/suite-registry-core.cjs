"use strict";
// suite-registry-core.cjs — the pure rules behind two registries the suite
// reads: `e2e/quarantine.json` (a known failure, owned and dated) and
// `e2e/surface-map.json` (which specs a changed path should run).
//
// This file is CommonJS with no imports so three callers can share one
// implementation: the Playwright hook (helpers/quarantine.ts, transpiled from
// TypeScript), the selector CLI (e2e/select-specs.mjs) and the checker
// (e2e/check-e2e-registry.mjs). Both CLIs are stdlib-only, so they run before
// `pnpm install` and inside a job that never boots a stack.
//
// Nothing here reads the clock unless a caller passes it: expiry is decided by
// an explicit `today` string, so the self-tests are deterministic.

const QUARANTINE_TAG_PREFIX = "@quarantine:";
const SURFACE_TAG_PREFIX = "@surface:";
const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;
const ID_RE = /^[a-z0-9][a-z0-9-]*$/;
const SPEC_RE = /^e2e\/flows\/[A-Za-z0-9._-]+\.spec\.ts$/;

const QUARANTINE_KEYS = ["id", "spec", "owner", "reason", "expires"];
const SURFACE_KEYS = ["id", "description", "paths", "crossCutting"];

/** The tag a quarantined test carries, derived from the entry id. */
function quarantineTag(id) {
  return `${QUARANTINE_TAG_PREFIX}${id}`;
}

/** The tag a spec carries for a surface, derived from the surface id. */
function surfaceTag(id) {
  return `${SURFACE_TAG_PREFIX}${id}`;
}

/** Today as YYYY-MM-DD (UTC). The only clock read in this file. */
function today(now = new Date()) {
  return now.toISOString().slice(0, 10);
}

/** A calendar date, not just the shape: 2026-02-31 is rejected. */
function isDate(value) {
  if (typeof value !== "string" || !DATE_RE.test(value)) return false;
  const parsed = new Date(`${value}T00:00:00Z`);
  return !Number.isNaN(parsed.getTime()) && parsed.toISOString().slice(0, 10) === value;
}

function isPlainObject(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function problemsForUnknownKeys(object, allowed, where) {
  return Object.keys(object)
    .filter((key) => !allowed.includes(key) && key !== "_note")
    .map((key) => `${where}: unknown key "${key}" (expected ${allowed.join(", ")})`);
}

/**
 * Validate a parsed quarantine registry. Returns every problem rather than the
 * first, so one run tells the author everything to fix.
 *
 * @returns {{ ok: boolean, problems: string[], entries: object[] }}
 */
function validateQuarantine(parsed, file = "e2e/quarantine.json") {
  const problems = [];
  if (!isPlainObject(parsed)) {
    return { ok: false, problems: [`${file}: the root must be an object`], entries: [] };
  }
  problems.push(...problemsForUnknownKeys(parsed, ["entries"], `${file}`));
  if (!Array.isArray(parsed.entries)) {
    return { ok: false, problems: [...problems, `${file}: "entries" must be an array`], entries: [] };
  }
  const seen = new Set();
  parsed.entries.forEach((entry, index) => {
    const where = `${file}: entries[${index}]`;
    if (!isPlainObject(entry)) {
      problems.push(`${where} must be an object`);
      return;
    }
    problems.push(...problemsForUnknownKeys(entry, QUARANTINE_KEYS, where));
    const id = entry.id;
    if (typeof id !== "string" || !ID_RE.test(id)) {
      problems.push(`${where}: "id" must be a slug (lowercase letters, digits, dashes)`);
    } else if (seen.has(id)) {
      problems.push(`${where}: duplicate id "${id}"`);
    } else {
      seen.add(id);
    }
    for (const field of ["owner", "reason"]) {
      if (typeof entry[field] !== "string" || entry[field].trim() === "") {
        problems.push(`${where}: "${field}" is required and must be non-empty`);
      }
    }
    if (!isDate(entry.expires)) {
      problems.push(`${where}: "expires" must be a real YYYY-MM-DD date (got ${JSON.stringify(entry.expires)})`);
    }
    if (typeof entry.spec !== "string" || !SPEC_RE.test(entry.spec)) {
      problems.push(`${where}: "spec" must be a file under e2e/flows/ ending in .spec.ts`);
    }
  });
  return { ok: problems.length === 0, problems, entries: parsed.entries.filter(isPlainObject) };
}

/** True when an entry's expiry has passed (the day it names is still live). */
function isExpired(entry, currentDay) {
  return Boolean(entry && typeof entry.expires === "string" && entry.expires < currentDay);
}

/** The first registry entry whose tag the run carries, or undefined. */
function findQuarantineEntry(entries, tags) {
  return findQuarantineEntries(entries, tags)[0];
}

/** Every registry entry whose tag the run carries. */
function findQuarantineEntries(entries, tags) {
  if (!Array.isArray(tags) || tags.length === 0) return [];
  return entries.filter((entry) => tags.includes(quarantineTag(entry.id)));
}

/** The `@quarantine:` tags a run carries that this registry does not know. */
function unknownQuarantineTags(entries, tags) {
  const known = new Set(entries.map((entry) => quarantineTag(entry.id)));
  return (tags || []).filter((tag) => tag.startsWith(QUARANTINE_TAG_PREFIX) && !known.has(tag));
}

/** One line a human reads in a log, a report annotation, or a skip reason. */
function describeQuarantine(entry) {
  return `owner=${entry.owner} expires=${entry.expires} reason=${entry.reason}`;
}

/**
 * Parse a surface map. Each surface names product paths; the specs it selects
 * are the ones carrying `@surface:<id>`, so the tags in the specs remain the
 * single list of what belongs to a surface.
 */
function validateSurfaceMap(parsed, file = "e2e/surface-map.json") {
  const problems = [];
  if (!isPlainObject(parsed)) {
    return { ok: false, problems: [`${file}: the root must be an object`], surfaces: [], shared: [] };
  }
  problems.push(...problemsForUnknownKeys(parsed, ["watch", "shared", "surfaces"], file));
  const watch = parsed.watch;
  if (!isPlainObject(watch) || !Array.isArray(watch.roots) || watch.roots.length === 0) {
    problems.push(`${file}: "watch.roots" must be a non-empty array of globs`);
  } else {
    watch.roots.forEach((glob) => {
      if (typeof glob !== "string" || glob.trim() === "") {
        problems.push(`${file}: every watch root must be a non-empty glob`);
      }
    });
  }
  const shared = parsed.shared;
  const sharedPaths = isPlainObject(shared) && Array.isArray(shared.paths) ? shared.paths : null;
  if (!sharedPaths || sharedPaths.length === 0) {
    problems.push(`${file}: "shared.paths" must be a non-empty array of globs`);
  } else {
    sharedPaths.forEach((glob) => {
      if (typeof glob !== "string" || glob.trim() === "") {
        problems.push(`${file}: every shared path must be a non-empty glob`);
      }
    });
  }
  if (!Array.isArray(parsed.surfaces)) {
    return { ok: false, problems: [...problems, `${file}: "surfaces" must be an array`], surfaces: [], shared: sharedPaths || [] };
  }
  const seen = new Set();
  parsed.surfaces.forEach((surface, index) => {
    const where = `${file}: surfaces[${index}]`;
    if (!isPlainObject(surface)) {
      problems.push(`${where} must be an object`);
      return;
    }
    problems.push(...problemsForUnknownKeys(surface, SURFACE_KEYS, where));
    if (typeof surface.id !== "string" || !ID_RE.test(surface.id)) {
      problems.push(`${where}: "id" must be a slug (lowercase letters, digits, dashes)`);
    } else if (seen.has(surface.id)) {
      problems.push(`${where}: duplicate id "${surface.id}"`);
    } else {
      seen.add(surface.id);
    }
    if (typeof surface.description !== "string" || surface.description.trim() === "") {
      problems.push(`${where}: "description" is required and must be non-empty`);
    }
    if (!Array.isArray(surface.paths)) {
      problems.push(`${where}: "paths" must be an array of globs`);
    } else if (surface.paths.length === 0 && surface.crossCutting !== true) {
      problems.push(`${where}: "paths" is empty; set "crossCutting": true for a surface no product path selects`);
    } else {
      surface.paths.forEach((glob) => {
        if (typeof glob !== "string" || glob.trim() === "") {
          problems.push(`${where}: every path must be a non-empty glob`);
        }
      });
    }
    if (surface.crossCutting !== undefined && typeof surface.crossCutting !== "boolean") {
      problems.push(`${where}: "crossCutting" must be a boolean when present`);
    }
  });
  return {
    ok: problems.length === 0,
    problems,
    surfaces: parsed.surfaces.filter(isPlainObject),
    shared: sharedPaths || [],
  };
}

/** Compile one glob (`*` within a segment, `**` across segments, `?` one char). */
function globToRegExp(glob) {
  let out = "^";
  for (let i = 0; i < glob.length; i += 1) {
    const char = glob[i];
    if (char === "*") {
      if (glob[i + 1] === "*") {
        out += ".*";
        i += 1;
      } else {
        out += "[^/]*";
      }
    } else if (char === "?") {
      out += "[^/]";
    } else {
      out += char.replace(/[.+^${}()|[\]\\]/g, "\\$&");
    }
  }
  return new RegExp(`${out}$`);
}

/** True when a repo-relative path matches a glob. */
function matchesGlob(file, glob) {
  return globToRegExp(glob).test(String(file).replace(/^\.\//, ""));
}

function matchesAny(file, globs) {
  return globs.some((glob) => matchesGlob(file, glob));
}

/** `@surface:<id>` ids declared in a spec's source, in order, without repeats. */
function surfaceTagsInSource(source) {
  const found = [];
  const re = /@surface:([a-z0-9-]+)/g;
  let match;
  while ((match = re.exec(source)) !== null) {
    if (!found.includes(match[1])) found.push(match[1]);
  }
  return found;
}

/** `@quarantine:<id>` tags declared in a spec's source. */
function quarantineTagsInSource(source) {
  const found = [];
  const re = /@quarantine:([a-z0-9-]+)/g;
  let match;
  while ((match = re.exec(source)) !== null) {
    if (!found.includes(match[1])) found.push(match[1]);
  }
  return found;
}

/**
 * Classify one changed path.
 *
 * @returns {{ kind: "shared"|"spec"|"surface"|"unclassified"|"ignored",
 *             surfaces: string[], spec?: string }}
 *
 * `ignored` is a path outside every watch root: the suite has nothing to say
 * about a Rust crate or a doc page, and that is not an unswept surface.
 */
function classifyPath(file, map) {
  const normalized = String(file).replace(/^\.\//, "");
  const shared = Array.isArray(map.shared) ? map.shared : (map.shared && map.shared.paths) || [];
  if (matchesAny(normalized, shared)) {
    return { kind: "shared", surfaces: [] };
  }
  if (SPEC_RE.test(normalized)) {
    return { kind: "spec", surfaces: [], spec: normalized };
  }
  const ids = map.surfaces
    .filter((surface) => Array.isArray(surface.paths) && matchesAny(normalized, surface.paths))
    .map((surface) => surface.id);
  if (ids.length > 0) return { kind: "surface", surfaces: ids };
  const roots = (map.watch && map.watch.roots) || [];
  if (matchesAny(normalized, roots)) return { kind: "unclassified", surfaces: [] };
  return { kind: "ignored", surfaces: [] };
}

/**
 * Turn changed paths into the spec files a run should execute.
 *
 * @param {string[]} changed repo-relative paths
 * @param {object} map validated surface map
 * @param {Record<string, string[]>} specsBySurface surface id -> spec paths
 * @param {string[]} allSpecs every spec path, sorted
 * @returns {{ specs: string[], surfaces: string[], unclassified: string[],
 *             shared: boolean, selectedSpecs: string[] }}
 */
function selectSpecs(changed, map, specsBySurface, allSpecs) {
  const unclassified = [];
  const surfaces = new Set();
  const selected = new Set();
  let shared = false;
  for (const file of changed) {
    const verdict = classifyPath(file, map);
    if (verdict.kind === "shared") shared = true;
    else if (verdict.kind === "spec") {
      // A deleted spec is in the diff but not in the tree: selecting it would
      // hand Playwright a path that does not exist. A changed spec still
      // selects itself.
      if (allSpecs.includes(verdict.spec)) selected.add(verdict.spec);
    } else if (verdict.kind === "surface") {
      for (const id of verdict.surfaces) {
        surfaces.add(id);
        for (const spec of specsBySurface[id] || []) selected.add(spec);
      }
    } else if (verdict.kind === "unclassified") unclassified.push(file);
  }
  // A shared path or an unclassified one makes the targeted list unsafe to
  // trust: run everything. The unclassified list still reaches the caller, and
  // the CLI exits non-zero, so the fallback is loud rather than silent.
  const specs = shared || unclassified.length > 0 ? [...allSpecs] : [...selected].sort();
  return {
    specs,
    selectedSpecs: [...selected].sort(),
    surfaces: [...surfaces].sort(),
    unclassified,
    shared,
  };
}

module.exports = {
  QUARANTINE_TAG_PREFIX,
  SURFACE_TAG_PREFIX,
  quarantineTag,
  surfaceTag,
  today,
  isDate,
  validateQuarantine,
  isExpired,
  findQuarantineEntry,
  findQuarantineEntries,
  unknownQuarantineTags,
  describeQuarantine,
  validateSurfaceMap,
  globToRegExp,
  matchesGlob,
  matchesAny,
  surfaceTagsInSource,
  quarantineTagsInSource,
  classifyPath,
  selectSpecs,
};
