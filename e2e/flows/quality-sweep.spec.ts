// The breadth sweep: every static surface, six widths, two themes.
//
// One test per surface per theme. It navigates once, then resizes in place and
// collects at each width — re-navigating per width is what would blow the
// budget. Read-only: no clicks that mutate, no form submissions, so the run can
// use several workers against the shared demo stack.
//
// Findings are judged per viewport against e2e/quality/baseline.json. New
// errors fail the test; warnings are recorded and never block. `--workers=1`
// with `QUALITY_UPDATE_BASELINE=1` writes the baseline, because that write is a
// read-modify-write of one file.
//
// Skipped on purpose, and counted by the accounting test at the bottom:
// dynamic routes need a real record id, portal routes need a portal session,
// and the two token surfaces need a minted token. Those arrive with the account
// matrix and the studio, not here.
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

type Theme = "light" | "dark";
const THEMES: Theme[] = ["light", "dark"];

/** Surfaces this phase cannot open without a record, a portal session or a
 *  minted token. Each reason is explicit so the gap is visible, not implied. */
const SKIP = new Map<string, string>();
for (const surface of SURFACES) {
  if (surface.dynamic) SKIP.set(surface.id, "needs a real record id");
  else if (surface.auth === "portal") SKIP.set(surface.id, "needs a portal session (account matrix)");
  else if (surface.path === "/") SKIP.set(surface.id, "redirects to /today");
  else if (surface.path === "/dev") SKIP.set(surface.id, "env-gated dev tooling");
  else if (surface.path === "/share") SKIP.set(surface.id, "needs a one-time share token");
  else if (surface.path === "/welcome") SKIP.set(surface.id, "org setup wizard, redirects once configured");
}
const TARGETS = SURFACES.filter((surface) => !SKIP.has(surface.id));

const UPDATE = process.env.QUALITY_UPDATE_BASELINE === "1";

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
  const page = await ctx.newPage();

  if (surface.auth === "staff") {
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

for (const theme of THEMES) {
  for (const surface of TARGETS) {
    test(`[${theme}] ${surface.path}`, async ({ browser }, testInfo) => {
      test.setTimeout(120_000);
      if (UPDATE && testInfo.config.workers > 1) {
        throw new Error("QUALITY_UPDATE_BASELINE=1 needs --workers=1 (one read-modify-write of baseline.json)");
      }

      let baseline = loadBaseline();
      const { ctx, page } = await openSurface(browser, surface, theme);
      const runtime = new RuntimeCollector(page, { expectAuth: surface.auth === "staff" });
      runtime.start();

      const collected: Array<{ viewport: string; findings: Finding[] }> = [];
      const failures: string[] = [];
      const navigationFindings: Finding[] = [];

      try {
        await page.goto(surface.path, { waitUntil: "domcontentloaded", timeout: 30_000 });
        await settle(page);

        const landed = new URL(page.url()).pathname.replace(/\/$/, "") || "/";
        const expected = surface.path.replace(/\/$/, "") || "/";
        if (landed !== expected) {
          const redirect: Finding = {
            check: "unexpected-redirect",
            severity: "error",
            selector: "window",
            message:
              surface.auth === "staff" && landed === "/login"
                ? `${surface.path} rendered the login page (session lost or route broken)`
                : `${surface.path} landed on ${landed}`,
          };
          navigationFindings.push(redirect);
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
          path: surface.path,
          theme,
          actor: surface.auth === "staff" ? "owner" : "public",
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

test("inventory accounting: every surface is swept or skipped for a stated reason", () => {
  const accounted = TARGETS.length + SKIP.size;
  expect(accounted, "swept + skipped must equal the inventory").toBe(SURFACES.length);
  const unknown = [...SKIP.keys()].filter((id) => !SURFACES.some((surface) => surface.id === id));
  expect(unknown, "skip entries that no longer exist").toEqual([]);
  console.log(
    `[quality] ${TARGETS.length} surfaces swept, ${SKIP.size} skipped across ${THEMES.length} themes = ${TARGETS.length * THEMES.length} tests`,
  );
});
