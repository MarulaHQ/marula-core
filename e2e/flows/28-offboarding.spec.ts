// Flow 28 — Offboarding default workflow (#411): enable a scratch copy from the
// shipped template, start a staff offboarding for a freshly invited user from
// Settings → Team, then complete every checklist task in My tasks until the
// run succeeds. The target account stays in the directory but is deactivated,
// and the person's open ticket is reassigned to the chosen receiver.
import { expect, test } from "../helpers/harness";
import {
  API_URL,
  DEMO_SERVICE_DESK_BOARD_ID,
  authedFetch,
} from "../helpers/api";

interface WorkflowView {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
  lifecycle_state?: string;
}

interface TaskView {
  id: string;
  run_id: string;
  title: string;
  status: string;
  overdue?: boolean;
}

interface RunView {
  id: string;
  rule_id: string | null;
  status: string;
}

interface OrgUserRow {
  id: string;
  email: string;
  display_name: string;
  is_active: boolean;
}

const PASSWORD = "demo-password-123";
const REVIEW_TITLES = [
  "Recover devices and keys",
  "Shared credentials and shares",
  "Open work handover",
  "Final access review",
] as const;

async function poll<T>(
  read: () => Promise<T>,
  done: (value: T) => boolean,
  label: string,
  timeoutMs = 60_000,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  let last: T | null = null;
  while (Date.now() < deadline) {
    last = await read();
    if (done(last)) return last;
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  throw new Error(`${label} did not settle within ${timeoutMs}ms; last=${JSON.stringify(last)}`);
}

test("staff offboarding runs from the team record panel to completion @surface:sweep", async ({
  authedPage,
  ownerTokens,
}) => {
  const api = authedFetch(ownerTokens.access_token);
  const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
  const email = `offboard-${run}@example.test`;
  const displayName = `Leaver ${run}`;
  const ticketTitle = `Offboarding handover ticket ${run}`;
  let workflowId: string | null = null;

  const request = async <T,>(path: string, init: { method?: string; body?: unknown } = {}): Promise<T> => {
    const response = await fetch(`${API_URL}/api/v1${path}`, {
      method: init.method ?? "GET",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${ownerTokens.access_token}`,
      },
      body: init.body === undefined ? undefined : JSON.stringify(init.body),
    });
    if (!response.ok) throw new Error(`${path} failed (${response.status}): ${await response.text()}`);
    if (response.status === 204) return undefined as T;
    const text = await response.text();
    return (text === "" ? undefined : JSON.parse(text)) as T;
  };

  try {
    // A fresh technician to offboard, invited and accepted through the normal
    // org-user routes.
    const invited = await request<{ invite?: { setup_token?: string } }>("/org/users", {
      method: "POST",
      body: {
        email,
        display_name: displayName,
        role: "technician",
        timezone: "UTC",
        idempotency_key: crypto.randomUUID(),
      },
    });
    const setupToken = invited.invite?.setup_token;
    expect(setupToken, "invite returns a setup token").toBeTruthy();
    const accept = await fetch(`${API_URL}/api/v1/org/users/accept-invite`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ token: setupToken, password: PASSWORD, timezone: "UTC" }),
    });
    expect(accept.ok, "teammate accepts the invite").toBe(true);

    const users = await request<{ users: OrgUserRow[] }>("/org/users?limit=200");
    const leaver = users.users.find((user) => user.email === email);
    expect(leaver, "invited user is in the directory").toBeTruthy();
    const me = await request<{ user_id: string }>("/me");
    const receiverId = me.user_id;

    // A real open ticket assigned to the leaver gives reassignment something
    // to move.
    const ticket = await request<{ id: string }>("/tickets", {
      method: "POST",
      body: {
        board_id: DEMO_SERVICE_DESK_BOARD_ID,
        title: ticketTitle,
        priority: "p3",
        assignee_id: leaver!.id,
        idempotency_key: crypto.randomUUID(),
      },
    });

    // Enable a scratch copy of the shipped offboarding template so the demo
    // org's default copy stays untouched.
    const workflow = await request<WorkflowView>("/workflows/templates/offboarding/use", {
      method: "POST",
      body: { name: `E2E offboarding ${run}` },
    });
    workflowId = workflow.id;
    const enabled = await request<WorkflowView>(
      `/workflows/documents/${workflowId}/setup/confirm`,
      { method: "POST", body: { enable: true } },
    );
    expect(enabled.enabled).toBe(true);

    // Start the staff offboarding from the person's row in Settings → Team.
    await authedPage.goto("/settings/team");
    const userRow = authedPage.getByRole("row").filter({ hasText: email }).first();
    await expect(userRow).toBeVisible({ timeout: 30_000 });
    await userRow.getByRole("button", { name: "Workflows" }).click();

    const panel = authedPage.getByRole("region", { name: "Workflows and tasks" });
    await expect(panel).toBeVisible({ timeout: 15_000 });
    const workflowRow = panel.getByRole("link", { name: workflow.name }).locator("..");
    await expect(workflowRow).toBeVisible({ timeout: 15_000 });
    await expect(workflowRow).toContainText("Deterministic");
    await workflowRow.getByRole("button", { name: "Run now" }).click();

    // Optional inputs open the run form; supply the reassignment receiver.
    const reassignField = panel.getByLabel(/Reassign open work to/);
    await expect(reassignField).toBeVisible({ timeout: 10_000 });
    await reassignField.fill(receiverId);
    const runPost = authedPage.waitForResponse(
      (res) =>
        res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
        res.request().method() === "POST",
    );
    await panel.getByRole("button", { name: "Start run" }).click();
    expect((await runPost).status()).toBe(200);

    // The automatic steps disable the account and reassign the open ticket.
    await poll(
      async () => {
        const page = await request<{ users: OrgUserRow[] }>("/org/users?limit=200");
        return page.users.find((u) => u.email === email) ?? null;
      },
      (row) => row !== null && row.is_active === false,
      "leaver account deactivated",
      90_000,
    );
    await poll(
      () => request<{ assignee_id: string | null }>(`/tickets/${ticket.id}`),
      (row) => row.assignee_id === receiverId,
      "open ticket reassigned to the receiver",
      60_000,
    );

    // Every human task is completed in the My tasks surface, in order.
    for (const title of REVIEW_TITLES) {
      const task = await poll(
        async () => {
          const inbox = await request<{ tasks: TaskView[] }>(
            `/workflow-tasks?status=open&subject_kind=user&subject_id=${leaver!.id}`,
          );
          return inbox.tasks.find((t) => t.title === title) ?? null;
        },
        (found) => found !== null,
        `task ${title} created`,
        90_000,
      );

      await authedPage.goto("/automations/tasks");
      const article = authedPage
        .locator("article")
        .filter({
          has: authedPage.locator(`a[href="/automations/runs/${task!.run_id}"]`),
        })
        .filter({ hasText: title })
        .first();
      await expect(article).toBeVisible({ timeout: 30_000 });
      await article
        .getByPlaceholder("What did you do, check or find?")
        .fill(`Completed ${title} with evidence recorded.`);
      const completePost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflow-tasks/${task!.id}/complete`) &&
          res.request().method() === "POST",
      );
      await article.getByRole("button", { name: "Complete task" }).click();
      expect((await completePost).status()).toBe(200);
      await poll(
        () => request<TaskView>(`/workflow-tasks/${task!.id}`),
        (view) => view.status === "completed",
        `task ${title} completed`,
      );
    }

    // Completing the final review lets the run finish successfully.
    await poll(
      async () => {
        const page = await request<{ runs: RunView[] }>(
          `/workflows/runs?rule_id=${workflowId}&limit=10`,
        );
        return page.runs.find((r) => r.status === "succeeded") ?? null;
      },
      (found) => found !== null,
      "offboarding run succeeded",
      90_000,
    );

    // The account is deactivated and still in the directory: no delete.
    const after = await request<{ users: OrgUserRow[] }>("/org/users?limit=200");
    const deactivated = after.users.find((u) => u.email === email);
    expect(deactivated, "deactivated account stays in the directory").toBeTruthy();
    expect(deactivated!.is_active).toBe(false);
  } finally {
    if (workflowId) {
      try {
        await api(`/workflows/documents/${workflowId}/archive`, { method: "POST" });
      } catch {
        // Best-effort cleanup of the scratch workflow copy.
      }
    }
  }
});
