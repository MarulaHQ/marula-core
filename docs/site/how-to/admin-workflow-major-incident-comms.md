---
description: "Run the built-in Major-incident comms workflow, keep internal and client updates separate, and read its delivery and audit timeline."
---

# How to run major-incident communications

> **Audience:** admin — this guide is for workspace administrators and incident leads who coordinate communications during a major incident.

**Major-incident comms** is a deterministic default workflow with the template key `major-incident-comms`. It runs on the incident ticket: it derives the affected audience from the ticket's `major_incident` member links, records an audience-explicit timeline of internal, in-house and client-visible updates, sends client notices through the ticket and email ledger, records staff handoffs, posts the resolution notice and leaves a post-incident review task. It works with AI switched off.

## Start it

Open the incident ticket and use the **Workflows & tasks** panel, then press **Run now**. The panel lists the workflow once it is enabled. You can also start it from the workflow canvas or call `POST /api/workflows/documents/{id}/run` with the incident ticket as the subject and any start inputs you want to apply.

The shipped trigger is manual (`trigger.manual`). For an optional event start, switch the workflow's trigger event to `ticket.linked` in Workflow Studio. The workflow's first step ignores every link that is not an active `major_incident` link, so a parent-child link does not start it. The link event names the incident ticket, not the member ticket, and `refuse_active` on the document allows at most one active communications run per incident. A redelivered event does not create a second run.

Starting the workflow does not send any client communication by itself. A person confirms the audience, completes the notice step and writes the message before anything is posted or queued for email.

## Start inputs

Every input is optional, so both manual and event starts work without filling a form.

| Input | What it does |
| --- | --- |
| Incident summary (`incident_summary`) | Summary shown to the incident lead when confirming the audience. |
| Impact summary (`impact_summary`) | Initial impact statement the lead can confirm or edit. |
| Affected clients (`affected_clients`) | Comma-separated client ids or names; leave blank to derive them from linked member tickets. |
| Affected services (`affected_services`) | Free-text list of affected services or systems. The workflow never invents services. |
| Internal responders (`internal_responders`) | Staff names or ids on the response. |
| Client contacts (`client_contacts`) | Comma-separated contact emails; leave blank to derive them from linked member clients. |
| Update cadence (`update_cadence`) | Expected frequency of status updates. |
| Next update due (`next_update_at`) | Optional next update time, for example `2027-01-02T16:00:00Z`. |
| Incident lead (`incident_lead`) | Staff lead for the incident. The lead confirms or changes this in the first task. |
| Member ticket ids (`member_ticket_ids`) | Comma-separated ticket UUIDs to link to the incident as `major_incident` members before deriving the audience. |
| Notice templates (`initial_subject_template`, `initial_notice_template`, `update_subject_template`, `resolution_subject_template`, `resolution_notice_template`, `review_instructions`) | Organisation-editable subject lines and guidance shown on the human tasks. |

## What the run does

1. **Confirm impact and audiences.** The workflow reads the incident's `major_incident` member links, derives the member tickets, visible client records and client contacts, and shows them on the first human task. The lead confirms the impact and the affected clients. The same task records the incident lead and the confirmed contact list. Any member tickets supplied in `member_ticket_ids` are linked through the existing `major_incident` link path; the workflow never creates a parallel incident record.
2. **Send the initial notice.** A person writes the client-visible notice and chooses the contacts. The workflow posts a `client_visible` ticket comment and queues one email per selected contact through the outbound ledger. The incident ticket is assigned to the confirmed lead if the step was completed.
3. **Post ongoing status updates.** A person records a staff-only internal note, an optional in-house update and a client-visible status update. The workflow posts each with its explicit audience and queues email only for the client-visible update. The next owner and next update time are recorded, and the next owner receives the ticket when set.
4. **Record the internal handoff.** A person records a staff-only shift handoff note and the next owner. The workflow posts the internal note and assigns the ticket to the next owner through the ticket assignment path.
5. **Send the resolution notice.** A person writes the client-visible resolution notice and selects contacts. The workflow posts the `client_visible` comment, queues the logged email and marks the incident timeline resolved.
6. **Complete the post-incident review.** A human task records root cause, follow-up actions with owners and due dates, and evidence. Required human tasks gate run completion. A waiver needs a reason and records the actor; waiving a notice task skips its send action.

## Audience rules

Every update carries one explicit audience:

- `internal` notes are staff-only. No portal tier can read them and they can never queue email.
- `in_house_update` notes are staff and portal IT-manager updates. They never queue email and are not readable by ordinary portal contacts.
- `client_visible` updates are readable in the client portal. Only this audience may email selected contacts.

The incident ticket's **Incident communications** panel shows each timeline entry with its audience badge and, for outbound email, the delivery state from the email ledger. The client portal shows only the notes its tier allows: ordinary contacts see `client_visible`, IT managers also see `in_house_update`, and nobody sees `internal`.

## Delivery logging and replay safety

Client-visible notices use the normal ticket comment and outbound email paths, so the ticket timeline, email ledger, audit trail and completion task all carry the same record. Each comment records its audience and phase, the sender, and the delivery state. Each queued email records its message id. The email message id is derived from the workflow invocation and recipient, so retrying or replaying the same step returns the existing comment and message rows instead of sending a second email. When email transport is not configured, the ticket update is still posted and the delivery state records `not_configured` rather than claiming an email was sent.

## What this workflow does not do

There is no public status page, SMS or paging escalation in this workflow. It records communications on the incident ticket and emails selected contacts through the configured outbound transport. Root-cause analysis beyond the review task is out of scope. Permissions and client scope still apply: the run executes as the workflow owner under their ticket and board authority, restricted clients outside that scope are omitted from the derived audience, and the standard ticket and portal visibility rules decide who can read each update.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
- [Run workflows and complete tasks](admin-workflow-tasks-runs.md)
- [Use the ticket triage and routing workflow](admin-workflow-ticket-triage.md)
- [Set up email](admin-email.md)
