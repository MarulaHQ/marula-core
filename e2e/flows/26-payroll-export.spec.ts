// Flow 26 — Payroll export foundation (issue #526).
//
// One Playwright flow covering the two handoff modes end to end against a
// real stack: a file-artifact export from approved time (preview -> generate
// -> authenticated download, bytes + hash), and the stub API provider
// (generate -> explicit submit -> succeeded with a provider reference).
//
// Order independence: stages its own approved time entry in an isolated
// historic period so other flows' approved time can never hold this export,
// creates connections only when absent (one connection per provider per org),
// and uses unique idempotency keys.
import { expect, test } from "../helpers/harness";
import {
  authedFetch,
  DEMO_SERVICE_DESK_BOARD_ID,
  type DemoTicket,
} from "../helpers/api";

interface ConnectionView {
  id: string;
  provider_key: string;
  label: string;
}

async function ensureConnection(
  get: <T>(path: string, init?: { method?: string; body?: unknown }) => Promise<T>,
  providerKey: string,
  label: string,
  extra: Record<string, unknown> = {},
): Promise<ConnectionView> {
  const connections = await get<ConnectionView[]>("/org/payroll/connections");
  const existing = connections.find((c) => c.provider_key === providerKey);
  if (existing) return existing;
  try {
    return await get<ConnectionView>("/org/payroll/connections", {
      method: "POST",
      body: { provider_key: providerKey, label, ...extra },
    });
  } catch {
    // A parallel project may have created it between the read and the POST.
    const again = await get<ConnectionView[]>("/org/payroll/connections");
    const found = again.find((c) => c.provider_key === providerKey);
    if (!found) throw new Error(`could not ensure ${providerKey} connection`);
    return found;
  }
}

// A fixed window no other flow uses; the entry sits at midday UTC so any
// org timezone keeps it inside the local-date period.
const PERIOD_FROM = "2001-02-02";
const PERIOD_TO = "2001-02-04";
const ENTRY_STARTED = "2001-02-03T12:00:00.000Z";
const ENTRY_ENDED = "2001-02-03T13:00:00.000Z";

test("payroll export: approved-time preview, file download, and stub API submit @surface:settings", async ({
  authedPage,
  ownerTokens,
}) => {
  const call = authedFetch(ownerTokens.access_token);
  const get = <T,>(path: string, init?: { method?: string; body?: unknown }) =>
    call<T>(path, init);
  const post = <T,>(path: string, body?: unknown) =>
    call<T>(path, { method: "POST", body });
  const put = <T,>(path: string, body?: unknown) =>
    call<T>(path, { method: "PUT", body });

  const run = Date.now() % 100000;
  const me = await get<{ user_id: string }>("/me");

  // Stage one approved entry in remote work for the owner.
  const ticket = await post<DemoTicket>("/tickets", {
    board_id: DEMO_SERVICE_DESK_BOARD_ID,
    title: `Payroll fixture ${run}`,
    priority: "p3",
    idempotency_key: `payroll-e2e-ticket-${run}`,
  });
  const entry = await post<{ id: string }>("/time-entries", {
    ticket_id: ticket.id,
    started_at: ENTRY_STARTED,
    ended_at: ENTRY_ENDED,
    billable: true,
    notes: `payroll e2e ${run}`,
    work_type: "remote",
  });
  await post(`/time-entries/${entry.id}/submit`, { note: "for payroll e2e" });
  await post("/time-entries/approvals/decide", {
    entry_ids: [entry.id],
    decision: "approve",
  });

  // Connections (one per provider per org: create only when absent).
  const csvConn = await ensureConnection(get, "generic_csv", "Generic CSV");
  const stubConn = await ensureConnection(get, "stub_api", "Stub API", {
    base_url: "http://stub.invalid",
    secrets: { api_key: `sk-e2e-${run}` },
  });

  // Mappings for both connections: the owner and every pay-code key the
  // entry can resolve to (remote work + standard keys).
  for (const conn of [csvConn, stubConn]) {
    await put(`/org/payroll/connections/${conn.id}/worker-mappings/${me.user_id}`, {
      provider_worker_id: `EMP-${conn.provider_key}`,
    });
    for (const key of ["remote", "unclassified", "non_billable"]) {
      await put(`/org/payroll/connections/${conn.id}/pay-code-mappings/${key}`, {
        provider_pay_code: `${conn.provider_key.toUpperCase()}-${key}`,
      });
    }
  }

  const from = PERIOD_FROM;
  const to = PERIOD_TO;

  await authedPage.goto("/settings/payroll");
  await expect(
    authedPage.getByRole("heading", { name: "Payroll", exact: true }),
  ).toBeVisible({ timeout: 30_000 });
  await expect(authedPage.getByTestId("payroll-boundary-note")).toContainText(
    "does not run payroll",
  );
  await expect(
    authedPage.getByTestId("payroll-connection-list"),
  ).toContainText("Generic CSV");

  // --- file artifact: preview -> generate -> download -----------------------
  await authedPage.getByTestId("payroll-export-connection").selectOption(csvConn.id);
  await authedPage.getByTestId("payroll-period-from").fill(from);
  await authedPage.getByTestId("payroll-period-to").fill(to);
  await authedPage.getByTestId("payroll-preview-button").click();
  await expect(authedPage.getByTestId("payroll-preview-totals")).toContainText(
    "approved entry(ies)",
    { timeout: 20_000 },
  );
  await expect(authedPage.getByTestId("payroll-preview-excluded")).toContainText(
    "Draft excluded:",
  );
  await authedPage.getByTestId("payroll-generate-button").click();
  await expect(authedPage.getByTestId("payroll-run-status")).toHaveText("Ready", {
    timeout: 20_000,
  });
  await expect(authedPage.getByTestId("payroll-run-hash")).toHaveText(/^[0-9a-f]{64}$/);
  const [download] = await Promise.all([
    authedPage.waitForEvent("download"),
    authedPage.getByTestId("payroll-run-download").click(),
  ]);
  expect(download.suggestedFilename()).toMatch(/^payroll-.*\.csv$/);
  const stream = await download.createReadStream();
  let csv = "";
  for await (const chunk of stream) csv += chunk.toString("utf8");
  expect(csv).toContain("worker_id,worker_name,worker_email,provider_worker_id,");
  expect(csv).toContain("EMP-generic_csv");
  expect(csv).toContain("GENERIC_CSV-remote");

  // --- stub API: generate -> explicit submit -> succeeded -------------------
  await authedPage.getByTestId("payroll-export-connection").selectOption(stubConn.id);
  await authedPage.getByTestId("payroll-period-from").fill(from);
  await authedPage.getByTestId("payroll-period-to").fill(to);
  await authedPage.getByTestId("payroll-generate-button").click();
  await expect(authedPage.getByTestId("payroll-run-status")).toHaveText("Ready", {
    timeout: 20_000,
  });
  await expect(authedPage.getByTestId("payroll-run-result")).toContainText(
    "Nothing leaves the building until you press Submit to provider.",
  );
  await authedPage.getByTestId("payroll-run-submit").click();
  await expect(authedPage.getByTestId("payroll-run-status")).toHaveText("Succeeded", {
    timeout: 20_000,
  });
  await expect(authedPage.getByTestId("payroll-run-provider-reference")).toContainText(
    "stub-",
  );
  // History lists the run that just succeeded.
  await expect(authedPage.getByTestId("payroll-history")).toContainText("Stub API");
});
