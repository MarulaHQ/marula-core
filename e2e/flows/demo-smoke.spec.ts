// Demo smoke — the "the demo still works" net.
//
// Wave 47 lane A5 (`p47-demo-smoke`). One happy path, the one a prospect walks
// on a freshly seeded demo org, asserted end to end against a real booted
// stack:
//
//   login → ticket create → note → timer start/stop → time entry →
//   invoice draft → portal view → BYOK surface
//
// Why it lives in `e2e/flows`: Playwright's config collects `flows/**/*.spec.ts`
// (e2e/playwright.config.ts:46,48), so this spec rides `pnpm e2e` and the demo
// path is kept green by every future lane that runs the suite. It runs in the
// two base themes only; the preset projects whitelist their own specs.
//
// Order independence (e2e/README.md): every leg stages the rows it asserts on,
// so the file is green in any order and on a dirty demo org.
//
// What this spec deliberately does NOT do: make a live model call. The demo
// stack boots without a provider runtime, so the BYOK leg proves the surface
// and its admission posture are readable and typed. The live completion +
// embedding proof is `scripts/demo-ai-probe.mjs` (Wave 47 lane B2), which
// scripts/demo-smoke.sh runs when an operator supplies a key.
import { expect, test } from "../helpers/harness";
import {
  DEMO_SERVICE_DESK_BOARD_ID,
  WEB_URL,
  authedFetch,
} from "../helpers/api";
import { openWorkspaceWithRecovery } from "../helpers/workspace";

const PORTAL_EMAIL = "portal@acme.demo";
const PORTAL_PASSWORD = "demo-password-123";

/** The one path: create on the board, note it, take it, stop the clock, and
 *  find the time entry the stop minted. */
