// Flow 32 — Major-incident comms (#418): start the built-in incident
// communications workflow from an incident ticket with a linked member, walk
// the audience confirmation, initial notice, status update, internal handoff,
// resolution notice and post-incident review tasks, and confirm the incident
// comms panel records the audience-tagged timeline as resolved.
// The template copy is scratch state enabled for this run and archived after.
import { expect, test } from "../helpers/harness";
import { authedFetch, createDemoTicket } from "../helpers/api";

interface WorkflowView {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
  template_key?: string | null;
}

interface TaskView {
  id: string;
  run_id: string;
  rule_id: string | null;
  node_id: string;
  title: string;
  status: string;
}

interface RunView {
  id: string;
  status: string;
}

interface MeView {
  user_id: string;
  org_id: string;
}

async function archive(
  api: <T>(path: string, init?: { method?: string; body?: unknown }) => Promise<T>,
  id: string,
) {
  try {
    await api(`/workflows/documents/${id}/archive`, { method: "POST" });
  } catch {
    // Best-effort cleanup of the scratch copy in this run's own org.
  }
}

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

test.describe("major-incident communications", { tag: "@surface:tickets" }, () => {
  test("runs an incident from start through resolution and shows the audience timeline", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const stamp = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const me = await api<MeView>("/me");
    const incident = await createDemoTicket(ownerTokens.access_token, `Major incident ${stamp}`);
    const member = await createDemoTicket(ownerTokens.access_token, `Member outage ${stamp}`);
    await api(`/tickets/${member.id}/links`, {
      method: "POST",
      body: { to_ticket_id: incident.id, link_type: "major_incident" },
    });
    const workflowName = `Major incident comms E2E ${stamp}`;
    let workflowId: string | null = null;

    const openTask = async (nodeId: string): Promise<TaskView> =>
      poll(
        async () => {
          const inbox = await api<{ tasks: TaskView[] }>(
            `/workflow-tasks?subject_kind=ticket&subject_id=${incident.id}&history=true`,
          );
          return (
            inbox.tasks.find(
              (t) => t.rule_id === workflowId && t.node_id === nodeId && t.status === "open",
            ) ?? null
          );
        },
        (found) => found !== null,
        `${nodeId} task created`,
      );

    const complete = async (task: TaskView, note: string, fields: Record<string, unknown>) => {
      await api(`/workflow-tasks/${task.id}/complete`, {
        method: "POST",
        body: { note, fields, files: [] },
      });
    };

    try {
      const created = await api<WorkflowView>("/workflows/templates/major-incident-comms/use", {
        method: "POST",
        body: { name: workflowName },
      });
      workflowId = created.id;
      expect(created.template_key).toBe("major-incident-comms");
      await api(`/workflows/documents/${workflowId}`, {
        method: "PATCH",
        body: { trigger_event: "trigger.manual", enabled: true },
      });

      await authedPage.goto(`/tickets/${incident.id}`);
      const panel = authedPage.getByRole("region", { name: "Workflows and tasks" });
      await expect(panel).toBeVisible({ timeout: 30_000 });
      const row = panel.getByRole("link", { name: workflowName }).locator("..");
      await expect(row).toBeVisible({ timeout: 15_000 });
      await expect(row).toContainText("Deterministic");

      const runPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
          res.request().method() === "POST",
      );
      await row.getByRole("button", { name: "Run now" }).click();
      await panel.getByRole("button", { name: "Start run" }).click();
      expect((await runPost).status()).toBe(200);

      // 1. Confirm impact and audiences.
      const confirm = await openTask("confirm_impact");
      await complete(confirm, "Audience confirmed from linked members", {
        incident_lead: me.user_id,
        impact_confirmed: "Email and VPN are offline for the linked member client",
        affected_clients: "Linked member client",
        client_contacts: "none",
      });

      // 2. Send the initial notice (ticket-visible; no external contacts in E2E).
      const initial = await openTask("initial_notice");
      await complete(initial, "Initial notice posted on the incident ticket", {
        client_message: "We are responding to an active incident affecting email and VPN. Next update shortly.",
        notify_contacts: "none",
      });

      // 3. Ongoing status update: staff note, in-house update and client update.
      const status = await openTask("status_update");
      await complete(status, "Posted the planned status update", {
        internal_handoff_note: "Staff-only update: failover is ready for the next window.",
        client_update: "Email is recovering; VPN remains degraded while we fail over.",
        in_house_update: "In-house update for IT managers: failover progressing.",
        notify_contacts: "none",
        next_owner: me.user_id,
      });

      // 4. Internal handoff.
      const handoff = await openTask("internal_handoff");
      await complete(handoff, "Shift handoff recorded for the next owner", {
        handoff_note: "Next owner: monitor replication and confirm VPN tunnelling is healthy.",
        next_owner: me.user_id,
      });

      // 5. Resolution notice.
      const resolution = await openTask("resolution_notice");
      await complete(resolution, "Resolution notice posted", {
        resolution_summary: "The incident is resolved. Email and VPN are fully restored.",
        notify_contacts: "none",
      });

      // 6. Post-incident review.
      const review = await openTask("post_incident_review");
      await complete(review, "Review completed with evidence", {
        root_cause: "Certificate rotation missed one gateway node.",
        follow_up_actions: "Automate gateway certificate expiry checks — platform team — 7 days.",
        evidence: "Incident timeline and failover logs",
      });

      await poll(
        () =>
          api<{ runs: RunView[] }>(`/workflows/runs?rule_id=${workflowId}&limit=10`),
        (page) => page.runs.some((run) => run.status === "succeeded"),
        "incident comms run succeeds",
      );

      // The incident ticket shows the comms panel with the tagged timeline.
      await authedPage.reload();
      const comms = authedPage.getByTestId("incident-comms-panel");
      await expect(comms).toBeVisible({ timeout: 30_000 });
      await expect(comms).toContainText("Resolved");
      await expect(comms).toContainText("1 linked member ticket");
      await expect(comms.getByTestId("incident-comms-entry-internal").first()).toContainText(
        "Staff-only update",
      );
      await expect(comms.getByTestId("incident-comms-entry-internal").last()).toContainText(
        "Next owner: monitor replication",
      );
      await expect(comms.getByTestId("incident-comms-entry-in_house_update").first()).toContainText(
        "In-house update",
      );
      await expect(comms.getByTestId("incident-comms-entry-client_visible").last()).toContainText(
        "resolved",
      );
    } finally {
      if (workflowId) await archive(api, workflowId);
    }
  });
});
