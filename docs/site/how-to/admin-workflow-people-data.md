---
description: "Notify people, send messages and compose text from Marula data using people, channels and data templates in workflows."
---

# How to use people, channels and data templates in workflows

> **Audience:** admin — this guide is for workspace administrators who author and run workflows.

A workflow can work with records in Marula and with people. The node palette groups people and communication steps under **people** and data steps under **data**.

## People and channels

- **Send an in-product notification** (`notification.send`) notifies staff users and respects their notification preferences and quiet hours.
- **Send email** (`email.send`) is offered by the node catalogue for the organisation's configured transport and needs email setup. Nodes whose executor is not yet available in this build are marked unavailable and refused at save time; use **Send an in-product notification** when staff notification is enough.
- **Send SMS** (`sms.send`) sends through the configured SMS provider and skips with a typed reason when no provider exists.
- **Notify portal user** (`portal.notify`) uses the client portal channel.
- **Human task** (`human.task`) pauses the run and asks a person to do work with instructions, fields, a checklist, due date and evidence rules.
- **Wait for approval** (`flow.awaitApproval`) pauses for a yes or no decision from named approvers.

Use the inspector to choose who receives the work or message. A human task assignee can be a named user, a role, the subject owner or assignee, the starter of the run, any eligible team member. Recipient arrays accept comma-separated ids; replace placeholders before enabling.

The setup banner evaluates channel readiness. Email requires a selected transport and its sealed credential. SMS requires a configured provider. AI surfaces require the AI master switch and grants. Simulation previews what would be sent without sending it; the run detail shows the steps and outcomes after a run.

## Data templates

To put record data into a message or task title, add a **Compose text** (`value.template`) step and reference its `text` output from the email, notification or task.

1. Add **Compose text**, or drag **Notify the team with a data template** from the library. That block wires a compose step to a `notification.send` step whose body references the composed text.
2. Open the compose step. Type the message with readable tokens, for example `Hello {client.name}, ticket {ticket.number} is now {ticket.priority}.`
3. Use the **Data tokens** buttons to insert a token and a sample field, or edit the fields object directly. Each field key matches the placeholder name exactly, such as `client.name`.
4. Replace sample values with an upstream value reference, shaped `$ref: { node: "<earlier step id>", path: "<output field>" }`. The target step must come earlier in the workflow and its output schema must declare that path.
5. Reference the composed text downstream with `$ref: { node: "message", path: "text" }`.

Open the node schema or catalogue help to confirm an upstream step's output fields. Validation reports a missing or unknown reference before save. Plain placeholders leave unknown tokens as text and never execute code or expressions.

## Review and test

Use **Test run** to simulate the workflow and inspect the people, channel and template steps it would take. No message is sent and no record is changed. Review every external side-effect step before confirming setup and enabling the workflow.

## Related pages

- [Workflow Studio canvas](admin-workflow-studio.md)
- [Run workflows, schedule them and complete tasks](admin-workflow-tasks-runs.md)
- [Run and schedule workflows](admin-workflows.md)
