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
  type TokenPair,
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
let ownerTokens: Promise<TokenPair> | null = null;
function theOwnerTokens(): Promise<TokenPair> {
  ownerTokens ??= apiLogin();
  return ownerTokens;
}

let fixtures: Promise<VisualFixtures> | null = null;
function theFixtures(): Promise<VisualFixtures> {
  if (fixtures !== null) return fixtures;
  const created = (async (): Promise<VisualFixtures> => {
    const tokens = await theOwnerTokens();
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

/**
 * The ledger row the two money states read.
 *
 * A seeded org already has invoices, so this does nothing. Only an org with an
 * empty ledger runs an invoice run over the last two months, which is the one
 * API that creates invoices. That run bills every unbilled contract, so it is
 * deliberately unreachable on a seeded stack: it would change the candidate
 * list the money baseline shows. When the run still produces nothing (no
 * billable contract in the window), the fixture says so instead of letting the
 * state time out on a row that cannot exist.
 */
let invoiceFixture: Promise<void> | null = null;
function theInvoiceFixture(): Promise<void> {
  if (invoiceFixture !== null) return invoiceFixture;
  const created = (async (): Promise<void> => {
    const tokens = await theOwnerTokens();
    const request = authedFetch(tokens.access_token);
    const ledger = (): Promise<Array<{ id: string }>> => request("/invoices");
    if ((await ledger()).length > 0) return;

    const to = new Date();
    const from = new Date(Date.UTC(to.getUTCFullYear(), to.getUTCMonth() - 2, 1));
    const iso = (date: Date): string => date.toISOString().slice(0, 10);
    await request("/billing/invoice-runs", {
      method: "POST",
      body: { from: iso(from), to: iso(to) },
    });
    if ((await ledger()).length === 0) {
      throw new Error(
        "the org has no invoices and no billable contract in the last two months, " +
          "so the money states have no ledger row to read",
      );
    }
  })();
  invoiceFixture = created;
  return created;
}

for (const state of VISUAL_STATES) {
  test(state.id, async ({ browser }, testInfo) => {
    const theme = themeFor(testInfo.project.name);
    testInfo.annotations.push({ type: "state", description: state.proves });

    let path: string;
    if (state.requires === "ticket") {
      path = state.path(await theFixtures());
    } else if (state.requires === "invoice") {
      await theInvoiceFixture();
      path = state.path();
    } else {
      path = state.path();
    }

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
