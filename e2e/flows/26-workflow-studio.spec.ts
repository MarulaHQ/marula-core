// Flow 26 — Workflow Studio (#539): template gallery → use/customise →
// simulate → enable → run, fork independence, template reset diff, AI draft
// review, human-task completion advancing the run, and manual Run now from a
// record panel. Each case stages its own workflow through the API and archives
// it afterwards, so the demo org's defaults stay untouched.
import { expect, test } from "../helpers/harness";
import { authedFetch, createDemoTicket, DEMO_SERVICE_DESK_BOARD_ID } from "../helpers/api";

interface WorkflowView {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
  revision: number;
  template_key?: string | null;
  forked_from?: string | null;
  lifecycle_state?: string;
  definition: Record<string, unknown>;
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

interface CommentView {
  id: string;
  body: string;
  kind?: string;
}

async function archive(api: <T>(path: string, init?: { method?: string; body?: unknown }) => Promise<T>, id: string) {
  try {
    await api(`/workflows/documents/${id}/archive`, { method: "POST" });
  } catch {
    // Best-effort cleanup; the workflow is a draft in the run's own org.
  }
}

async function createWorkflow(
  api: <T>(path: string, init?: { method?: string; body?: unknown }) => Promise<T>,
  name: string,
  trigger: string,
  definition: Record<string, unknown>,
): Promise<WorkflowView> {
  return api<WorkflowView>("/workflows/documents", {
    method: "POST",
    body: { name, trigger_event: trigger, subject_kind: "ticket", definition },
  });
}

async function enableWorkflow(
  api: <T>(path: string, init?: { method?: string; body?: unknown }) => Promise<T>,
  id: string,
): Promise<WorkflowView> {
  return api<WorkflowView>(`/workflows/documents/${id}`, {
    method: "PATCH",
    body: { enabled: true },
  });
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

function runIdFromUrl(url: string): string {
  const id = new URL(url).searchParams.get("rule");
  if (!id) throw new Error(`no rule query in ${url}`);
  return id;
}

test.describe("workflow studio", { tag: "@surface:sweep" }, () => {
  test("gallery → customise → simulate → enable → run", async ({ authedPage, ownerTokens }) => {
    const api = authedFetch(ownerTokens.access_token);
    const ticket = await createDemoTicket(
      ownerTokens.access_token,
      `Workflow studio ticket ${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`,
    );
    let workflowId: string | null = null;

    try {
      await authedPage.goto("/automations/templates");
      const card = authedPage.getByTestId("template-card-starter-urgent-ticket");
      await expect(card).toBeVisible({ timeout: 30_000 });
      await expect(card).toContainText("Deterministic");

      await authedPage.getByTestId("template-use-starter-urgent-ticket").click();
      await expect(authedPage).toHaveURL(/\/automations\/canvas\?rule=/, { timeout: 30_000 });
      workflowId = runIdFromUrl(authedPage.url());

      const root = authedPage.getByTestId("workflow-canvas-root");
      await expect(root).toBeVisible({ timeout: 30_000 });

      // Customise the created draft: make it manually runnable and give it a
      // real test record.
      await authedPage
        .getByLabel("What starts this workflow")
        .selectOption("trigger.manual");
      await authedPage.getByTestId("workflow-test-subject").fill(ticket.id);

      const savePatch = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}`) &&
          res.request().method() === "PATCH",
      );
      await authedPage.getByTestId("workflow-save").click();
      expect((await savePatch).status()).toBeLessThan(400);

      // Simulation previews without side effects.
      const simPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/simulate`) &&
          res.request().method() === "POST",
      );
      await authedPage.getByTestId("workflow-test-run").click();
      expect((await simPost).status()).toBe(200);
      await expect(authedPage.getByTestId("workflow-test-result")).toContainText(
        /Simulation only:/,
        { timeout: 15_000 },
      );

      // Enable, then run it manually.
      const enablePatch = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}`) &&
          res.request().method() === "PATCH",
      );
      await authedPage.getByTestId("workflow-enable").click();
      expect((await enablePatch).status()).toBe(200);

      const runPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
          res.request().method() === "POST",
      );
      await authedPage.getByTestId("workflow-run-now").click();
      expect((await runPost).status()).toBe(200);
      await expect(authedPage.getByTestId("workflow-manual-run-status")).toContainText(
        "Manual run started",
      );
    } finally {
      if (workflowId) await archive(api, workflowId);
    }
  });

  test("forking a default leaves the original intact as the copy is edited", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const docs = await api<{ documents: WorkflowView[] }>("/workflows/documents");
    const starter = docs.documents.find((d) => d.template_key === "starter-urgent-ticket");
    expect(starter, "default starter workflow is seeded").toBeTruthy();
    let forkId: string | null = null;

    try {
      await authedPage.goto(`/automations/canvas?rule=${starter!.id}`);
      await expect(authedPage.getByTestId("workflow-canvas-root")).toBeVisible({ timeout: 30_000 });

      const forkResponse = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${starter!.id}/fork`) &&
          res.request().method() === "POST",
      );
      await authedPage.getByTestId("workflow-fork").click();
      const fork = (await (await forkResponse).json()) as WorkflowView;
      forkId = fork.id;
      expect(fork.forked_from).toBe(starter!.id);

