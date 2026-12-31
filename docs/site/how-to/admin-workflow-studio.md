---
description: "Use the Workflow Studio canvas, template nodes, advanced editor and work safety controls."
---

# How to use the Workflow Studio canvas

> **Audience:** admin — this guide is for workspace administrators who author and run workflows.

The Workflow Studio is the single place to build and run workflows. It has four sections: **Workflows**, **Templates & examples**, **Runs** and **My tasks**.

Open **Automations → Workflows** from the main navigation, or open `/automations` directly. The tab row switches between the four sections without leaving the studio.

## Build on the canvas

The canvas is the default authoring view. It edits one validated workflow document shared with every other view.

1. Press **Add step** to open the library. Search by plain language, such as "email client", "human task", "wait" or "AI triage".
2. Drag a node or a **Template node** onto the canvas, or select a step and click the item to add it after that step.
3. Select a step to open its settings. The inspector shows the step summary, when not to use it, repeat safety, setup needs, field help, examples and outputs.
4. Press **Save** to validate and store the document. Editing an active workflow asks for confirmation before saving the new revision. Test run needs a saved workflow.
5. For a ticket, client or other non-organisation subject, enter a test record id in the **Test record** panel, then press **Test run** to simulate with no side effects. The simulator reports the steps, effects, human tasks and AI steps it would use and does not send messages or change records.

You can undo, redo and auto-layout from the toolbar. Copy and paste use Cmd/Ctrl+C and Cmd/Ctrl+V. Every control has a keyboard path; use the connection picker in the inspector to link steps without dragging.

## Template nodes and data templates

Template nodes are ready-made partial workflows built from the live node catalogue. They include:

- **Notify the team with a data template**: a compose step and a notification step wired together.
- **Send an in-product notification**, **Ask a person to do something**, and **Wait for approval**.
- **Wait, then ask a person to follow up**.
- **If this, then that branch**.
- **AI draft or classify, then human review**.

When you add a template node, replace placeholder recipients, addresses and sample field values with real records before enabling the workflow.

For data templates, add a **Compose text** step (`value.template`) and write `{named}` placeholders such as `{client.name}`, `{ticket.number}` or `{user.name}`. The data tokens panel inserts tokens and sample field values. Replace each sample value with an upstream reference when the workflow should use live data. Plain placeholders substitute text only; expressions and scripts are refused.

## Advanced view

Choose **Advanced** in the view switch for a schema-aware JSON editor and an **If this and that** condition builder. Both edit the same document as the canvas. Fix any JSON or validation message, then choose **Apply to canvas** to return the document to the visual view. Saving still validates through the engine.

## Lifecycle and safety

Every workflow shows its effective state: draft/disabled, active, needs setup, paused, update available, blocked or archived.

- A seeded default workflow with side effects, such as sending email or mutating a ticket, starts paused. A workflow you create from the gallery starts as a draft. Configure what the setup banner names, then choose **Confirm setup & enable** when the banner shows requirements, or **Enable** when it does not.
- A **blocked** workflow means its owner lacks authority for one of the steps or is inactive. Transfer ownership or adjust the role, then retry.
- **Fork** creates an independent copy with its own owner and revision history.
- **Archive** disables and marks the workflow archived without deleting its document or run history. **Restore** brings it back paused.
- When a shipped template changes, the banner reports an update. Review the diff, then apply the merged update, reset to default, or keep your local version. The choice is audited. Apply keeps your local edits and writes any conflicts to the audit event; Reset is the explicit overwrite.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [People and data in workflows](admin-workflow-people-data.md)
- [Build with AI](admin-workflow-ai-authoring.md)
- [Run workflows, schedule them and complete tasks](admin-workflow-tasks-runs.md)
- [Run and schedule workflows](admin-workflows.md)
