// The capture pass: screenshots for the QA studio.
//
// The collectors judge, this script only takes pictures. It opens the same
// seeded demo stack the collectors use, logs in as the demo accounts, and
// captures each selected surface at each (role, theme, width) cell into
// `captures/<surface>/<role>-<theme>-<width>.png`. The manifest it writes,
// `captures.json`, is what the pack builder joins to the collector findings.
//
// It does not start the stack or the web bundle. Boot them first:
//   scripts/e2e-stack.sh up
//   pnpm e2e:build-web
// then run it through `node e2e/qa-studio/build.mjs`, which does this pass
// between the collectors and the pack build. Standalone:
//   node e2e/qa-studio/capture.mjs --dry-run
//   node e2e/qa-studio/capture.mjs --out design/qa-<lane> --roles owner,technician
//
// Only the seeded demo accounts are captured. The account matrix mints the
// other four presets through the invite API with a per-run email, so there is
// no stable account for a separate pass to log in as; the matrix's findings for
// those roles still reach the pack, without a screenshot beside them.

import { chromium } from "playwright";
import { existsSync, mkdirSync, statSync, writeFileSync } from "node:fs";
import * as path from "node:path";
import { readTourIds, readJson, slug, stackUrls } from "./lib.mjs";

const REPO = path.resolve(import.meta.dirname, "..", "..");
const PASSWORD = "demo-password-123";
const THEME_KEY = "marula-theme";
const PORTAL_THEME_KEY = "marula-portal-theme";
const TOKENS_KEY = "marula-tokens";
const TOKENS_EXP_KEY = "marula-tokens-exp";

/** The seeded demo accounts, kept in step with e2e/quality/roles.ts. */
const SEEDED_STAFF = [
  { id: "owner", email: "owner@demo.local" },
  { id: "admin", email: "bookkeeper@demo.local" },
  { id: "dispatcher", email: "dispatcher@demo.local" },
  { id: "technician", email: "tech@demo.local" },
];
const PORTAL = { id: "portal", email: "portal@acme.demo" };

const DEFAULT_WIDTHS = ["1440x900", "390x844"];
const DEFAULT_THEMES = ["light", "dark"];
const DEFAULT_ROLES = ["owner", "technician", "portal"];

function parseArgs(argv) {
  const options = {
    out: "",
    roles: DEFAULT_ROLES,
    widths: DEFAULT_WIDTHS,
    themes: DEFAULT_THEMES,
    surfaces: "critical",
    resolved: "",
    limit: 0,
    viewportOnly: false,
    dryRun: false,
    quiet: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const value = argv[i + 1];
      if (value === undefined) throw new Error(`qa-studio capture: ${arg} needs a value`);
      i += 1;
      return value;
    };
    const list = (value) => value.split(",").map((entry) => entry.trim()).filter(Boolean);
    switch (arg) {
      case "--out":
        options.out = next();
        break;
      case "--roles":
        options.roles = list(next());
        break;
      case "--widths":
        options.widths = list(next());
        break;
      case "--themes":
        options.themes = list(next());
        break;
      case "--surfaces":
        options.surfaces = next();
        break;
      case "--resolved":
        options.resolved = next();
        break;
      case "--limit":
        options.limit = Number(next());
        break;
      case "--viewport-only":
        options.viewportOnly = true;
        break;
      case "--dry-run":
        options.dryRun = true;
        break;
      case "--quiet":
        options.quiet = true;
        break;
      case "--help":
      case "-h":
        printHelp();
        process.exit(0);
        break;
      default:
        throw new Error(`qa-studio capture: unknown argument ${arg}`);
    }
  }
  return options;
}

function printHelp() {
  console.log(`QA studio capture — screenshots for the pack

  node e2e/qa-studio/capture.mjs [options]

  --out <dir>          pack directory (required in practice; build.mjs passes it)
  --roles <ids>        seeded staff roles and/or "portal" (default ${DEFAULT_ROLES.join(",")})
  --widths <wxh>       viewports (default ${DEFAULT_WIDTHS.join(",")})
  --themes <names>     light,dark (default ${DEFAULT_THEMES.join(",")})
  --surfaces <spec>    critical, all, or a comma-separated list of ids/paths (default critical)
  --resolved <file>    JSON map of dynamic surface id -> concrete path
  --limit <n>          stop after n cells (a smoke run, not a full pack)
  --viewport-only      capture the viewport instead of the full page
  --dry-run            print the matrix and exit
  --quiet              only print the summary`);
}

function readResolved(file) {
  if (!file) return {};
  const data = readJson(file);
  if (data === null) throw new Error(`qa-studio capture: cannot read ${file}`);
  return data?.surfaces ?? data;
}