      // Edit the fork (trigger changes to manual) and save it through the UI.
      await authedPage
        .getByLabel("What starts this workflow")
        .selectOption("trigger.manual");
      const savePatch = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${forkId}`) &&
          res.request().method() === "PATCH",
      );
      await authedPage.getByTestId("workflow-save").click();
      expect((await savePatch).status()).toBeLessThan(400);

      const forkAfter = await api<WorkflowView>(`/workflows/documents/${forkId}`);
      const originalAfter = await api<WorkflowView>(`/workflows/documents/${starter!.id}`);
      expect(forkAfter.trigger_event).toBe("trigger.manual");
      expect(originalAfter.trigger_event).toBe(starter!.trigger_event);
    } finally {
      if (forkId) await archive(api, forkId);
    }
  });

  test("template update previews local edits and reset restores the shipped document", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const run = `${Date.now()}`;
    const created = await api<WorkflowView>("/workflows/templates/example-human-approval/use", {
      method: "POST",
      body: { name: `E2E reset ${run}` },
    });
    let workflowId = created.id;

    try {
      // Customise the copy so the preview shows local edits.
      const original = created.definition as {
        version: string;
        nodes: Array<{ id: string; node_type: string; params: Record<string, unknown> }>;
        edges: unknown[];
      };
      const modified = {
        ...original,
        nodes: original.nodes.map((n) =>
          n.id === "review" ? { ...n, params: { ...n.params, title: `Edited ${run}` } } : n,
        ),
      };
      await api(`/workflows/documents/${workflowId}`, {
        method: "PATCH",
        body: { definition: modified },
      });

      // Force the update-available banner: a shipped catalogue v2 cannot be
      // staged from the browser, so the list read the canvas opens is adjusted
      // while the preview and reset calls hit the real API.
      let intercepted = 0;
      await authedPage.route("**/api/v1/workflows/documents", async (route) => {
        if (route.request().method() !== "GET") {
          await route.fallback();
          return;
        }
        const response = await route.fetch();
        const json = (await response.json()) as { documents: WorkflowView[] };
        intercepted += 1;
        await route.fulfill({
          response,
          json: {
            ...json,
            documents: json.documents.map((d) =>
              d.id === workflowId ? { ...d, update_available: true, latest_template_version: 2 } : d,
            ),
          },
        });
      });

      await authedPage.goto(`/automations/canvas?rule=${workflowId}`);
      const review = authedPage.getByTestId("workflow-review-update");
      await expect(review).toBeVisible({ timeout: 30_000 });
      await review.click();

      expect(intercepted).toBeGreaterThan(0);
      const panel = authedPage.getByTestId("workflow-update-panel");
      await expect(panel).toBeVisible({ timeout: 15_000 });
      await expect(panel).toContainText("this copy has local edits");
      await expect(panel).toContainText("No structural differences.");

      const resetPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/template-update/apply`) &&
          res.request().method() === "POST" &&
          res.status() === 200,
      );
      await authedPage.getByTestId("workflow-update-reset").click();
      await resetPost;

      const after = await api<WorkflowView>(`/workflows/documents/${workflowId}`);
      expect(after.revision).toBeGreaterThan(created.revision);
      expect(JSON.stringify(after.definition)).toBe(JSON.stringify(created.definition));
    } finally {
      await archive(api, workflowId);
    }
  });

  test("AI draft review renders explanation, assumptions, questions and applies on accept without saving", async ({
    authedPage,
  }) => {
    const draftDocument = {
      version: "1",
      loop_max_depth: 1,
      execution_mode: "deterministic",
      nodes: [
        { id: "note", node_type: "ticket.internalNote", params: { body: "AI drafted note" } },
        { id: "stop", node_type: "flow.stop", params: {} },
      ],
      edges: [{ from: "note", to: "stop" }],
    };
    let authorCalls = 0;
    let saved = 0;

    await authedPage.route("**/api/v1/workflows/author", async (route) => {
      authorCalls += 1;
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          valid: true,
          saved: false,
          draft: draftDocument,
          name: "AI drafted workflow",
          trigger_event: "ticket.created",
          issues: [],
          diff: [{ op: "add", path: "nodes/note", after: draftDocument.nodes[0] }],
          tool_calls: [],
          usage: { prompt_tokens: 10, completion_tokens: 20, steps: 1 },
          model_info: { provider: "test", model: "scripted", resolution: "test" },
          catalogue: { version: "1", digest: "digest", node_count: 1 },
          explanation: "Leaves one internal note when a ticket arrives.",
          assumptions: ["The ticket trigger is ticket.created."],
          clarification_questions: ["Which team should see the note?"],
          setup_requirements: [],
          people_channels: [],
          skill_version: "1",
        }),
      });
    });
    authedPage.on("request", (req) => {
      if (
        (req.method() === "POST" || req.method() === "PATCH") &&
        /\/api\/v1\/workflows\/documents(\/[^/]+)?$/.test(new URL(req.url()).pathname)
      ) {
        saved += 1;
      }
    });

    await authedPage.goto("/automations/canvas?ai=1");
    const panel = authedPage.getByTestId("workflow-ai-panel");
    await expect(panel).toBeVisible({ timeout: 30_000 });
    await authedPage
      .getByTestId("workflow-ai-prompt")
      .fill("When a ticket arrives, leave an internal note.");
    await authedPage.getByTestId("workflow-ai-generate").click();

    await expect(panel).toContainText("Leaves one internal note when a ticket arrives.");
    await expect(panel).toContainText("The ticket trigger is ticket.created.");
    await expect(panel).toContainText("Which team should see the note?");
    await expect(panel).toContainText("Review changes (1)");
    expect(authorCalls).toBe(1);

    await authedPage.getByTestId("workflow-ai-accept").click();
    await expect(panel).toHaveCount(0);
    await expect(authedPage.getByTestId("workflow-canvas-root")).toContainText("AI drafted note");
    expect(saved, "accepting an AI draft never posts a save").toBe(0);
  });

  test("AI refusal names the remedy link", async ({ authedPage }) => {
    await authedPage.route("**/api/v1/workflows/author", async (route) => {
      await route.fulfill({
        status: 403,
        contentType: "application/json",
        body: JSON.stringify({
          error: {
            code: 403,
            reason: "ai_features_disabled",
            message: "AI is switched off for this organization.",
          },
        }),
      });
    });

    await authedPage.goto("/automations/canvas?ai=1");
    const panel = authedPage.getByTestId("workflow-ai-panel");
    await expect(panel).toBeVisible({ timeout: 30_000 });
    await authedPage.getByTestId("workflow-ai-prompt").fill("Anything");
    await authedPage.getByTestId("workflow-ai-generate").click();
    await expect(panel.getByRole("alert")).toContainText("AI could not build this draft");
    await expect(panel.getByRole("link", { name: "Open Settings → AI" })).toHaveAttribute(
      "href",
      "/settings/ai",
    );
  });

  test("completing a human task from the inbox advances its run", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const ticket = await createDemoTicket(
      ownerTokens.access_token,
      `Workflow studio ticket ${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`,
    );
    const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const title = `E2E review ${run}`;
    let workflowId: string | null = null;

    try {
      const created = await createWorkflow(api, `E2E human task ${run}`, "trigger.manual", {
        version: "1",
        loop_max_depth: 1,
        execution_mode: "deterministic",
        nodes: [
          {
            id: "review",
            node_type: "human.task",
            params: {
              title,
              instructions: "Check the ticket and record the outcome.",
              assignee: { kind: "any" },
              expiresIn: "24h",
              onExpiry: "continue",
              evidence: { requireNote: true },
            },
          },
          { id: "stop", node_type: "flow.stop", params: {} },
        ],
        edges: [{ from: "review", to: "stop" }],
      });
      workflowId = created.id;
      await enableWorkflow(api, workflowId);
      await api(`/workflows/documents/${workflowId}/run`, {
        method: "POST",
        body: { subject_kind: "ticket", subject_id: ticket.id },
      });

      const task = await poll(
        async () => {
          const inbox = await api<{ tasks: TaskView[] }>("/workflow-tasks?status=open");
          return inbox.tasks.find((t) => t.title === title) ?? null;
        },
        (found) => found !== null,
        "human task created",
      );
      expect(task).not.toBeNull();

      await authedPage.goto("/automations/tasks");
      const article = authedPage.locator("article").filter({ hasText: title }).first();
      await expect(article).toBeVisible({ timeout: 30_000 });
      await article
        .getByPlaceholder("What did you do, check or find?")
        .fill("Checked the ticket and confirmed the outcome.");
      const completePost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflow-tasks/${task!.id}/complete`) &&
          res.request().method() === "POST",
      );
      await article.getByRole("button", { name: "Complete task" }).click();
      expect((await completePost).status()).toBe(200);

      const completed = await poll(
        () => api<TaskView>(`/workflow-tasks/${task!.id}`),
        (t) => t.status === "completed",
        "task completion recorded",
      );
      expect(completed.status).toBe("completed");

      // The worker resumes the parked run and finishes it.
      const runs = await poll(
        () =>
          api<{ runs: RunView[] }>(
            `/workflows/runs?rule_id=${workflowId}&limit=10`,
          ),
        (page) => page.runs.some((r) => r.status === "succeeded"),
        "run succeeded after task completion",
        90_000,
      );
      expect(runs.runs.some((r) => r.status === "succeeded")).toBe(true);

      // The completed task left the open inbox.
      await expect(authedPage.locator("article").filter({ hasText: title })).toHaveCount(0);
    } finally {
      if (workflowId) await archive(api, workflowId);
    }
  });

  test("manual Run now from a ticket record panel starts the workflow", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const ticket = await createDemoTicket(
      ownerTokens.access_token,
      `Workflow studio ticket ${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`,
    );
    const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const name = `E2E record run ${run}`;
    let workflowId: string | null = null;

    try {
      const created = await createWorkflow(api, name, "trigger.manual", {
        version: "1",
        loop_max_depth: 1,
        execution_mode: "deterministic",
        nodes: [{ id: "stop", node_type: "flow.stop", params: {} }],
        edges: [],
      });
      workflowId = created.id;
      await enableWorkflow(api, workflowId);

      await authedPage.goto(`/tickets/${ticket.id}`);
      const panel = authedPage.getByRole("region", { name: "Workflows and tasks" });
      await expect(panel).toBeVisible({ timeout: 30_000 });
      const row = panel.getByRole("link", { name }).locator("..");
      await expect(row).toBeVisible({ timeout: 15_000 });
      const runPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
          res.request().method() === "POST",
      );
      await row.getByRole("button", { name: "Run now" }).click();
      expect((await runPost).status()).toBe(200);
      await expect(row.getByRole("button", { name: /Started/ })).toBeVisible({ timeout: 15_000 });
    } finally {
      if (workflowId) await archive(api, workflowId);
    }
  });

test("ticket header stays bounded on a short viewport with populated workflow and task lists", async ({
  authedPage,
  ownerTokens,
}) => {
  const api = authedFetch(ownerTokens.access_token);
  const ticket = await createDemoTicket(
    ownerTokens.access_token,
    `Workflow studio short layout ${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`,
  );
  const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
  const workflowIds: string[] = [];
  const taskTitle = `E2E short layout task ${run}`;
  try {
    for (let index = 0; index < 6; index += 1) {
      const created = await createWorkflow(api, `E2E short workflow ${run} ${index}`, "trigger.manual", {
        version: "1",
        loop_max_depth: 1,
        execution_mode: "deterministic",
        nodes: [{ id: "stop", node_type: "flow.stop", params: {} }],
        edges: [],
      });
      workflowIds.push(created.id);
      await enableWorkflow(api, created.id);
    }
    const taskWorkflow = await createWorkflow(api, `E2E short task workflow ${run}`, "trigger.manual", {
      version: "1",
      loop_max_depth: 1,
      execution_mode: "deterministic",
      nodes: [
        {
          id: "review",
          node_type: "human.task",
          params: {
            title: taskTitle,
            instructions: "Check the ticket for the layout test.",
            assignee: { kind: "any" },
            expiresIn: "24h",
            onExpiry: "fail",
          },
        },
        { id: "stop", node_type: "flow.stop", params: {} },
      ],
      edges: [{ from: "review", to: "stop" }],
    });
    workflowIds.push(taskWorkflow.id);
    await enableWorkflow(api, taskWorkflow.id);
    for (let index = 0; index < 5; index += 1) {
      await api(`/workflows/documents/${taskWorkflow.id}/run`, {
        method: "POST",
        body: { subject_kind: "ticket", subject_id: ticket.id },
      });
    }
    await poll(
      async () => {
        const inbox = await api<{ tasks: TaskView[] }>(
          `/workflow-tasks?subject_kind=ticket&subject_id=${ticket.id}&history=true`,
        );
        return inbox.tasks.filter((t) => t.title === taskTitle).length;
      },
      (count) => count >= 5,
      "five tasks for the short layout check",
      60_000,
    );

    await authedPage.setViewportSize({ width: 1024, height: 480 });
    await authedPage.goto(`/tickets/${ticket.id}`);
    const panel = authedPage.getByRole("region", { name: "Workflows and tasks" });
    await expect(panel).toBeVisible({ timeout: 30_000 });
    await expect(panel).toContainText(taskTitle);
    const header = authedPage.getByTestId("wb-ticket-header");
    const headerBox = await header.boundingBox();
    expect(headerBox?.height ?? 0).toBeLessThanOrEqual(480 * 0.38 + 2);
    const scrolls = await header.evaluate((el) => el.scrollHeight > el.clientHeight);
    expect(scrolls, "the populated header scrolls inside its viewport share").toBe(true);
    await expect(authedPage.getByRole("tablist", { name: "Ticket sections" })).toBeVisible();
    const composer = authedPage.getByTestId("notes-composer");
    await expect(composer).toBeVisible();
    const composerBox = await composer.boundingBox();
    expect((composerBox?.y ?? 0) + (composerBox?.height ?? 0)).toBeLessThanOrEqual(484);
  } finally {
    for (const id of workflowIds) await archive(api, id);
  }
});

  test("ticket lifecycle default copy is edited in Advanced and fires on a new ticket", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const stamp = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const noteText = `Arrival triage E2E note ${stamp}`;
    let workflowId: string | null = null;

    try {
      const created = await api<WorkflowView & { definition: { inputs?: Array<{ key: string; default?: unknown }> } }>(
        "/workflows/templates/ticket-arrival-triage/use",
        { method: "POST", body: { name: `Arrival triage E2E ${stamp}` } },
      );
      workflowId = created.id;
      expect(created.template_key).toBe("ticket-arrival-triage");
      await api(`/workflows/documents/${workflowId}`, {
        method: "PATCH",
        body: { trigger_filter: { board_id: DEMO_SERVICE_DESK_BOARD_ID } },
      });

      await authedPage.goto(`/automations/canvas?rule=${workflowId}`);
      await expect(authedPage.getByTestId("workflow-canvas-root")).toBeVisible({ timeout: 30_000 });
      await authedPage.getByTestId("workflow-view-advanced").click();
      const editor = authedPage.getByTestId("workflow-advanced-json");
      const doc = JSON.parse(await editor.inputValue()) as {
        inputs?: Array<{ key: string; default?: unknown }>;
      } & Record<string, unknown>;
      const noteInput = doc.inputs?.find((input) => input.key === "internal_note");
      expect(noteInput, "arrival template carries the internal_note input").toBeTruthy();
      noteInput!.default = noteText;
      await editor.fill(JSON.stringify(doc, null, 2));
      await authedPage.getByTestId("workflow-advanced-apply").click();
      await expect(authedPage.getByTestId("workflow-advanced-json")).toHaveCount(0);

      const savePatch = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}`) &&
          res.request().method() === "PATCH",
      );
      await authedPage.getByTestId("workflow-save").click();
      expect((await savePatch).status()).toBeLessThan(400);

      const saved = await api<WorkflowView & { definition: { inputs?: Array<{ key: string; default?: unknown }> } }>(
        `/workflows/documents/${workflowId}`,
      );
      expect(saved.enabled).toBe(false);
      expect(saved.definition.inputs?.find((input) => input.key === "internal_note")?.default).toBe(noteText);

      const enablePatch = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}`) &&
          res.request().method() === "PATCH",
      );
      await authedPage.getByTestId("workflow-enable").click();
      expect((await enablePatch).status()).toBe(200);

      const ticket = await createDemoTicket(ownerTokens.access_token, `Arrival triage ticket ${stamp}`);
      const comments = await poll(
        () => api<CommentView[]>(`/tickets/${ticket.id}/comments`),
        (rows) => rows.some((comment) => comment.body.includes(noteText)),
        "arrival workflow adds its edited internal note",
        90_000,
      );
      expect(comments.some((comment) => comment.body.includes(noteText))).toBe(true);
    } finally {
      if (workflowId) await archive(api, workflowId);
    }
  });
});
