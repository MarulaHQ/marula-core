// Interaction sweep: the "do all the buttons work" layer.
//
// Not part of `pnpm e2e`. It mutates, so it needs its own stack run:
//
//   scripts/e2e-stack.sh up
//   QUALITY_INTERACTIONS=1 QUALITY_MUTATING_STACK=1 \
//     pnpm exec playwright test --config=e2e/playwright.config.ts \
//     --project=quality --grep @interactions --workers=1
//
// Report-only by default: findings are written to the evidence directory and
// the run stays green. `QUALITY_INTERACTIONS_GATE=1` fails the run on any
// finding the baseline does not cover; a false positive fails it exactly like a
// dead control, so the instrument has to be trusted before the switch is set.
// `QUALITY_UPDATE_BASELINE=1` records the current findings, with an owner and
// an expiry, exactly like the read-only sweep.
import { test, expect } from "@playwright/test";
import { writeFileSync } from "node:fs";
import * as path from "node:path";
import { WEB_URL } from "../helpers/api";
import { loginContext, seedAuth } from "../helpers/harness";
import { suppressAutoTours } from "../helpers/tours";
import { evidenceDir } from "../helpers/evidence";
import { CRITICAL_SURFACES } from "../quality/surface-inventory";
import { CONTROL_LIMIT, enumerateControls, sweepInteractions, type InteractionReport } from "../quality/interactions";
import { judge, loadBaseline, record, saveBaseline } from "../quality/baseline";
import { INTERACTION_CHECKS, type Finding } from "../quality/findings";
import { installQuarantine } from "../helpers/quarantine";

installQuarantine(test);

const VIEWPORT = "1440x900";
const ENABLED = process.env.QUALITY_INTERACTIONS === "1";
const OWN_STACK = process.env.QUALITY_MUTATING_STACK === "1";
const GATE = process.env.QUALITY_INTERACTIONS_GATE === "1";
const UPDATE = process.env.QUALITY_UPDATE_BASELINE === "1";

// Critical surfaces this phase can open as the demo owner on a disposable
// stack. Dynamic and portal routes wait for the account matrix.
const TARGETS = CRITICAL_SURFACES.filter(
  (surface) => !surface.dynamic && surface.auth === "staff" && surface.path !== "/dev",
);

