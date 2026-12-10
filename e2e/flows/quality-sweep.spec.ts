// The breadth sweep: every surface a browser can open, six widths, two themes.
//
// One test per surface per theme. It navigates once, then resizes in place and
// collects at each width — re-navigating per width is what would blow the
// budget. The browser never clicks a mutation or submits a form, so the run can
// use several workers against the shared demo stack. The only writes are the
// API fixtures a detail route needs to exist at all (a record id, a portal
// session, one minted scheduling link), built by e2e/quality/sweep-targets.ts.
//
// Findings are judged per viewport against e2e/quality/baseline.json. New
// errors fail the test; warnings are recorded and never block. `--workers=1`
// with `QUALITY_UPDATE_BASELINE=1` writes the baseline, because that write is a
// read-modify-write of one file.
//
// Surfaces the sweep still cannot open are not implied: they live in
// e2e/quality/sweep-skips.json with an owner and an expiry, and the accounting
// test at the bottom fails when one expires. Everything else is opened here.
import { test, expect, type Browser, type BrowserContext, type Page } from "@playwright/test";
import { mkdirSync, writeFileSync } from "node:fs";
import * as path from "node:path";
import { WEB_URL } from "../helpers/api";
import { THEME_KEY, loginContext, seedAuth } from "../helpers/harness";
import { suppressAutoTours } from "../helpers/tours";
import { analyzePage } from "../helpers/axe";
import { evidenceDir } from "../helpers/evidence";
import { SURFACES, type Surface } from "../quality/surface-inventory";
import { LAYOUT_VIEWPORTS, collectLayout, viewportKey, type Viewport } from "../quality/layout";
import { RuntimeCollector } from "../quality/runtime";
import { BREADTH_CHECKS, dedupe, type Finding } from "../quality/findings";
import { judge, loadBaseline, record, saveBaseline, type QualityBaseline } from "../quality/baseline";
import { portalSession } from "../quality/portal-session";
import {
  SKIP_IDS,
  SWEEP_SKIPS,
  attemptedSurfaces,
  buildSweepPlan,
  skipProblems,
  type SweepPlan,
} from "../quality/sweep-targets";
import { installQuarantine } from "../helpers/quarantine";

installQuarantine(test);

type Theme = "light" | "dark";
const THEMES: Theme[] = ["light", "dark"];
/** The portal's own persisted theme (apps/web/lib/portal-theme.ts). */
const PORTAL_THEME_KEY = "marula-portal-theme";

/** Every surface this sweep tries to open, in inventory order. */
const TARGETS = attemptedSurfaces();
const UPDATE = process.env.QUALITY_UPDATE_BASELINE === "1";

/**
 * The resolved plan is built once per worker, before the first test body. Test
 * titles come from the inventory (they must exist at load time); concrete ids
 * come from the API, which is why the promise is created in beforeAll and
 * awaited inside each test rather than at module load (`--list` must not dial
 * the stack).
 */
let planPromise: Promise<SweepPlan> | null = null;
function thePlan(): Promise<SweepPlan> {
  planPromise ??= buildSweepPlan();
  return planPromise;
}
test.beforeAll(async () => {
  // Two logins may each have to wait out the durable auth gate (up to 60 s of
  // backoff) before ~25 list calls resolve the plan. The per-test timeout does
  // not cover a hook.
  test.setTimeout(300_000);
  await thePlan();
});

async function settle(page: Page): Promise<void> {
  await page.waitForLoadState("domcontentloaded").catch(() => {});
  await page.locator("main, [role=main]").first().waitFor({ timeout: 8_000 }).catch(() => {});
  await page.waitForTimeout(250);
}

async function openSurface(
  browser: Browser,
  surface: Surface,
  theme: Theme,
): Promise<{ ctx: BrowserContext; page: Page }> {
  const ctx = await browser.newContext({ baseURL: WEB_URL, viewport: { width: 1440, height: 900 } });
  try {
    const page = await ctx.newPage();

    if (surface.auth === "portal") {
      // The portal keeps its tokens in memory and rotates through an httpOnly
      // cookie, so the context's own request jar is the session. It also has its
      // own theme (sand/dark), scoped to the portal root and never the staff app.
      await portalSession(ctx);
      await page.addInitScript(
        ([key, value]) => window.localStorage.setItem(key, value),
        [PORTAL_THEME_KEY, theme === "dark" ? "dark" : "sand"] as unknown as [string, string],
      );
    } else if (surface.auth === "staff") {
      const tokens = await loginContext(ctx);
      await seedAuth(page, tokens, theme, null);
      // Tours are per-user state on the server; the demo stack arms them on the
      // first visit. Suppress them per context instead of writing the shared
      // user's tours.disabled switch: four workers would race on that one row,
      // and a per-cell restore could re-arm tours under a peer mid-sweep.
      await suppressAutoTours(page);
    } else {
      await page.addInitScript(
        ([key, value]) => window.localStorage.setItem(key, value),
        [THEME_KEY, theme] as unknown as [string, string],
      );
    }

    return { ctx, page };
  } catch (error) {
    // A login that fails here would otherwise leak the context: the caller only
    // takes ownership on success.
    await ctx.close().catch(() => {});
    throw error;
  }
}