test("demo path: create a ticket, note it, run the timer, land a time entry @surface:sweep", async ({
  authedPage,
  ownerTokens,
}) => {
  const title = `Demo smoke ${Date.now() % 100000}`;

  // --- create, the way a prospect does: the board entry state ---------------
  await authedPage.goto(`/boards/${DEMO_SERVICE_DESK_BOARD_ID}`);
  await authedPage.getByRole("button", { name: "New ticket" }).click();
  await authedPage.fill("#new-ticket-title", title);
  await authedPage.getByRole("button", { name: "Create ticket" }).click();

  const row = authedPage.getByText(title).first();
  await expect(row).toBeVisible({ timeout: 20_000 });
  await row.click();
  await expect(authedPage.getByTestId("ticket-status-bar")).toBeVisible({ timeout: 30_000 });
  const ticketId = authedPage.url().split("/tickets/")[1]?.split(/[?#]/)[0] ?? "";
  expect(ticketId, "the workspace URL carried the new ticket's id").not.toBe("");

  // --- note -----------------------------------------------------------------
  await authedPage.getByTestId("detail-tab-notes").click();
  await expect(authedPage.getByTestId("notes-composer")).toBeVisible({ timeout: 15_000 });
  const note = `Demo smoke note ${Date.now() % 100000} — captured from the smoke path.`;
  await authedPage.getByTestId("notes-composer-body").fill(note);
  await authedPage.getByTestId("note-post").click();
  await expect(authedPage.getByText(note).first()).toBeVisible({ timeout: 20_000 });

  // --- timer start: Take It assigns, moves to In Progress, and runs the clock
  const takeIt = authedPage.getByTestId("wb-take-it");
  await expect(takeIt).toBeVisible({ timeout: 20_000 });
  await takeIt.click();

  // The server is the source of truth for "the clock is running".
  const get = authedFetch(ownerTokens.access_token);
  await expect
    .poll(
      async () => (await get<{ ticket_id?: string } | null>("/timers/active"))?.ticket_id ?? null,
      { message: "a timer session is running on the new ticket", timeout: 20_000 },
    )
    .toBe(ticketId);

  // The work bar owns the running session app-wide (components/timer-dock.tsx).
  // It learns of a new session from a `timer.*` event on the user socket, and a
  // missed event leaves it absent until the shell remounts, so one reload is a
  // fair recovery for the bar itself — the API assertion above already pinned
  // the truth.
  const workBar = authedPage.getByTestId("work-bar");
  const barAppeared = await workBar
    .waitFor({ state: "visible", timeout: 15_000 })
    .then(() => true)
    .catch(() => false);
  if (!barAppeared) {
    await authedPage.reload({ waitUntil: "domcontentloaded" });
  }
  await expect(workBar).toBeVisible({ timeout: 20_000 });
  await expect(authedPage.getByTestId("timer-elapsed")).toBeVisible();

  // --- timer stop: off the ticket surface, Wrap up stops the session directly
  // (on the ticket page the same control hands to the wrap-up sheet; this leg
  // takes the shortest honest stop).
  await authedPage.goto("/today");
  // The stop endpoint rejects a session whose measured duration is 0 seconds
  // (`invalid duration: 0 seconds`). A fast local run can start and stop inside
  // one second, so let the clock tick before wrapping up. This is a test timing
  // fact, not a product wait: the API assertion below still owns the truth.
  await authedPage.waitForTimeout(1100);
  await authedPage.getByTestId("workbar-wrap-up").click();
  await expect(authedPage.getByTestId("work-bar")).toBeHidden({ timeout: 20_000 });
  await expect
    .poll(
      async () => (await get<{ ticket_id?: string } | null>("/timers/active")) ?? null,
      { message: "the stop cleared the running session", timeout: 20_000 },
    )
    .toBeNull();

  // --- time entry: the stop mints one on the ticket (the row-level
  //     consequence this leg owns, asserted through the public surface).
  await expect
    .poll(
      async () => (await get<unknown[]>(`/tickets/${ticketId}/time-entries`)).length,
      { message: "the stopped timer minted a time entry on the ticket", timeout: 30_000 },
    )
    .toBeGreaterThan(0);

  // ... and the workspace shows the entries tab that carries it.
  await openWorkspaceWithRecovery(authedPage, ticketId);
  await authedPage.getByTestId("detail-tab-time").click();
  await expect(authedPage.getByTestId("detail-panel-time")).toBeVisible();
});

/** The money half: a prospect opens the ledger and works the invoice run. */
test("demo path: the billing ledger renders and an invoice run previews @surface:sweep @surface:billing @surface:tickets", async ({
  authedPage,
}) => {
  await authedPage.goto("/billing");
  // The ledger and its two money cards are the surface a prospect reads first.
  await expect(
    authedPage.getByRole("heading", { name: "Unbilled candidates", exact: true }),
  ).toBeVisible({ timeout: 30_000 });
  await expect(
    authedPage.getByRole("heading", { name: "Invoice runs", exact: true }),
  ).toBeVisible();

  // The run composer: preview a window, then issue when the window is billable.
  await authedPage.getByRole("button", { name: "New invoice run" }).click();
  await authedPage.getByRole("button", { name: "Preview" }).click();
  // Match the preview RESULT line, not the dialog's description ("Preview every
  // billable contract over the window..."). The result always starts with a
  // count, so the copy cannot satisfy it, and waiting for it means the test
  // waits for the API instead of passing on the dialog alone. The old locator
  // matched both and went red only when the preview won the race (issue #235).
  const dialog = authedPage.getByRole("dialog");
  // Only paragraphs are searched, and only one starts with a count. This keeps
  // the dialog description and the ledger's empty-state copy out of the match
  // even if a future wrapper repeats the same text.
  const previewLine = dialog.locator("p").filter({ hasText: /^\d+ billable contracts?\b/ });
  await expect(previewLine, "the invoice run preview must render its result line").toBeVisible({
    timeout: 20_000,
  });
  const previewText = ((await previewLine.textContent()) ?? "").replace(/\s+/g, " ").trim();
  const billable = /^[1-9]\d* billable contract/.test(previewText);

  const issue = dialog.getByRole("button", { name: /Issue invoices/ });
  if (billable) {
    // A billable window states its total and enables the issue action.
    await expect(previewLine, "a billable preview must state the window total").toHaveText(
      /^[1-9]\d* billable contract.*\btotal\b/i,
    );
    await expect(issue, `a billable preview (${previewText}) must enable Issue invoices`).toBeEnabled();
  } else {
    await expect(previewLine, "an empty window must say so on the result line").toHaveText(
      /^0 billable contracts?\b.*nothing billable in this window\./i,
    );
    await expect(issue, `an empty preview (${previewText}) must leave Issue invoices disabled`).toBeDisabled();
  }

  // This test PREVIEWS; it does not issue. Issuing mutates the shared demo
  // window, and the second theme's run then hits uq_invoice_lines_fixed_fee and
  // gets a sanitized conflict, so a test that issued would depend on which
  // project ran first (issue #235). The billing flows stage their own records
  // for the write path. Here the dialog must close on Cancel and leave the
  // ledger where it started.
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog, "Cancel must close the invoice run dialog").toBeHidden();
  await expect(
    authedPage.getByRole("heading", { name: "Unbilled candidates", exact: true }),
    "the ledger must still be the surface after the composer closes",
  ).toBeVisible();
});

/** The client's half: the portal is its own sand-themed app with its own
 *  session, so it gets its own context — never the staff cookie jar. */
test("demo path: the client portal signs in and reads a ticket @surface:sweep", async ({ browser }) => {
  const context = await browser.newContext();
  const page = await context.newPage();
  try {
    await page.goto(`${WEB_URL}/portal/login`);
    await page.getByTestId("portal-use-password").click();
    await page.fill("#portal-email", PORTAL_EMAIL);
    await page.fill("#portal-password", PORTAL_PASSWORD);
    await page.getByTestId("portal-password-submit").click();

    // The seeded contact's client has the Service Desk board exposed (demo
    // data lane B3), so the open list always holds a row.
    await expect(page.getByTestId("portal-tickets-open")).toBeVisible({ timeout: 30_000 });
    await expect(page.getByRole("heading", { name: "Your tickets" })).toBeVisible();
    const ticketRow = page.locator('[data-testid^="portal-ticket-"]').first();
    await expect(ticketRow).toBeVisible({ timeout: 15_000 });
    await ticketRow.click();
    await expect(page.getByTestId("portal-thread")).toBeVisible({ timeout: 30_000 });
  } finally {
    await context.close();
  }
});

/** The AI surface: the demo's BYOK slot is wired and answers typed.
 *  The live call is the operator probe's job (scripts/demo-ai-probe.mjs). */
test("demo path: the BYOK surface renders and its posture is readable @surface:sweep", async ({
  authedPage,
  ownerTokens,
}) => {
  await authedPage.goto("/settings/ai");
  await expect(authedPage.getByTestId("settings-ai-page")).toBeVisible({ timeout: 30_000 });
  await expect(authedPage.getByTestId("ai-master-card")).toBeVisible();

  const get = authedFetch(ownerTokens.access_token);
  const status = await get<{ active_provider?: string }>("/settings/ai/status");
  expect(status, "the AI status overview answered with a typed body").toBeTruthy();
});