test.describe("@interactions dead-control sweep", { tag: "@surface:sweep" }, () => {
  test.skip(!ENABLED, "set QUALITY_INTERACTIONS=1 to run the mutating sweep");
  test.skip(!OWN_STACK, "set QUALITY_MUTATING_STACK=1 on a stack that the read-only sweep is not using");

  for (const surface of TARGETS) {
    test(`${surface.path}`, async ({ browser }, testInfo) => {
      test.setTimeout(180_000);
      if (UPDATE && testInfo.config.workers > 1) {
        throw new Error("QUALITY_UPDATE_BASELINE=1 needs --workers=1 (one read-modify-write of baseline.json)");
      }
      const ctx = await browser.newContext({ baseURL: WEB_URL, viewport: { width: 1440, height: 900 } });
      try {
        const page = await ctx.newPage();
        const tokens = await loginContext(ctx);
        await seedAuth(page, tokens, "light", null);
        // The rail ships icons-only until someone widens it. Its section rows
        // fold their pages only in the expanded layout: in icons-only there is
        // no disclosure to act on, so a row click is a no-op by construction.
        // Seed the expanded layout so the sweep measures the affordance where
        // it exists. The value is the same key the shell reads to decide.
        await page.addInitScript(() => window.localStorage.setItem("marula-rail-collapsed", "0"));
        // Suppress tours in this context only; the shared demo account's
        // tours.disabled switch is not this sweep's state to change.
        await suppressAutoTours(page);

        await page.goto(surface.path, { waitUntil: "domcontentloaded", timeout: 30_000 });
        await page.locator("main, [role=main]").first().waitFor({ timeout: 8_000 }).catch(() => {});
        await page.waitForTimeout(300);

        // A target that redirects to /login reports navigation success, and the
        // missing-main wait above swallowed it. Clicking that page's controls
        // and filing them under this surface would report a clean surface the
        // sweep never opened.
        const landed = new URL(page.url()).pathname.replace(/\/$/, "") || "/";
        const expected = surface.path.replace(/\/$/, "") || "/";
        const redirects: Finding[] =
          landed === expected
            ? []
            : [
                {
                  check: "unexpected-redirect",
                  severity: "error",
                  selector: "window",
                  message:
                    landed === "/login"
                      ? `${surface.path} rendered the login page (session lost or route broken)`
                      : `${surface.path} landed on ${landed}`,
                },
              ];

        const enumerated = redirects.length > 0 ? [] : await enumerateControls(page);
        // Same class as the zero-control failure: a capped enumeration that
        // never reached main means the page was not swept at all. A surface
        // with fewer controls than the limit and none in main has nothing to
        // starve (the search surface is an input, not a button), so the guard
        // is about the cap being spent before main, not about page emptiness.
        const mainCount = enumerated.filter((control) => control.fromMain).length;
        const railCount = enumerated.filter((control) => control.fromRail).length;
        if (enumerated.length > 0 && mainCount === 0 && enumerated.length >= CONTROL_LIMIT) {
          throw new Error(
            `${surface.path}: enumerated ${enumerated.length} controls (the limit) and none came from main — the rail consumed the budget`,
          );
        }
        const report: InteractionReport =
          redirects.length > 0
            ? { controls: [], findings: redirects }
            : await sweepInteractions(page, surface.path, enumerated);

        const dir = evidenceDir("quality");
        writeFileSync(
          path.join(dir, `interactions-${surface.id}.json`),
          `${JSON.stringify(
            {
              surface: surface.id,
              path: surface.path,
              generated: new Date().toISOString(),
              landmarks: {
                total: enumerated.length,
                main: mainCount,
                rail: railCount,
                other: enumerated.length - mainCount - railCount,
                revealed: enumerated.filter((control) => control.revealed).length,
              },
              controls: report.controls,
              findings: report.findings,
            },
            null,
            2,
          )}\n`,
        );

        // Attribution for the baseline: every finding is a 1440/light cell.
        let baseline = loadBaseline();
        if (UPDATE) {
          const owner = process.env.QUALITY_BASELINE_OWNER ?? "q1-sweep";
          const expires = new Date(Date.now() + 90 * 24 * 60 * 60 * 1000).toISOString().slice(0, 10);
          baseline = record(surface.id, "light", VIEWPORT, report.findings as Finding[], baseline, { owner, expires });
          saveBaseline(baseline);
        }

        const verdict = judge(surface.id, "light", VIEWPORT, report.findings as Finding[], baseline, {
          checks: INTERACTION_CHECKS,
        });
        const failed =
          verdict.unbaselined.length > 0 || verdict.expired.length > 0 || verdict.stale.length > 0;
        if (GATE && failed) {
          const lines = [
            ...verdict.unbaselined.map((f) => `${f.check} ${f.selector}: ${f.message}`),
            ...verdict.expired.map((e) => `EXPIRED baseline (${e.owner}): ${e.check} ${e.selector}`),
            ...verdict.stale.map(
              (e) => `STALE baseline (${e.owner}): ${e.check} ${e.selector} — fixed? remove it`,
            ),
          ];
          expect(lines, `${surface.path} interaction findings:\n${lines.join("\n")}`).toEqual([]);
        }
      } finally {
        await ctx.close();
      }
    });
  }
});

test("@interactions gate: the gate cannot run disarmed @surface:sweep", () => {
  // A scheduled job that sets the gate but loses one of the two switches would
  // skip every sweep test and exit green, which is the failure mode the gate
  // exists to prevent. Report-only runs (no gate) are unaffected.
  test.skip(!GATE, "report-only run: nothing to arm");
  expect(
    ENABLED && OWN_STACK,
    "QUALITY_INTERACTIONS_GATE=1 needs QUALITY_INTERACTIONS=1 and QUALITY_MUTATING_STACK=1",
  ).toBe(true);
});

test("@interactions accounting: the target set is non-empty and static @surface:sweep", () => {
  test.skip(!ENABLED, "set QUALITY_INTERACTIONS=1");
  expect(TARGETS.length).toBeGreaterThan(10);
  expect(TARGETS.every((surface) => !surface.dynamic)).toBe(true);
});

test("@interactions error attribution: a same-page throw is a control crash @surface:sweep", async ({ browser }) => {
  // A click that throws without changing the route must be a control crash.
  // Comparing the signature's short URL with page.url() made every click look
  // like a navigation, which downgraded this to a warning.
  test.skip(!ENABLED, "set QUALITY_INTERACTIONS=1");
  const ctx = await browser.newContext({ baseURL: WEB_URL });
  try {
    const page = await ctx.newPage();
    await page.setContent(
      "<!doctype html><html><body><main><button id=\"boom\" type=\"button\">Boom</button></main></body></html>",
    );
    await page.evaluate(() => {
      document.getElementById("boom")?.addEventListener("click", () => {
        throw new Error("boom from the control");
      });
    });
    const controls = await enumerateControls(page);
    const report = await sweepInteractions(page, "/", controls);
    const crashed = report.findings.find((finding) => finding.check === "control-crashed");
    expect(crashed, `findings: ${JSON.stringify(report.findings)}`).toBeTruthy();
  } finally {
    await ctx.close();
  }
});