function selectSurfaces(inventory, spec, resolved) {
  const byId = new Map(inventory.map((surface) => [surface.id, surface]));
  const byPath = new Map(inventory.map((surface) => [surface.path, surface]));
  const picked = [];
  const skipped = [];
  const wanted = spec === "critical" || spec === "all" ? null : spec.split(",").map((entry) => entry.trim());
  for (const surface of inventory) {
    const selected =
      wanted === null
        ? surface.critical
        : wanted.some((entry) => entry === surface.id || entry === surface.path);
    if (!selected) continue;
    if (surface.dynamic) {
      const concrete = resolved?.[surface.id];
      if (typeof concrete === "string" && concrete.length > 0) {
        // A resolved path can be a one-time token too (the share surface is
        // dynamic); the same rule applies after resolution.
        if (concrete.startsWith("/s/")) {
          skipped.push({ surface: surface.id, reason: "one-time token surface: not captured into evidence" });
        } else {
          picked.push({ ...surface, path: concrete, inventoryPath: surface.path });
        }
      } else {
        skipped.push({
          surface: surface.id,
          reason: "dynamic route: the pack cannot invent a record id, so this surface has findings but no capture",
        });
      }
      continue;
    }
    if (surface.path.startsWith("/s/")) {
      // A one-time share token must never be written into local evidence.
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

function roleForSurface(surface, roles) {
  if (surface.auth === "public") return "public";
  if (surface.auth === "portal") return roles.includes("portal") ? "portal" : null;
  return null;
}

function staffRoles(roles) {
  return roles.filter((role) => SEEDED_STAFF.some((entry) => entry.id === role));
}

function cellsFor(surfaces, roles, widths, themes) {
  const staff = staffRoles(roles);
  const cells = [];
  for (const surface of surfaces) {
    if (surface.auth === "staff") {
      for (const role of staff) cells.push({ surface, role });
    } else {
      const role = roleForSurface(surface, roles);
      if (role) cells.push({ surface, role });
    }
  }
  const total = cells.length * widths.length * themes.length;
  return { cells, total };
}

/** Login through the context's cookie jar, the shape the collectors use. */
async function login(ctx, apiUrl, email, portal) {
  const pathname = portal ? "/api/v1/portal/login" : "/api/v1/auth/login";
  let last = "";
  for (let attempt = 0; attempt < 20; attempt += 1) {
    const response = await ctx.request.post(`${apiUrl}${pathname}`, {
      data: { email, password: PASSWORD },
    });
    if (response.ok()) return response.json();
    last = `${response.status()} ${await response.text()}`;
    if (response.status() !== 401 && response.status() !== 429) break;
    await new Promise((resolve) => setTimeout(resolve, 3000));
  }
  throw new Error(`login failed for ${email}: ${last}`);
}

/**
 * Answer session refreshes from the token this run already holds. A capture
 * pass hard-loads the same origin many times from one IP; without this the
 * durable auth gate throttles the rotations and the captures show the login
 * page instead of the surface. Same policy as e2e/helpers/harness.ts
 * pinRefresh, kept here because this script is plain node.
 */
async function pinRefresh(ctx, refreshPath, first, renew) {
  let pair = first;
  let expiresAt = Date.now() + first.expires_in * 1000;
  await ctx.route(`**${refreshPath}`, async (route) => {
    if (Date.now() > expiresAt - 60_000) {
      pair = await renew();
      expiresAt = Date.now() + pair.expires_in * 1000;
    }
    await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(pair) });
  });
}

async function settle(page) {
  await page.waitForLoadState("domcontentloaded").catch(() => {});
  await page.locator("main, [role=main]").first().waitFor({ timeout: 8000 }).catch(() => {});
  await page.waitForTimeout(250);
}

async function captureRole({ browser, role, surfaces, widths, themes, urls, out, options, tourIds, shots, failures }) {
  const portal = role === "portal";
  const seeds = portal ? [PORTAL] : SEEDED_STAFF;
  const account = seeds.find((entry) => entry.id === role);
  if (!account) throw new Error(`qa-studio capture: no seeded account for role ${role}`);

  const ctx = await browser.newContext({ baseURL: urls.webUrl, viewport: { width: 1440, height: 900 } });
  try {
    const tokens = await login(ctx, urls.apiUrl, account.email, portal);
    await pinRefresh(
      ctx,
      portal ? "/api/v1/portal/refresh" : "/api/v1/auth/refresh",
      tokens,
      () => login(ctx, urls.apiUrl, account.email, portal),
    );

    for (const theme of themes) {
      for (const width of widths) {
        const [widthPx, heightPx] = width.split("x").map(Number);
        if (!widthPx || !heightPx) throw new Error(`qa-studio capture: bad width ${width}`);
        const page = await ctx.newPage();
        await page.setViewportSize({ width: widthPx, height: heightPx });
        await page.addInitScript(
          (seed) => {
            if (seed.portal) {
              window.localStorage.setItem(seed.themeKey, seed.theme);
              return;
            }
            window.localStorage.setItem(seed.tokensKey, seed.tokens);
            window.localStorage.setItem(seed.expKey, seed.exp);
            window.localStorage.setItem(seed.themeKey, seed.theme);
            if (seed.toursKey && seed.tours.length > 0) {
              window.localStorage.setItem(seed.toursKey, JSON.stringify(seed.tours));
            }
          },
          {
            portal,
            tokensKey: TOKENS_KEY,
            expKey: TOKENS_EXP_KEY,
            tokens: JSON.stringify(tokens),
            exp: String(Date.now() + tokens.expires_in * 1000 - 30_000),
            themeKey: portal ? PORTAL_THEME_KEY : THEME_KEY,
            theme: portal ? (theme === "dark" ? "dark" : "sand") : theme,
            toursKey: tourIds.length > 0 ? "marula-tours-completed" : "",
            tours: tourIds,
          },
        );

        try {
          for (const surface of surfaces) {
            if (options.limit > 0 && shots.length + failures.length >= options.limit) return;
            const file = path.join("captures", slug(surface.id), `${slug(role)}-${theme}-${width}.png`);
            const absolute = path.join(out, file);
            mkdirSync(path.dirname(absolute), { recursive: true });
            const started = Date.now();
            try {
              const response = await page.goto(surface.path, { waitUntil: "domcontentloaded", timeout: 30_000 });
              await settle(page);
              await page.screenshot({ path: absolute, fullPage: !options.viewportOnly });
              const landed = new URL(page.url()).pathname;
              const sessionLost = landed === "/login" || landed === "/portal/login";
              shots.push({
                surface: surface.id,
                path: surface.inventoryPath ?? surface.path,
                role,
                theme,
                width,
                file: file.split(path.sep).join("/"),
                status: response?.status() ?? 0,
                landed,
                sessionLost,
                bytes: statSync(absolute).size,
                durationMs: Date.now() - started,
              });
            } catch (error) {
              failures.push({
                surface: surface.id,
                path: surface.inventoryPath ?? surface.path,
                role,
                theme,
                width,
                error: error instanceof Error ? error.message : String(error),
              });
            }
            if (!options.quiet) {
              const done = shots.length + failures.length;
              console.log(`[qa-studio capture] ${done} ${role} ${theme} ${width} ${surface.path}`);
            }
          }
        } finally {
          await page.close().catch(() => {});
        }
      }
    }
  } finally {
    await ctx.close().catch(() => {});
  }
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  if (!options.out) throw new Error("qa-studio capture: --out is required (build.mjs supplies it)");
  const knownRoles = new Set([...SEEDED_STAFF.map((entry) => entry.id), "portal", "public"]);
  const unknownRoles = options.roles.filter((role) => !knownRoles.has(role));
  if (unknownRoles.length > 0) {
    throw new Error(
      `qa-studio capture: no seeded account for ${unknownRoles.join(", ")}; use ${[...knownRoles].join(", ")}`,
    );
  }
  const badWidth = options.widths.find((width) => !/^\d+x\d+$/.test(width));
  if (badWidth) throw new Error(`qa-studio capture: width must look like 1440x900, got ${badWidth}`);
  const badTheme = options.themes.find((theme) => !/^[a-z0-9-]+$/.test(theme));
  if (badTheme) throw new Error(`qa-studio capture: theme must be a plain name, got ${badTheme}`);
  const out = path.resolve(REPO, options.out);
  const urls = stackUrls(REPO);
  const inventoryFile = path.join(REPO, "e2e/quality/surface-inventory.json");
  const inventory = readJson(inventoryFile)?.surfaces;
  if (!inventory?.length) throw new Error(`qa-studio capture: cannot read ${inventoryFile}`);
  const resolved = readResolved(options.resolved ? path.resolve(REPO, options.resolved) : "");
  const { surfaces, skipped } = selectSurfaces(inventory, options.surfaces, resolved);
  const { cells, total } = cellsFor(surfaces, options.roles, options.widths, options.themes);
  const tourIds = readTourIds(REPO);

  if (options.dryRun) {
    console.log("[qa-studio capture] plan");
    console.log(`  out        ${out}`);
    console.log(`  web        ${urls.webUrl}`);
    console.log(`  api        ${urls.apiUrl}`);
    console.log(`  roles      ${options.roles.join(", ")}`);
    console.log(`  widths     ${options.widths.join(", ")}`);
    console.log(`  themes     ${options.themes.join(", ")}`);
    console.log(`  surfaces   ${surfaces.length} selected, ${skipped.length} skipped`);
    console.log(`  cells      ${cells.length} surface/role pairs × ${options.widths.length} widths × ${options.themes.length} themes = ${total}`);
    if (tourIds.length === 0) console.log("  warning    no tour ids found; a first-visit tour may cover a capture");
    for (const entry of skipped) console.log(`  skip       ${entry.surface}: ${entry.reason}`);
    return;
  }

  if (!existsSync(path.join(out, "quality"))) {
    console.log(`[qa-studio capture] no quality/ under ${out}: run the collectors (build.mjs does) or the pack will have screenshots without findings`);
  }

  const shots = [];
  const failures = [];
  const started = Date.now();
  let browser;
  try {
    browser = await chromium.launch();
    for (const role of options.roles.filter((entry) => entry !== "public")) {
      const roleSurfaces =
        role === "portal"
          ? surfaces.filter((surface) => surface.auth === "portal")
          : surfaces.filter((surface) => surface.auth === "staff");
      if (roleSurfaces.length === 0) {
        console.log(`[qa-studio capture] ${role}: no matching surface in this selection`);
        continue;
      }
      await captureRole({
        browser,
        role,
        surfaces: roleSurfaces,
        widths: options.widths,
        themes: options.themes,
        urls,
        out,
        options,
        tourIds,
        shots,
        failures,
      }).catch((error) => {
        // A role that cannot log in or launch loses its own cells, not the
        // manifest: every other role's captures still reach the pack.
        failures.push({
          surface: "*",
          role,
          theme: "*",
          width: "*",
          error: error instanceof Error ? error.message : String(error),
        });
      });
    }

    // Public surfaces carry no session, so they never enter the role loop.
    const publicSurfaces = surfaces.filter((surface) => surface.auth === "public");
    if (publicSurfaces.length > 0) {
      const ctx = await browser.newContext({ baseURL: urls.webUrl });
      try {
        for (const surface of publicSurfaces) {
          if (options.limit > 0 && shots.length + failures.length >= options.limit) break;
          shots.push(
            ...(await capturePublic({
              ctx,
              surface,
              themes: options.themes,
              widths: options.widths,
              out,
              options,
              failures,
            })),
          );
        }
      } finally {
        await ctx.close().catch(() => {});
      }
    }
  } finally {
    await browser?.close().catch(() => {});
  }

  const matrix = {
    roles: options.roles,
    widths: options.widths,
    themes: options.themes,
    surfaces: options.surfaces,
    cells: total,
  };
  const manifest = {
    generated: new Date().toISOString(),
    webUrl: urls.webUrl,
    apiUrl: urls.apiUrl,
    matrix,
    shots,
    failures,
    skipped,
  };
  mkdirSync(out, { recursive: true });
  writeFileSync(path.join(out, "captures.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(
    `[qa-studio capture] ${shots.length} captured, ${failures.length} failed, ${skipped.length} skipped in ` +
      `${((Date.now() - started) / 1000).toFixed(1)}s → ${path.join(out, "captures.json")}`,
  );
  if (failures.length > 0) {
    for (const failure of failures.slice(0, 10)) {
      console.log(`  failed ${failure.role} ${failure.theme} ${failure.width} ${failure.path}: ${failure.error}`);
    }
  }
}

/** Public surfaces: no login, still themed and still one cell per width. */
async function capturePublic({ ctx, surface, themes, widths, out, options, failures }) {
  const shots = [];
  for (const theme of themes) {
    for (const width of widths) {
      const [widthPx, heightPx] = width.split("x").map(Number);
      const page = await ctx.newPage();
      const file = path.join("captures", slug(surface.id), `public-${theme}-${width}.png`);
      const absolute = path.join(out, file);
      mkdirSync(path.dirname(absolute), { recursive: true });
      try {
        await page.setViewportSize({ width: widthPx, height: heightPx });
        await page.addInitScript(
          (seed) => window.localStorage.setItem(seed.key, seed.theme),
          { key: THEME_KEY, theme },
        );
        const response = await page.goto(surface.path, { waitUntil: "domcontentloaded", timeout: 30_000 });
        await settle(page);
        await page.screenshot({ path: absolute, fullPage: !options.viewportOnly });
        shots.push({
          surface: surface.id,
          path: surface.inventoryPath ?? surface.path,
          role: "public",
          theme,
          width,
          file: file.split(path.sep).join("/"),
          status: response?.status() ?? 0,
          landed: new URL(page.url()).pathname,
          sessionLost: false,
          bytes: statSync(absolute).size,
        });
      } catch (error) {
        failures.push({
          surface: surface.id,
          path: surface.inventoryPath ?? surface.path,
          role: "public",
          theme,
          width,
          error: error instanceof Error ? error.message : String(error),
        });
      } finally {
        await page.close().catch(() => {});
      }
    }
  }
  return shots;
}

main().catch((error) => {
  console.error(`[qa-studio capture] ${error instanceof Error ? error.message : String(error)}`);
  process.exit(1);
});
