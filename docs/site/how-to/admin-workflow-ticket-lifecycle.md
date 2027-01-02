---
description: "Edit and enable the seeded ticket lifecycle defaults: confirmations, arrival triage, status and board follow-ups, CSAT and close work."
---

# How to configure ticket lifecycle default workflows

> **Audience:** admin — these defaults can send email, change tickets and open
> work, so enabling one is an admin decision.

Six deterministic default workflows cover the ticket lifecycle. They install
through the workflow template catalogue, appear in **Automations → Workflows**,
and use the same canvas, simulator, run ledger, fork/archive/restore and
template update lifecycle as every other workflow. They work with AI off.

## What ships

| Template key | Trigger | What it can do |
|---|---|---|
| `ticket-created-confirmation` | `ticket.created` with `event.source = inbound_email` | Send a threaded confirmation to the sender using the editable subject and body inputs. |
| `ticket-arrival-triage` | `ticket.created` | Add an internal note and checklist item. Optional branches assign the ticket, set its priority or tags, notify a user or send an arrival email. |
| `ticket-status-followups` | `ticket.status_changed` into the waiting category | Add a waiting note and checklist item. An optional branch notifies a user. |
| `ticket-board-move-followups` | `ticket.board_moved` | Add a handoff note. An optional branch notifies a user. |
| `ticket-closed-csat` | `ticket.closed` | Send a CSAT survey under the configured interval, link validity, quiet-hours and delay policy. |
| `ticket-closed-followups` | `ticket.closed` | Optionally open a human review task and optionally notify a user. |

Core still owns the invariants around these workflows. It owns ticket
identity and number, plus the initial SLA. It owns inbound scanning,
idempotency and threading. It owns the transition matrix and WIP caps. It
checks board and client permissions. Close gates for checklists and tasks stay
in core. So do audit and alert grouping. A workflow cannot bypass them. The complete boundary and audit
classification is in
[Ticket lifecycle workflow boundary](../../reference/ticket-lifecycle-workflow-boundary.md).

## Fresh and upgraded organisations

Fresh organisations get every default above **paused**, including the
side-effecting ones. Nothing sends or changes a ticket until an admin opens
the workflow and enables it. **Templates & examples** still lists every
template and can create a separate draft copy at any time.

An organisation that existed before these defaults shipped is marked once by
migration 0293. On the worker's first template sync after upgrade:

- **Ticket received confirmation** installs **enabled**, and any custom copy in
  the organisation's stored `ticket_created_confirmation` email template is
  moved into the workflow's `subject_template` and `body_template` inputs. A
  later edit to that legacy email-template row does not override the workflow.
  Edit the workflow inputs instead.
- **CSAT survey on close** mirrors the saved `csat.*` settings into its inputs
  and installs **enabled** when send-on-resolve was on, **paused** when it was
  off.
- The arrival, status, board-move and post-close defaults install **paused**
  so the upgrade adds no side effect an organisation did not already have.
- Each installed default writes a `workflow.template_installed` audit row.
  Its detail records the template key, enabled state and migration source
  (`legacy_ticket_confirmation`, `legacy_csat_settings` or `default`).

## Edit, disable, duplicate and reset

1. Open **Automations → Workflows** and select the default.
2. Open **Advanced** view to edit the document inputs, or select a node on
   the canvas to edit its settings. CSAT also has a focused form in
   **Settings → Surveys** that edits the same workflow. Each default exposes
   plain inputs. Confirmation has subject and body. Arrival has fields for
   its assignee. It also has a priority field and a tag field, a note and a
   checklist, plus options to notify a user or send email. Status and board
   work have note and notification fields. CSAT has fields for interval,
   link validity, quiet hours and delay. Post-close has task and notification
   fields.
3. After editing in **Advanced** view, press **Apply to canvas** first, then
   press **Save**. If an active workflow's change needs confirmation, confirm
   the new revision. Use **Test run** to simulate against a ticket without
   side effects.
4. Press **Enable** (or **Confirm setup & enable** when the banner names a
   requirement) to turn the behavior on. Press **Pause** to stop it. New runs
   stop immediately and nothing else sends in their place. A CSAT survey an
   earlier close already scheduled across quiet hours or a delay stays in the
   delivery queue and still sends when due.
5. **Fork** creates an independent copy with no template lineage. **Archive**
   disables without deleting the document or run history. **Restore** brings it
   back paused. **Reset to default** restores the shipped document explicitly.

To scope arrival rules to one board or queue, fork or use the template copy.
Add a condition on `event.board_id` in the document, or set the workflow's
`trigger_filter` through the API. The seeded arrival default is deliberately
paused and its optional assign/priority/tag/notification/email branches start
empty, so enabling it as-is only adds its internal note and checklist item.

## Permissions and runs

Every node runs as the workflow owner. The owner needs the authority for the
steps it carries: Tickets edit for ticket actions (including
`ticket.addChecklistItem` and `ticket.sendConfirmation`), and Admin edit for
`email.send`, notifications and CSAT. Node dispatch also re-checks board
access and restricted-client visibility. A missing grant refuses the node,
writes an audit row and fails the run step with the typed reason.

Confirmation and survey nodes are safe under retries: a replayed workflow node
uses a deterministic invocation key so it settles the same outbound and
survey row. Ticket appends (`ticket.addChecklistItem`, comments, notifications)
are not silently deduplicated across different runs. Use conditions and
workflow trigger filters to keep them scoped.

## Related pages

- [CSAT surveys](admin-csat-surveys.md)
- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
- [Ticket lifecycle workflow boundary](../../reference/ticket-lifecycle-workflow-boundary.md)
