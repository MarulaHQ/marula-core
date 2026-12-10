// One test per state, one project per theme. The state list, its proofs and
// its viewports live in ../lib/states.ts; this file only drives them.
//
// A failure here is either a product change or a nondeterminism bug. Read the
// diff in the HTML report (expected / actual / diff side by side) before
// deciding which: an update command exists for the first, and the second is a
// missing mask or a region that had not settled. Never widen the tolerance to
// make a diff go away.
import { test } from "@playwright/test";
import {
  apiLogin,
  authedFetch,
  DEMO_SERVICE_DESK_BOARD_ID,
  type DemoTicket,
} from "../../helpers/api";
import { VISUAL_STATES, themeFor, type VisualFixtures } from "../lib/states";
import { openVisualPage, settle, shoot } from "../lib/visual";

/**
 * The ticket the workspace states read, and the open card the kanban
 * assertion reads.
 *
 * The seeded demo org has an open service-desk ticket, and that ticket is what
 * the committed baselines show. A stack that was not reseeded may have none
 * (every ticket closed), so this selects one and, only when the board has
 * none, creates a fixed-title ticket through the same API. Creation is never
 * reachable on a seeded stack: the baselines are captured and compared there.
 *
 * Resolved once per worker and only when a state declares `requires: "ticket"`
 * — a stack with no ticket cannot fail the eleven states that declare neither.
 */
let fixtures: Promise<VisualFixtures> | null = null;
function theFixtures(): Promise<VisualFixtures> {
  if (fixtures !== null) return fixtures;
  const created = (async (): Promise<VisualFixtures> => {
    const tokens = await apiLogin();
    const request = authedFetch(tokens.access_token);
    const board = `/tickets?limit=100&board_id=${DEMO_SERVICE_DESK_BOARD_ID}`;
    const open = (await request<DemoTicket[]>(board)).find((ticket) => ticket.category !== "closed");
    if (open !== undefined) return { ticket: open };
    const ticket = await request<DemoTicket>("/tickets", {
      method: "POST",
      body: {
        board_id: DEMO_SERVICE_DESK_BOARD_ID,
        title: "Visual baseline fixture",
        priority: "p3",
      },
    });
    return { ticket };
  })();
  fixtures = created;
  return created;
}

for (const state of VISUAL_STATES) {
  test(state.id, async ({ browser }, testInfo) => {
    const theme = themeFor(testInfo.project.name);
    testInfo.annotations.push({ type: "state", description: state.proves });

    const path =
      state.requires === "ticket"
        ? state.path(await theFixtures())
        : state.path();

    const { page, close } = await openVisualPage(browser, theme, {
      width: state.width,
      height: state.height,
    });

    try {
      await page.goto(path, {
        waitUntil: "domcontentloaded",
        timeout: 30_000,
      });
      await settle(page, state.ready);

      if (state.act) {
        await state.act(page);
        await settle(page, state.afterAct ?? state.ready);
      }

      // The proof runs before the capture: a state whose decision changed must
      // fail with the assertion's name, not with a picture a reviewer has to
      // decode.
      await state.assert?.(page);

      await shoot(page, `${state.id}.png`, {
        hide: state.hide,
        tolerance: state.tolerance,
      });
    } finally {
      await close();
    }
  });
}
