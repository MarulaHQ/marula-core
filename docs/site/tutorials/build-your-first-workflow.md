---
description: "Build your first workflow in the Workflow Studio from a template or an AI description, add a human task and a data token, test it safely and enable it."
---

# Tutorial: build your first workflow

> **Audience:** admin — workspace owners and administrators learning the Workflow Studio. No JSON or scripting knowledge required.

Workflows in Marula automate a repeatable job: escalating a ticket, asking a person to check something, or composing a message from record data. This tutorial builds one workflow from a template, wires a recipient and a data token, tests it without side effects, and enables it.

## Prerequisites

- A running Marula workspace with an owner or admin signed in.
- At least one active team member in **Settings → Team** for people steps.
- Optional: an AI model configured under **Settings → AI** if you want to try **Build with AI**.

## 1. Start from a template or describe it with AI

Open **Automations → Templates & examples** (`/automations/templates`). The gallery lists the shipped templates and examples with their subject and trigger.

- **From a template:** search for a matching card and press **Use template** or **Customize**. Marula creates an editable draft workflow and opens it on the canvas. Nothing is enabled yet.
- **From a description:** press **Build with AI**, describe what should happen in plain language, and review the draft the model returns. The draft shows its explanation, assumptions, clarification questions, people and channels, setup gaps and validation issues. When the draft validates, press **Use draft on canvas** to accept it, or discard it without changing anything. If it reports issues, refine the description and generate again.
- **From scratch:** open **Automations → Canvas** (`/automations/canvas`) and add steps yourself.

## 2. Add a template node and a recipient

On the canvas, press **Add step** or **+** on the library to open the step library. You can drag a node or a **Template node** onto the canvas, or click to add it after the selected step.

Try **Ask a person to do something** from the **people** category. It expands into a `human.task` step with instructions, an expiry and an assignee.

1. Select the new step to open the inspector.
2. Under **Settings**, choose the **Assignee** kind: a named person, members of a role, the ticket owner or assignee, whoever started the run, or any eligible team member.
3. For a named person or role, pick one from the directory list. If the list cannot load, type the role name or user id manually.
4. Read **About this step** for its summary, when not to use it, repeat safety, setup needs and the link to the node catalogue.

To notify staff, add **Send an in-product notification** and choose recipients from the team list. The inspector shows whether each channel needs setup; nodes that are declared but not runnable in this build appear unavailable in the palette.

## 3. Compose a message with a data token

Add a **Compose text** (`value.template`) step, either from the palette or as part of **Notify the team with a data template**.

1. Open the step and type a message such as `Hello {client.name}, ticket {ticket.number} is now {ticket.priority}.`
2. Press a **Data tokens** button to insert a placeholder and a sample field.
3. To use live record data, choose an earlier step and one of its output fields in **Field values and upstream wiring**. Marula writes a typed reference and shows it beside the placeholder. References must point to an earlier step and to a field its output schema declares.
4. Inspect **Preview (sample/literal fields)** to check the rendered text before saving.

Plain placeholders substitute text only. Expressions and code are refused by validation and by the engine.

## 4. Save and test without side effects

Fix any issues reported in the validation strip or on the red step badge, then press **Save**; Test run needs a saved workflow. Saving an active workflow asks you to confirm the new revision first.

With the workflow saved, enter a test record id for this ticket subject in the **Test record** panel, then press **Test run**. Simulation validates the document and previews the steps, effects, human tasks and AI calls it would use. It does not send messages, create tasks or change records.

## 5. Confirm setup and enable

Seeded default workflows with side effects start paused until an administrator confirms setup. A workflow you created from the gallery starts as a draft. The banner names any missing capability, such as `email_transport` or an AI surface, and links to **Settings → AI** when AI is involved.

1. Configure anything the banner names.
2. Press **Confirm setup & enable** when the banner shows requirements, or **Enable** for a workflow you built from scratch or from a gallery template without setup gaps.
3. If the workflow shows **Blocked**, its owner lacks permission for one of its steps. Choose an active owner with the required permissions in the **Owner** picker, then enable it again.

The workflow badge now reads **active**. Every workflow shows its mode, deterministic or AI-assisted, and which steps call AI.

## 6. See a task and a run

When a run reaches a human task, the assignee sees it in **Automations → My tasks** (`/automations/tasks`) and in notifications. They complete the fields and note, or waive with a recorded reason, and the run advances.

Open **Automations → Runs** (`/automations/runs`) to inspect the timeline, step states, input and output payloads and any errors. Record pages show a compact **Workflows & tasks** panel with applicable workflows, **Run now** for manual workflows, and the record's tasks.

## What you learned

- The Workflow Studio edits one validated document across canvas, advanced view and AI drafting.
- Template nodes expand into ordinary nodes and edges.
- People and data controls make recipients and record data explicit.
- Test run simulates without sending or changing anything.
- Seeded side-effecting defaults stay paused until setup is confirmed, and owner permissions are checked before a run.

## Related pages

- [How to use the Workflow Studio canvas](../how-to/admin-workflow-studio.md)
- [Workflow templates and default workflows](../how-to/admin-workflow-templates.md)
- [People and data in workflows](../how-to/admin-workflow-people-data.md)
- [Build a workflow with AI](../how-to/admin-workflow-ai-authoring.md)
- [Complete workflow tasks and read runs](../how-to/admin-workflow-tasks-runs.md)
- [Run and schedule workflows](../how-to/admin-workflows.md)
