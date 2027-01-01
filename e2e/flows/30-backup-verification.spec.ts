// Flow 30 — backup verification default workflow (#414): complete the
// verification and restore tasks for a staged client, configure the client's
// schedule through the panel, and see the recorded result, evidence and
// restore timestamp in the client history view.
//
// Order-independent: creates its own client and workflow copy, archives the
// workflow and removes the schedule in cleanup, and never depends on the
// seeded default install being enabled.
import { expect, test } from "../helpers/harness";
import { authedFetch } from "../helpers/api";

interface MeView {
  user_id: string;
}

interface WorkflowView {
  id: string;
  lifecycle_state?: string;
}

interface TaskView {
  id: string;
  title: string;
  status: string;
}

interface HistoryView {
  last_verification: { verification_result: string | null; verification_evidence: string | null } | null;
  last_restore_at: string | null;
  periods: {
    period_key: string;
    verification_result: string | null;
    verification_evidence: string | null;
    restore_result: string | null;
  }[];
}

interface ScheduleView {
  id: string;
  workflow_id: string;
  timezone: string;
  inputs: Record<string, unknown>;
}

interface ScheduleListView {
  schedules: ScheduleView[];
}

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

test.describe("backup verification", { tag: "@surface:sweep" }, () => {
  test("completes verification tasks, configures the schedule and shows history", async ({
    authedPage: page,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const clientName = `E2E Backup Client ${run}`;
    const client = await api<{ id: string }>("/clients", {
      method: "POST",
      body: { name: clientName, idempotency_key: `e2e-backup-client-${run}` },
    });
    const me = await api<MeView>("/me");
    let workflowId: string | null = null;
    let scheduleId: string | null = null;

    const openTasks = async () =>
      (
        await api<{ tasks: TaskView[] }>(
          `/workflow-tasks?status=open&subject_kind=client&subject_id=${client.id}`,
        )
      ).tasks;

    try {
      // Own workflow copy, enabled so the panel prefers it over the paused
      // default install.
      const created = await api<WorkflowView>("/workflows/templates/backup-verification/use", {
        method: "POST",
        body: { name: `E2E Backup Verification ${run}` },
      });
      workflowId = created.id;
      await api(`/workflows/documents/${workflowId}`, {
        method: "PATCH",
        body: { enabled: true },
      });

      // Start it manually for this client (the scheduled trigger is the
      // template's install trigger; a manual run executes the same document).
      await api(`/workflows/documents/${workflowId}/run`, {
        method: "POST",
        body: { subject_kind: "client", subject_id: client.id, inputs: {} },
      });

      const checkTask = await poll(
        async () =>
          (await openTasks()).find((task) => task.title === "Check backups ran") ?? null,
        (task) => task !== null,
        "verification task created",
      );
      expect(checkTask).not.toBeNull();

      await page.goto("/automations/tasks");
      const clientLink = page.locator(`a[href="/clients/${client.id}"]`);
      const checkArticle = page
        .locator("article")
        .filter({ has: clientLink })
        .filter({ hasText: "Check backups ran" })
        .first();
      await expect(checkArticle).toBeVisible({ timeout: 30_000 });

      // A pass is never pre-filled: choose it explicitly with evidence.
      await expect(checkArticle.getByLabel(/Verification result/)).toHaveValue("");
      await checkArticle.getByLabel(/Verification result/).selectOption("pass");
      await checkArticle.getByLabel(/Backup scope checked/).fill("Veeam nightly");
      await checkArticle
        .getByLabel(/Evidence link/)
        .fill("https://backup.example.test/job/e2e");
      await checkArticle
        .getByLabel(/Completion note/)
        .fill("Backups ran and were verified in E2E");
      const checkComplete = page.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflow-tasks/${checkTask!.id}/complete`) &&
          res.request().method() === "POST",
      );
      await checkArticle.getByRole("button", { name: "Complete task" }).click();
      expect((await checkComplete).status()).toBe(200);

      // The due restore check is created after the verification result is
      // recorded; complete it too.
      const restoreTask = await poll(
        async () =>
          (await openTasks()).find((task) => task.title === "Run restore check") ?? null,
        (task) => task !== null,
        "restore task created",
        90_000,
      );
      expect(restoreTask).not.toBeNull();
      await page.goto("/automations/tasks");
      const restoreArticle = page
        .locator("article")
        .filter({ has: page.locator(`a[href="/clients/${client.id}"]`) })
        .filter({ hasText: "Run restore check" })
        .first();
      await expect(restoreArticle).toBeVisible({ timeout: 30_000 });
      await expect(restoreArticle.getByLabel(/Restore result/)).toHaveValue("");
      await restoreArticle.getByLabel(/Restore result/).selectOption("pass");
      await restoreArticle.getByLabel(/Restore source and point/).fill("Veeam nightly 2026-10-30");
      await restoreArticle.getByLabel(/Evidence link/).fill("restore-proof-e2e");
      await restoreArticle
        .getByLabel(/Completion note/)
        .fill("Restore verified in E2E");
      const restoreComplete = page.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflow-tasks/${restoreTask!.id}/complete`) &&
          res.request().method() === "POST",
      );
      await restoreArticle.getByRole("button", { name: "Complete task" }).click();
      expect((await restoreComplete).status()).toBe(200);

      const history = await poll(
        () => api<HistoryView>(`/workflows/backup-verification/clients/${client.id}`),
        (h) =>
          h.last_verification?.verification_result === "pass" &&
          h.last_restore_at !== null &&
          h.periods.some((p) => p.restore_result === "pass"),
        "verification recorded on the client history",
        90_000,
      );
      expect(history.last_verification?.verification_evidence).toBe(
        "https://backup.example.test/job/e2e",
      );

      // Client record page: the wired backup verification panel shows the
      // recorded result, evidence and last restore.
      await page.goto(`/clients/${client.id}`);
      const panel = page.getByTestId("backup-verification-panel");
      await expect(panel).toBeVisible({ timeout: 30_000 });
      await expect(panel.getByTestId("backup-client-summary")).toContainText("Pass");
      await expect(panel.getByTestId("backup-history-panel")).toContainText(
        "Backups ran and were verified in E2E",
      );
      await expect(panel.getByTestId("backup-history-panel")).toContainText(
        "https://backup.example.test/job/e2e",
      );
      await expect(panel.getByTestId("backup-last-restore")).not.toHaveText(
        /No restore recorded/,
      );
      await expect(panel.getByTestId("backup-history-row").first()).toContainText(
        "Restore: Pass",
      );

      // Configure the per-client schedule with typed inputs.
      await panel.getByLabel("Timezone").fill("America/New_York");
      await panel.getByLabel("Responsible team").fill(`Backup team ${run}`);
      await panel.getByLabel("Backup sources or labels").fill("Veeam nightly E2E");
      await panel.getByLabel("Restore check every N periods").fill("3");
      await panel.getByLabel("Escalation assignee user ID").fill(me.user_id);
      const createSchedule = page.waitForResponse(
        (res) =>
          res.url().includes("/api/v1/workflows/schedules") &&
          res.request().method() === "POST",
      );
      await panel.getByTestId("backup-schedule-save").click();
      const createResponse = await createSchedule;
      expect(createResponse.status()).toBe(200);
      const savedSchedule = (await createResponse.json()) as {
        schedule?: { id: string; workflow_id: string };
      };
      scheduleId = savedSchedule.schedule?.id ?? null;
      await expect(panel.getByText("Schedule saved.")).toBeVisible({ timeout: 15_000 });

      const schedules = await api<ScheduleListView>(
        `/workflows/schedules?subject_kind=client&subject_id=${client.id}`,
      );
      const mine = schedules.schedules.find(
        (s) => s.id === savedSchedule.schedule?.id || s.workflow_id === savedSchedule.schedule?.workflow_id,
      );
      expect(mine, "the schedule is saved for the client and selected workflow").toBeTruthy();
      if (!scheduleId) scheduleId = mine!.id;
      expect(mine!.timezone).toBe("America/New_York");
      expect(mine!.inputs).toMatchObject({
        responsible_team: `Backup team ${run}`,
        backup_sources: "Veeam nightly E2E",
        restore_check_every_n: 3,
        escalation_assignee_id: me.user_id,
      });
    } finally {
      if (scheduleId) {
        await api(`/workflows/schedules/${scheduleId}`, { method: "DELETE" }).catch(() => {});
      }
      if (workflowId) {
        await api(`/workflows/documents/${workflowId}/archive`, { method: "POST" }).catch(
          () => {},
        );
      }
    }
  });
});