function axeFindings(violations: Awaited<ReturnType<typeof analyzePage>>): Finding[] {
  return violations
    .filter((violation) => violation.impact === "critical")
    .flatMap((violation) => {
      // One finding per affected node: a second element added to an accepted
      // violation is a new error, not the same one with different detail.
      const nodes = violation.nodes.length > 0 ? violation.nodes : [{ target: [] as string[] }];
      return nodes.map((node) => ({
        check: "axe-critical" as const,
        severity: "error" as const,
        selector: node.target.join(" ") || "document",
        message: `axe ${violation.id}: ${violation.help}`,
        detail: { rule: violation.id, nodes: violation.nodes.length },
      }));
    });
}

function writeRecord(surface: Surface, theme: Theme, payload: unknown): void {
  const dir = path.join(evidenceDir("quality"));
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, `${surface.id}-${theme}.json`), `${JSON.stringify(payload, null, 2)}\n`);
}

/** Apply update mode once per cell, re-reading the file so parallel-safe mode
 *  (one worker) never drops a previous cell. */
function recordCell(
  surface: Surface,
  theme: Theme,
  viewport: Viewport,
  findings: Finding[],
  baseline: QualityBaseline,
): QualityBaseline {
  const owner = process.env.QUALITY_BASELINE_OWNER ?? "q1-sweep";
  const expires = new Date(Date.now() + 90 * 24 * 60 * 60 * 1000).toISOString().slice(0, 10);
  const next = record(surface.id, theme, viewportKey(viewport), findings, baseline, { owner, expires });
  saveBaseline(next);
  return next;
}

/** The record's actor label: who the sweep opened the surface as. */
function actorFor(surface: Surface): "owner" | "portal" | "public" {
  return surface.auth === "staff" ? "owner" : surface.auth === "portal" ? "portal" : "public";
}

/** A one-time token must not reach evidence or baseline text. */
function shownPath(surface: Surface, pathname: string): string {
  return surface.path.startsWith("/s/") ? surface.path : pathname;
}

