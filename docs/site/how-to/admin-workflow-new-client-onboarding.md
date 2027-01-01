---
description: "Run the seeded new-client onboarding workflow for an existing client or create the client as part of the run."
---

# How to use the new-client onboarding workflow

> **Audience:** admin — this guide is for workspace administrators who onboard new clients.

The **New-client onboarding** workflow is a seeded default template with the stable key `new-client-onboarding`. It runs manually with AI switched off and walks a client through six assigned checklist steps. Side effects are marked external, so the seeded copy installs paused until you confirm setup and enable it.

## What the run creates

The workflow works on a `client` subject. When you start it for an existing client, it uses that record. When you start it without a client and supply `new_client_name`, the start path creates the client through the normal client creation path with its validation, lifecycle event and audit row, then binds the run to the new record. That path requires an `idempotency_key`, so a retried start replays the same response and never creates a second client.

Deterministic steps create or queue only what the inputs allow:

- When `primary_contact_name` is set, the run creates a primary contact with the supplied email when one is present.
- When `site_name` is set, the run creates a site on the client.
- The run creates one onboarding project named `New client onboarding — {client.name}` and two project tasks. When `account_manager` is supplied the project tasks are assigned to that active staff member. When `start_date` is supplied it becomes their due date. The tasks appear in the normal project task views and Today/My work.
- When `send_welcome_email` is true and `primary_contact_email` is set, the run calls `email.send`. With an email transport configured this queues the message through the normal outbound path. Without a transport the step records `status: not_configured` and `sent: false`; it never records a sent message that was not queued. Set `send_welcome_email` to false when the organisation chooses not to send.

The document uses `duplicate_policy: refuse_active`. While an onboarding run for a client is running or waiting, a second start for the same client is refused with a conflict.

## Steps and evidence

Every step is a `human.task` assigned to the person who started the run, with a relative due date. Completion requires an evidence note. A step can also be waived with a recorded reason and actor.

| Step | Due | What to record |
| --- | --- | --- |
| Confirm client record and billing details | 1 day | Confirm the client record and the site and billing contact, or note gaps. |
| Prepare portal access | 2 days | Invite agreed contacts through the portal invitation flow, or record that portal access is intentionally not offered. Never invent or share a password. |
| Set up shared folders and credential structure | 3 days | Create document or knowledge-base folders and credential folders in the existing features. Record links to them. |
| Confirm onboarding project and tasks | 1 day | Confirm the project and tasks appear in project task views and adjust assignees or due dates when agreed. |
| Record welcome communication state | 2 days | Link the queued message, or record why no message was queued. |
| Complete handover setup | 7 days | Confirm contract and rate setup, access review and backup handover. Finish the documentation handoff. |

Each task expires after a deadline (`7d`, or `14d` for handover) and fails the run on expiry, so an incomplete step cannot silently pass. A run completes only after every required step is completed or waived.

## Start the workflow

For an existing client, open the client record and use **Run now** in the **Workflows & tasks** panel. The same panel lists the onboarding tasks attached to that client and links to the run.

For a new client, the Studio form requires an existing client; UI users should create the client first and start onboarding from its record. To create the client as part of the run, call the API with no `subject_id`, an `idempotency_key`, and inputs that include `new_client_name` and optional `new_client_notes`:

```bash
curl -X POST "$MARULA_API_URL/api/v1/workflows/documents/$WORKFLOW_ID/run" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"subject_kind":"client","idempotency_key":"onboard-acme-2027-01","inputs":{"new_client_name":"Acme"}}'
```

Other optional inputs are `primary_contact_name`, `primary_contact_email`, `site_name`, `account_manager`, `start_date` and `send_welcome_email` (defaults to true). Unknown inputs are refused.

## What it deliberately does not do

The workflow does not create contracts, quotes or invoices. Hand those to the billing flows. It does not provision external tools, tenants or mailboxes, and it does not create a second storage system for credentials or documents. It does not create portal passwords or send credentials in notes. The template is deterministic: it contains no AI nodes and runs with AI off. All created records use the existing client, project, portal and email services and leave their normal events and audit entries.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Complete workflow tasks and read runs](admin-workflow-tasks-runs.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
