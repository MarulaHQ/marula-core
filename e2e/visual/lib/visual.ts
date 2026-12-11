// Shared machinery for the visual baselines: one context per state, one
// settled frame, and the volatility masking every state inherits.
//
// Determinism order matters. Login and preference resets happen through the
// context's request jar BEFORE the first navigation, the clock is pinned
// before the document boots, and the screenshot waits for fonts plus a quiet
// window after the state's own readiness selector appears.
import { expect, type Browser, type Page } from "@playwright/test";
import { WEB_URL } from "../../helpers/api";
import { loginContext, seedAuth, type Theme } from "../../helpers/harness";
import { resetSurfacePrefs } from "../../helpers/prefs";
import { suppressAutoTours } from "../../helpers/tours";

/** Pinned at module load: a test can never straddle a minute boundary. The
 *  demo data is seeded relative to the stack's boot, not to this instant, so
 *  the pin does not try to match it — time-derived text is masked below. */
const RUN_TIME = new Date();

export interface VisualPage {
  page: Page;
  close: () => Promise<void>;
}

export interface VisualTolerance {
  maxDiffPixels?: number;
  threshold?: number;
  /** Required whenever a state is looser than the global budget. It is the
   *  sentence a reviewer reads to decide whether the tolerance is earned. */
  reason?: string;
}

/**
 * A fresh, authenticated context at the state's own viewport.
 *
 * The viewport is set on the context, not applied after load: a media query is
 * then measured where the document first laid out, which is the condition the
 * baseline is supposed to record.
 */
export async function openVisualPage(
  browser: Browser,
  theme: Theme,
  viewport: { width: number; height: number },
): Promise<VisualPage> {
  const ctx = await browser.newContext({
    baseURL: WEB_URL,
    viewport,
    deviceScaleFactor: 1,
    locale: "en-US",
    timezoneId: "UTC",
    colorScheme: theme,
    reducedMotion: "reduce",
  });
  try {
    const page = await ctx.newPage();
    const tokens = await loginContext(ctx);

    // Tours are server state and the demo stack arms them on the first visit.
    // Suppress them for THIS context from the client-local completed list
    // (e2e/helpers/tours.ts) instead of writing `tours.disabled` into the
    // shared demo owner, which nothing would restore (e2e/README.md, order
    // independence). The app merges that list with the server setting.
    await suppressAutoTours(page);
    // Saved view/columns/filters are user state; a previous case that ended on
    // a filtered tab would change this baseline.
    await resetSurfacePrefs(tokens.access_token);

    await seedAuth(page, tokens, theme, null);
    // The rail is the shell's largest moving piece. Pin the collapsed state
    // explicitly instead of inheriting "no saved choice": a product default
    // change would otherwise silently rewrite every shell baseline.
    await page.addInitScript(() => {
      try {
        window.localStorage.setItem("marula-rail-collapsed", "1");
      } catch {
        // Storage unavailable: the app defaults to collapsed on its own.
      }
    });
    await page.clock.setFixedTime(RUN_TIME);
    return { page, close: () => ctx.close() };
  } catch (error) {
    await ctx.close().catch(() => {});
    throw error;
  }
}

/** Wait for the state's own readiness selector, then for the two things that
 *  land after it: web fonts and one painted frame. */
export async function settle(page: Page, ready: string): Promise<void> {
  await page.locator(ready).first().waitFor({ state: "visible", timeout: 30_000 });
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
      }),
  );
  // A streamed delta arrives on its own schedule; 150ms is long enough for the
  // demo stack's first paint (the flow suite uses the same order of magnitude)
  // and short enough not to hide a genuinely missing region.
  await page.waitForTimeout(150);
}

/** Text that moves without the layout changing: seed-relative instants and
 *  every shape the kit's `TimeKind` draws (packages/ui/src/lib/time.ts). A
 *  clock time is included: the demo seeds some rows as `now - 6h`, so the
 *  minute changes between runs even when the date does not. */
const RELATIVE_TIME = /^(just now|\d+\s*[mhd]\s+ago)$/;
const MONTH = "(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*";
const WEEKDAY = "(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)[a-z]*";
const DATE_LIKE = new RegExp(
  "^(?:" +
    // Thursday, December 8
    `${WEEKDAY},\\s+${MONTH}\\s+\\d{1,2}` +
    // Thursday, 8 December
    `|${WEEKDAY},\\s+\\d{1,2}\\s+${MONTH}` +
    // Thu 18
    `|${WEEKDAY}\\s+\\d{1,2}` +
    // December 8, and December 8, 14:33
    `|${MONTH}\\s+\\d{1,2}(?:,?\\s+\\d{1,2}:\\d{2})?` +
    // 18 Oct, 18 Oct 2026, 18 Oct 2026, 14:33
    `|\\d{1,2}\\s+${MONTH}(?:\\s+\\d{4})?(?:,?\\s+\\d{1,2}:\\d{2})?` +
    // October 2026
    `|${MONTH}\\s+\\d{4}` +
    // ISO date, or a bare clock time
    "|\\d{4}-\\d{2}-\\d{2}" +
    "|\\d{1,2}:\\d{2}(?::\\d{2})?" +
    ")$",
);
/** Text whose VALUE changes its WIDTH: countdowns the server recomputes from
 *  the clock on every request. Hiding (not masking) is the only stable option:
 *  a mask keeps the box, so a shrinking countdown still reflows the row.
 *
 *  The shape requires a duration, so a real title such as "Overdue review" is
 *  not a countdown; the interactive guard in `markVolatile` keeps even a
 *  duration-shaped title visible when it is the label of a button or link. */
const COUNTDOWN =
  /^(.*\d+[mhd](\s+\d+[mhd])?\s+(left|over|remaining)|.*SLA\s+(remaining|over|breached|paused).*)$/;

