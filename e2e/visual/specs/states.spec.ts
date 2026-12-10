// One test per state, one project per theme. The state list, its proofs and
// its viewports live in ../lib/states.ts; this file only drives them.
//
// A failure here is either a product change or a nondeterminism bug. Read the
// diff in the HTML report (expected / actual / diff side by side) before
// deciding which: an update command exists for the first, and the second is a
// missing mask or a region that had not settled. Never widen the tolerance to
// make a diff go away.
import { test } from "@playwright/test";
import { apiLogin, firstDemoTicket } from "../../helpers/api";
import { VISUAL_STATES, themeFor, type VisualFixtures } from "../lib/states";
import { openVisualPage, settle, shoot } from "../lib/visual";

/** One API login per worker: the seeded ticket drives three states and its
 *  board drives the kanban, so a per-test login would only add auth-gate load. */
let fixtures: Promise<VisualFixtures> | null = null;
function theFixtures(): Promise<VisualFixtures> {
  if (fixtures !== null) return fixtures;
  const created = apiLogin()
    .then((tokens) => firstDemoTicket(tokens.access_token))
    .then((ticket) => ({ ticket }));
  fixtures = created;
  return created;
}

for (const state of VISUAL_STATES) {
  test(state.id, async ({ browser }, testInfo) => {
    const theme = themeFor(testInfo.project.name);
    testInfo.annotations.push({ type: "state", description: state.proves });

    const resolved = await theFixtures();
    const { page, close } = await openVisualPage(browser, theme, {
      width: state.width,
      height: state.height,
    });

    try {
      await page.goto(state.path(resolved), {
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
