---
description: "Complete workflow tasks, inspect runs and start a manual workflow from a record."
---

# How to complete workflow tasks and read runs

> **Audience:** admin — this guide is for workspace administrators who author and run workflows.

## My tasks

Open **Automations → My tasks** to see work assigned to you directly, through your roles or to everyone. The page counts open and overdue tasks.

Each task card shows the workflow, subject link, due time and instructions. Complete the fields and a completion note, then press **Complete task**. If the task should not be done, enter a reason and press **Waive**. The workflow run advances when the task is completed, waived or expires according to its expiry rule.

The same task also appears in your notifications and is linked from the record it concerns.

## Runs

Open **Automations → Runs** for the run ledger. Filter by workflow or status. Each run detail shows the timeline, step states, retries, input and output payloads and any error.

A manual workflow can be started from a record page in its compact **Workflows & tasks** panel with **Run now**. The panel also lists the tasks associated with that record. The run records who started it and executes as the workflow owner under the owner's current permissions.

## Test and simulate first

Before enabling a workflow, save it, open it on the canvas, enter a test record id for a non-organisation subject, and press **Test run**. Simulation validates the document and previews the steps, effects, human tasks and AI calls without changing records or sending messages. Use simulation to check people, data templates and AI steps before a real run.

## Related pages

- [Workflow Studio canvas](admin-workflow-studio.md)
- [People and data in workflows](admin-workflow-people-data.md)
- [Build with AI](admin-workflow-ai-authoring.md)
- [Run and schedule workflows](admin-workflows.md)