/** Components that render a time-derived value and expose a stable marker, so
 *  they are removed by identity instead of by text: the money ageing chip
 *  ("Overdue 23 days") and the kanban SLA pill. */
const VOLATILE_SELECTORS = ['[data-testid^="billing-ageing-"]', ".m-sla-pill"];

/**
 * Mark the elements this suite cannot compare, in one pass.
 *
 * `data-visual-hide="time"` (invisible): a `<time>` element or a leaf whose
 * whole text is a date or clock reading. The demo seed writes dates relative
 * to the moment the stack booted (`crates/core-db/src/demo.rs`), so an
 * absolute date changes every day and a "9m ago" reading changes with the gap
 * between boot and this run. The box is kept so grid placement and column
 * widths do not move; only the glyphs leave the comparison.
 *
 * `data-visual-hide="volatile"` (display:none): a countdown or SLA reading.
 * Elements with a stable marker (the money ageing chip, the kanban SLA pill)
 * are removed by selector. The rest are matched by shape — a duration with
 * "left", "over" or "remaining", or the SLA label — because the status bar and
 * the context panel render one without a marker. The server recomputes the
 * value at request time, so the label both moves and resizes; hiding it
 * removes the reflow while every neighbouring element stays in the comparison.
 * The 32-character cap keeps the mark on the reading and never on the row that
 * contains it.
 */
export async function markVolatile(page: Page): Promise<void> {
  await page.evaluate(
    ({ relative, dateLike, countdown, selectors }) => {
      const rel = new RegExp(relative);
      const date = new RegExp(dateLike);
      const count = new RegExp(countdown);
      for (const element of Array.from(
        document.querySelectorAll<HTMLElement>(selectors.join(",")),
      )) {
        element.setAttribute("data-visual-hide", "volatile");
      }
      for (const element of Array.from(document.querySelectorAll<HTMLElement>("*"))) {
        const text = (element.textContent ?? "").trim();
        // A countdown is a passive reading. A control's label is content even
        // when it looks like one ("Overdue review", a title the kanban draws
        // in a button), so an interactive ancestor exempts it.
        const inControl =
          element.closest("button, a, [role='button'], [role='link'], [role='menuitem']") !== null;
        if (!inControl && text.length > 0 && text.length <= 32 && count.test(text)) {
          element.setAttribute("data-visual-hide", "volatile");
        }
        // The SLA ring paints the remaining fraction as a conic gradient. Its
        // value is time-derived like the countdown, and crossing a bucket
        // (240/60 minutes) redraws it, so it is hidden with the same reason.
        if ((element.getAttribute("style") ?? "").includes("conic-gradient")) {
          element.setAttribute("data-visual-hide", "volatile");
        }
        if (element.children.length > 0) continue; // leaf text only
        if (element.tagName === "TIME" || rel.test(text) || date.test(text)) {
          element.setAttribute("data-visual-hide", "time");
        }
      }
    },
    {
      relative: RELATIVE_TIME.source,
      dateLike: DATE_LIKE.source,
      countdown: COUNTDOWN.source,
      selectors: VOLATILE_SELECTORS,
    },
  );
}

const CAPTURE = { animations: "disabled", caret: "hide", scale: "css" } as const;

/**
 * Wait until two consecutive full captures are byte-identical.
 *
 * A widget that mounts after the readiness selector (an unread badge, the
 * presence list, a font that swaps late) can be mid-transition at capture
 * time. `animations: "disabled"` finishes what exists when the screenshot
 * starts, not what mounted a frame earlier, and the residue shows up as a
 * handful of one-unit colour differences on icon strokes. Comparing two
 * frames makes "settled" a measurement instead of a guess. If the page never
 * settles the loop falls through: the comparison then reports the instability
 * as a real diff instead of hiding it.
 */
async function stableFrame(page: Page): Promise<void> {
  let previous: Buffer | null = null;
  for (let attempt = 0; attempt < 8; attempt += 1) {
    const current = await page.screenshot(CAPTURE);
    if (previous !== null && previous.equals(current)) return;
    previous = current;
    await page.waitForTimeout(120);
  }
}

/** Mark the volatile elements; idempotent, so a second pass catches nodes
 *  that mounted after the readiness selector. */
async function applyVolatility(page: Page, hide: readonly string[]): Promise<void> {
  await markVolatile(page);
  // Time labels are made INVISIBLE, not removed: a `<time>` can be a grid
  // child (the timeline's first column), and `display:none` would shift every
  // later child into the wrong track. The box stays, so grid placement and
  // column widths do not move, and no glyph pixel reaches the comparison.
  // Countdowns are REMOVED instead, because their width drives the row they
  // sit in (a flex pill next to a status badge); keeping an invisible pill of
  // changing width would still move its neighbour.
  await page.addStyleTag({
    content: `${['[data-visual-hide="time"]', ...hide].join(",")} { visibility: hidden !important; }`,
  });
  await page.addStyleTag({
    content: '[data-visual-hide="volatile"] { display: none !important; }',
  });
}

/** Capture one state with the suite's comparison contract. */
export async function shoot(
  page: Page,
  name: string,
  options: { hide?: readonly string[]; tolerance?: VisualTolerance } = {},
): Promise<void> {
  const hide = options.hide ?? [];
  // Two passes around the first stable frame: the marks that are already true
  // are cheap, and the second pass covers a widget that mounted while the
  // first frame pair settled.
  await applyVolatility(page, hide);
  await stableFrame(page);
  await applyVolatility(page, hide);
  await stableFrame(page);

  const { reason: _reason, ...budget } = options.tolerance ?? {};
  await expect(page).toHaveScreenshot(name, budget);
}
