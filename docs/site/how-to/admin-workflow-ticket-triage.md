---
description: "Run the built-in Ticket triage & routing workflow, choose its trigger, and understand exactly what it writes to a ticket."
---

# How to triage and route tickets with the built-in workflow

> **Audience:** admin — this guide is for workspace administrators who configure workflows and triage tickets.

**Ticket triage & routing** is a deterministic default workflow with the template key `ticket-triage`. It turns a new or existing ticket into a classified, prioritised, SLA-bound and assigned unit of work, then asks a person to record the first response and checks that a real staff response exists on the ticket.

It installs for every organisation, starts paused, and uses no AI nodes. It works with AI switched off.

## Start it

Open the ticket and use the **Workflows & tasks** panel on the ticket record, then press **Run now**. The panel lists the workflow once it is enabled. The same start is available from the workflow canvas, or by calling `POST /api/workflows/documents/{id}/run` with the ticket as the subject and any start inputs you want to apply.

The workflow also carries an optional **ticket created** event trigger (`ticket.created`). When you enable the workflow, each new ticket starts triage automatically. For manual-only use, select `trigger.manual` and enable the workflow; it then stays available in the **Workflows & tasks** panel. A paused or disabled workflow is hidden from that panel, but you can still start it from the workflow canvas or the API.

At most one triage run per ticket can be active. A second start for the same ticket while a run is running or waiting on a person is refused with a conflict. Event delivery replays are suppressed by the engine, so a redelivered `ticket.created` event does not create a second run.

## Start inputs

Every input is optional. Starting a run applies only the values you submit; the workflow never guesses a classification, priority, policy, board or assignee.

| Input | What it does |
| --- | --- |
| Ticket type (`type_id`) | Sets the ticket's type. The id must be an active type in this organisation. |
| Ticket category (`category_id`) | Sets the ticket's category. The id must be an active category in this organisation. |
| Tag (`tag`) | Replaces the ticket's tags with this one tag name. Leave blank to keep existing tags. |
| Priority (`priority`) | Sets the priority to `p1`, `p2`, `p3` or `p4`. |
| SLA policy (`sla_policy_id`) | Applies a named SLA policy and recalculates the ticket's SLA clocks. |
| Target board (`board_id`) | Moves the ticket to another board through the board move path. |
| Status (`status`) | With a target board, selects the status on that board. Without a board, transitions the ticket on its current board. |
| Assignee (`assignee_id`) | Assigns an active staff member. |
| Follow-up task (`needs_follow_up`) | When true, adds the optional missing-information follow-up task. It defaults to false. |

## What the run writes

Each step runs only when the matching input is present or a person supplies a value. Every write goes through the same validated paths the ticket surface uses, so the usual errors, events, audit rows, board views and SLA recalculation apply.

1. **Classify the issue.** A supplied type or category is written through the ticket update path. Unknown, other-organisation or retired taxonomy ids refuse with a typed error instead of being stored. A supplied tag resolves against the organisation's tags and replaces the ticket's tags.
2. **Set priority and SLA.** A supplied priority is written through the priority path. A supplied SLA policy applies through the SLA path. If priority is supplied without a policy, the organisation default policy recalculates the SLA clocks. If neither priority nor policy is supplied, the ticket keeps its existing SLA.
3. **Route to queue or assignee.** A board move uses the normal board move path with its membership and transition checks. A status without a board uses the normal transition path. A supplied assignee must be an active member of the organisation. Invalid boards, statuses or assignees refuse with a typed error.
4. **Record the first response.** The workflow creates a human task with a checklist. A person replies to the client through the ticket's own comment or email path, then completes the task with the reply details.
5. **Optional follow-up.** When `needs_follow_up` is true, the workflow creates a second human task for missing information. The person can enter a waiting status name on the task form; completing the task then transitions the ticket to that status through the normal transition path.

All human tasks appear in the ticket's **Workflows & tasks** panel and in **Automations → My tasks**. Required tasks gate completion, and a waiver records its reason and the person who waived it.

## The first-response boundary

Recording the first response happens on the ticket, not in the workflow. Completing the human task does not create a comment, send an email or set a first-response timestamp. After the task is completed, the workflow runs a verification step that looks for the earliest staff-authored comment on the ticket and links it as the first response.

If no real staff-authored response exists, verification refuses and the run does not finish. Comments created by the workflow itself have no staff author and do not satisfy the check. A waived response task skips verification, so the workflow still never invents a response or a timestamp. This keeps the ticket's first-response evidence tied to a real staff action.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
- [Run workflows and complete tasks](admin-workflow-tasks-runs.md)
- [Set up SLA calendars and policies](admin-sla-calendars.md)