for (const theme of THEMES) {
  for (const surface of TARGETS) {
    test(`[${theme}] ${surface.path}`, async ({ browser }, testInfo) => {
      test.setTimeout(120_000);
      if (UPDATE && testInfo.config.workers > 1) {
        throw new Error("QUALITY_UPDATE_BASELINE=1 needs --workers=1 (one read-modify-write of baseline.json)");
      }

      const plan = await thePlan();
      const target = plan.byId.get(surface.id);
      if (!target) {
        const failure = plan.failures.find((entry) => entry.id === surface.id);
        throw new Error(
          `${surface.path} could not be opened: ${failure?.reason ?? "no resolved target"}`,
        );
      }

      let baseline = loadBaseline();
      const { ctx, page } = await openSurface(browser, surface, theme);
      const runtime = new RuntimeCollector(page, { expectAuth: surface.auth !== "public" });
      runtime.start();

      const collected: Array<{ viewport: string; findings: Finding[] }> = [];
      const failures: string[] = [];
      const navigationFindings: Finding[] = [];

      try {
        await page.goto(target.path, { waitUntil: "domcontentloaded", timeout: 30_000 });
        await settle(page);

        const landed = new URL(page.url()).pathname.replace(/\/$/, "") || "/";
        const expected = (target.redirectsTo ?? target.path).replace(/\/$/, "") || "/";
        if (landed !== expected) {
          navigationFindings.push({
            check: "unexpected-redirect",
            severity: "error",
            selector: "window",
            message:
              surface.auth === "staff" && landed === "/login"
                ? `${surface.path} rendered the login page (session lost or route broken)`
                : `${surface.path} landed on ${shownPath(surface, landed)}, expected ${
                    target.redirectsTo ?? surface.path
                  }`,
          });
        }

        if (target.redirectsTo) {
          // The route's whole job is the redirect: there is no rendering of its
          // own to measure, and the destination is swept under its own id.
          for (const finding of navigationFindings) {
            failures.push(`${viewportKey(LAYOUT_VIEWPORTS[0]!)} ${finding.check} ${finding.selector}: ${finding.message}`);
          }
          writeRecord(surface, theme, {
            surface: surface.id,
            // The inventory path, never the resolved one: a concrete
            // /s/<raw-token> must not land in an evidence file.
            path: surface.path,
            theme,
            actor: actorFor(surface),
            checks: ["redirect"],
            generated: new Date().toISOString(),
            redirectedTo: landed,
            viewports: [],
          });
          expect(failures, `${surface.path} (${theme}) findings:\n${failures.join("\n")}`).toEqual([]);
          return;
        }

        for (const [index, viewport] of LAYOUT_VIEWPORTS.entries()) {
          const key = viewportKey(viewport);
          await page.setViewportSize({ width: viewport.width, height: viewport.height });
          await page.waitForTimeout(180);

          const findings = [
            ...(index === 0 ? navigationFindings : []),
            ...(await collectLayout(page, viewport)),
          ];

          // axe is expensive; desktop and phone are the two shapes that differ
          // structurally. The intermediate widths still get layout + runtime.
          if (index === 0 || index === LAYOUT_VIEWPORTS.length - 1) {
            // An axe failure is not "no violations": let it fail the cell.
            const violations = await analyzePage(page);
            findings.push(...axeFindings(violations));
          }

          // Drain the runtime collector after every awaited check: the axe
          // pass can raise a page error, and it belongs to this cell.
          findings.push(...runtime.collect());

          const unique = dedupe(findings);
          collected.push({ viewport: key, findings: unique });

          if (UPDATE) {
            baseline = recordCell(surface, theme, viewport, unique, baseline);
          }

          const verdict = judge(surface.id, theme, key, unique, baseline, { checks: BREADTH_CHECKS });
          for (const finding of verdict.unbaselined) {
            failures.push(`${key} ${finding.check} ${finding.selector}: ${finding.message}`);
          }
          for (const entry of verdict.expired) {
            failures.push(`${key} EXPIRED baseline (${entry.owner}): ${entry.check} ${entry.selector}`);
          }
          for (const entry of verdict.stale) {
            failures.push(`${key} STALE baseline (${entry.owner}): ${entry.check} ${entry.selector} — fixed? remove it`);
          }
        }

        writeRecord(surface, theme, {
          surface: surface.id,
          // The inventory path, never the resolved one: a concrete
          // /s/<raw-token> must not land in an evidence file.
          path: surface.path,
          theme,
          actor: actorFor(surface),
          checks: ["layout", "console", "axe"],
          generated: new Date().toISOString(),
          viewports: collected,
        });

        if (failures.length > 0) {
          expect(failures, `${surface.path} (${theme}) findings:\n${failures.join("\n")}`).toEqual([]);
        }
      } finally {
        runtime.stop();
        await ctx.close();
      }
    });
  }
}

test("resolved plan: every attempted surface has a concrete path @surface:sweep", async () => {
  const plan = await thePlan();
  expect(
    plan.failures.map((failure) => `${failure.id} (${failure.path}): ${failure.reason}`),
    "a dynamic route whose record fixture could not be resolved",
  ).toEqual([]);
  expect(plan.targets.length, "one target per attempted surface").toBe(TARGETS.length);
  const unresolved = plan.targets.filter((target) => target.path.includes("["));
  expect(unresolved.map((target) => target.path), "unsubstituted dynamic segments").toEqual([]);
  const missing = plan.targets.filter((target) => !SURFACES.some((surface) => surface.id === target.surface.id));
  expect(missing.map((target) => target.surface.id), "targets outside the inventory").toEqual([]);
});

test("inventory accounting: every surface is swept or skipped for a stated reason @surface:sweep", () => {
  expect(skipProblems(), "sweep-skips.json needs a reason, an owner and a live expiry per entry").toEqual([]);

  const accounted = TARGETS.length + SWEEP_SKIPS.length;
  expect(accounted, "swept + skipped must equal the inventory").toBe(SURFACES.length);

  const overlap = TARGETS.filter((surface) => SKIP_IDS.has(surface.id));
  expect(overlap.map((surface) => surface.id), "a surface cannot be swept and skipped").toEqual([]);

  const unknown = SWEEP_SKIPS.filter((skip) => !SURFACES.some((surface) => surface.id === skip.id));
  expect(unknown.map((skip) => skip.id), "skip entries that no longer exist").toEqual([]);

  console.log(
    `[quality] ${TARGETS.length} of ${SURFACES.length} surfaces swept ` +
      `(${TARGETS.length * THEMES.length} tests); ${SWEEP_SKIPS.length} skipped with an owner and an expiry`,
  );
});
