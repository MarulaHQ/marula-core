// Flow 29 — New-hire onboarding default workflow (#412): enable a scratch copy
// of the shipped template, start onboarding from Settings -> Team, accept the
// invite back through the normal accept-invite path, then complete every
// checklist task (fields, evidence note and the final review) in My tasks until
// the run succeeds. The demo org's seeded copy stays untouched.
import { expect, test } from "../helpers/harness";
import { API_URL, authedFetch } from "../helpers/api";

interface WorkflowView {
  id: string;
  name: string;
  enabled: boolean;
  lifecycle_state?: string;
}

interface TaskView {
  id: string;
  run_id: string;
  title: string;
  status: string;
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

async function poll<T>(
  read: () => Promise<T>,
  done: (value: T) => boolean,
  label: string,
  timeoutMs = 90_000,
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

test("new-hire onboarding starts from Team and completes every tracked step", async ({
  authedPage,
  ownerTokens,
}) => {
  const api = authedFetch(ownerTokens.access_token);
  const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
  const email = `newhire-${run}@example.test`;
  const displayName = `New Hire ${run}`;
  let workflowId: string | null = null;

  const request = async <T,>(
    path: string,
    init: { method?: string; body?: unknown } = {},
  ): Promise<T> => {
    const response = await fetch(`${API_URL}/api/v1${path}`, {
      method: init.method ?? "GET",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${ownerTokens.access_token}`,
      },
      body: init.body === undefined ? undefined : JSON.stringify(init.body),
    });
    if (!response.ok) {
      throw new Error(`${path} failed (${response.status}): ${await response.text()}`);
    }
    if (response.status === 204) return undefined as T;
    const text = await response.text();
    return (text === "" ? undefined : JSON.parse(text)) as T;
  };

  try {
    const workflow = await request<WorkflowView>("/workflows/templates/new-hire-onboarding/use", {
      method: "POST",
      body: { name: `E2E new-hire ${run}` },
    });
    workflowId = workflow.id;
    const enabled = await request<WorkflowView>(
      `/workflows/documents/${workflowId}/setup/confirm`,
      { method: "POST", body: { enable: true } },
    );
    expect(enabled.enabled).toBe(true);

    // Start from Settings -> Team: the form invites the new hire inactive.
    await authedPage.goto("/settings/team");
    await authedPage.getByTestId("new-hire-start-trigger").click();
    const dialog = authedPage.getByRole("dialog");
    await expect(dialog).toBeVisible({ timeout: 15_000 });
    await dialog.getByLabel(/New hire name/).fill(displayName);
    await dialog.getByLabel(/Work email/).fill(email);
    await dialog.getByLabel(/Primary role/).selectOption("technician");
    await dialog.getByLabel(/Additional roles/).fill("senior_tech");
    await dialog.getByLabel(/Start date/).fill("2027-02-01");
    await dialog.getByLabel(/Equipment notes/).fill("Laptop and toolbox");
    await dialog.getByLabel(/Licence notes/).fill("Microsoft 365 E3");
    await dialog.getByLabel(/Required training and policies/).fill("Security policy");

    const runPost = authedPage.waitForResponse(
      (res) =>
        res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
        res.request().method() === "POST",
    );
    await dialog.getByTestId("new-hire-start-submit").click();
    const runResponse = await runPost;
    expect(runResponse.status()).toBe(200);
    const started = (await runResponse.json()) as {
      subject_id?: string;
      invite?: { setup_token?: string };
    };
    const userId = started.subject_id;
    const setupToken = started.invite?.setup_token;
    expect(userId, "start returns the new user id").toBeTruthy();
    expect(setupToken, "start returns the one-time invite setup token").toBeTruthy();

    await expect(dialog.getByTestId("new-hire-start-success")).toBeVisible({ timeout: 15_000 });
    await dialog.getByRole("button", { name: "Done" }).click();

    // The invited person accepts through the normal public accept-invite path.
    const accept = await fetch(`${API_URL}/api/v1/org/users/accept-invite`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ token: setupToken, password: PASSWORD, timezone: "UTC" }),
    });
    expect(accept.ok, "new hire accepts the invite").toBe(true);
    await poll(
      async () => {
        const page = await request<{ users: OrgUserRow[] }>("/org/users?limit=200");
        return page.users.find((user) => user.email === email) ?? null;
      },
      (row) => row !== null && row.is_active === true,
      "new hire account activated",
    );

    // The user row is back in Team and the run is visible from the record.
    const userRow = authedPage.getByRole("row").filter({ hasText: email }).first();
    await expect(userRow).toBeVisible({ timeout: 30_000 });
    await userRow.getByRole("button", { name: "Workflows" }).click();
    const panel = authedPage.getByRole("region", { name: "Workflows and tasks" });
    await expect(panel).toBeVisible({ timeout: 15_000 });
    await expect(panel.getByRole("link", { name: workflow.name })).toBeVisible({
      timeout: 15_000,
    });
    await authedPage.keyboard.press("Escape");

    const steps: {
      title: string;
      fill?: (article: ReturnType<typeof authedPage.locator>) => Promise<void>;
    }[] = [
      { title: "Confirm account and role" },
      {
        title: "Set up identity-provider account",
        fill: async (article) => {
          await article.getByLabel(/Identity provider/).fill("Entra ID");
          await article.getByLabel(/Username or UPN/).fill(email);
          await article.getByLabel(/Completed on/).fill("2027-02-01");
        },
      },
      {
        title: "Record required licences",
        fill: async (article) => {
          await article
            .getByLabel(/Licence records/)
            .fill("Microsoft 365 E3 — assigned, owner IT, due 2027-02-01");
        },
      },
      {
        title: "Allocate or record equipment",
        fill: async (article) => {
          await article
            .getByLabel(/Equipment handover/)
            .fill("Laptop and toolbox handed over; linked in stock records.");
        },
      },
      {
        title: "Complete training and policy sign-off",
        fill: async (article) => {
          await article.getByLabel(/Acknowledged by/).fill(displayName);
          await article.getByLabel(/Acknowledged on/).fill("2027-02-01");
          await article
            .getByLabel(/Training summary/)
            .fill("Security policy acknowledged; document linked.");
        },
      },
      {
        title: "Final onboarding review",
        fill: async (article) => {
          await article.getByLabel(/All required steps confirmed/).check();
        },
      },
    ];

    for (const step of steps) {
      const task = await poll(
        async () => {
          const inbox = await request<{ tasks: TaskView[] }>(
            `/workflow-tasks?status=open&subject_kind=user&subject_id=${userId}`,
          );
          return inbox.tasks.find((t) => t.title === step.title) ?? null;
        },
        (found) => found !== null,
        `task "${step.title}" created`,
      );

      await authedPage.goto("/automations/tasks");
      const article = authedPage
        .locator("article")
        .filter({ has: authedPage.locator(`a[href="/automations/runs/${task!.run_id}"]`) })
        .filter({ hasText: step.title })
        .first();
      await expect(article).toBeVisible({ timeout: 30_000 });
      if (step.fill) await step.fill(article);
      await article
        .getByPlaceholder("What did you do, check or find?")
        .fill(`Evidence recorded for ${step.title} (${run}).`);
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
        `task "${step.title}" completion recorded`,
      );
    }

    await poll(
      async () => {
        const page = await request<{ runs: RunView[] }>(
          `/workflows/runs?rule_id=${workflowId}&limit=10`,
        );
        return page.runs.find((r) => r.status === "succeeded") ?? null;
      },
      (found) => found !== null,
      "new-hire onboarding run succeeded",
    );

    const after = await request<{ users: OrgUserRow[] }>("/org/users?limit=200");
    const activated = after.users.find((user) => user.email === email);
    expect(activated, "new hire stays in the directory").toBeTruthy();
    expect(activated!.is_active).toBe(true);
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
