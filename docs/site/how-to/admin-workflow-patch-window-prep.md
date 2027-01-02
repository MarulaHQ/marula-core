---
description: "Schedule patch-window preparation for a client, confirm the window and conflicts, notify contacts, line up work and record the outcome."
---

# How to run patch-window prep for a client

> **Audience:** admin — this guide is for workspace administrators who plan client patch windows and review what happened.

The built-in **Patch-window prep** workflow gives each client a repeatable change window. A per-client schedule starts the prep run ahead of the window, or you can start an ad-hoc window from the client record. Every prep step is a required task with evidence, and the outcome is stored on the client for audit. It works with AI off and does not create a separate calendar or notification transport.

## What one run does

1. **Open the window.** The run resolves the window from the configured lead time and timezone, then snapshots real conflicts and open risks: overlapping appointments and calendar exclusions, maintenance periods on the organisation's SLA calendars, and open high-priority or due-soon tickets for the client.
2. **Confirm the schedule and window.** The task **Confirm the patch window schedule** asks you to confirm the schedule and window. When conflicts exist, a second checkbox must be ticked to acknowledge that you are continuing over them. Submitting without that acknowledgement is refused.
3. **Notify contacts.** The run sends the notice from the editable **Patch window notice** email template through the normal outbound email stack to the selected client contacts. Each recipient is logged on the window with a `queued`, `held` or `failed` state. Without a configured email transport or contacts the state is `held`. A send failure is `failed`. A replay or retry returns the existing ledger row and never queues a second copy.
4. **Check maintenance periods and open risks.** The task **Check maintenance periods and open risks** lists the records found for the window. Review each one, enter record links and a completion note, and record what you decided.
5. **Line up the technician's work.** The run creates two pre-window project tasks in the client's **Patch windows** project, with due dates before the window, assigned to the responsible technician when set and labelled with the responsible team. Confirm they appear in the normal project task views and Today/My work.
6. **Record the outcome.** After the window, choose `went_ahead`, `blocked` or `cancelled`, add notes and an evidence reference, and mark follow-up work when needed. A blocked or cancelled window opens one follow-up project task when `followup_on_incomplete` is true. The outcome and evidence stay visible in the client's patch-window history and in the run ledger.

## Schedule a client

The template ships installed by default and starts paused because it sends client email, creates tasks and writes records. Confirm its setup and enable it when your team is ready, then open the client record page and use the **Patch-window prep** panel.

Set these schedule fields:

- **Cadence** — daily, weekly or monthly, plus the prep time in the schedule's IANA timezone. Weekly schedules pick a day of the week. Monthly schedules pick a day from 1 to 28, or 0 for the last calendar day.
- **Lead time before window (hours)** — how far ahead of the patch window the run opens. The schedule slot is the prep start. The window starts this many hours later. The default is 72.
- **Window duration (hours)** — the window end when no explicit end is supplied. The default is 2.
- **Sites or scope** — the free-text scope shown on the window and in the client notice.
- **Responsible team** and **Responsible technician** — who owns the pre-window work. When a technician user is set, the project tasks are assigned to them. The team label is recorded with the tasks.
- **Notify contact IDs** — optional comma-separated client contact IDs. Leave empty to notify every client contact with an email address.
- **Extra notice emails** — optional extra recipients, comma or newline separated.
- **Maintenance or blackout note** — known maintenance periods or blackout notes included with the notice and task instructions.
- **Send client notice** — clear this when the organisation contacts the client another way. The run skips the notice and the window records that no notice was sent.
- **Create follow-up work for an incomplete window** — when on (the default), a blocked or cancelled outcome creates one follow-up project task.
- **Schedule enabled** — turn the schedule off without deleting its configuration.

Every input is optional with a default, so a schedule can be created with an empty input object and still runs. Saving the schedule stores the inputs on the schedule and every run it starts receives them. Unknown inputs are refused.

## Start an ad-hoc window

In the client record's **Patch-window prep** panel, use **Start an ad-hoc window** to start the same workflow for a one-off window without a schedule. Fill the window start and optional end in the schedule timezone, or leave the start empty to use the current time plus the lead time. The run uses the same prep checklist, notice template and outcome record as a scheduled run.

## Timezone and DST

Schedule slots follow the schedule's wall-clock time in its IANA timezone. On a spring-forward day the missing local time is skipped. A fall-back ambiguity uses the earlier occurrence. A run opened from a schedule slot sets the window start to that slot plus the lead time, so the prep run always starts ahead of the window by the configured lead time. An explicit manual local time inside a spring-forward gap is refused rather than shifted silently.

The worker sweep claims each due slot once on the existing per-slot ledger. An outage that crosses a later slot records the missed slot and advances to the next future slot instead of replaying a backlog. Replaying the sweep creates no duplicate job or run.

## Notices, held states and duplicates

The editable email template lives under the email templates settings with the slug `patch_window_notice`. It can use the usual contact, client, organisation and user variables plus `{{patch.window_start}}`, `{{patch.window_end}}`, `{{patch.timezone}}`, `{{patch.scope}}` and `{{patch.note}}`.

Each recipient has one delivery row per window. A message enters the outbound ledger with a stable message id for that window and email address, so a retry or replay sees the existing row and records `already_queued` instead of sending again. The window state is `queued` when every recipient was queued, `held` when no transport is configured or no contacts are available, and `failed` when a send failed. The notification review task asks a person to record the real state; a sent state is never claimed for a message that was not queued.

## Conflicts and open risks

Conflict detection reads existing records only:

- appointments for the client or responsible technician that overlap the window.
- calendar exclusions for the responsible technician that overlap the window.
- maintenance windows on the organisation's SLA calendars that overlap the window.
- open high-priority (`p1`, `p2`) or due-soon tickets for the client.

The window stores the conflicts and risks found when it opened. Conflicts require an explicit acknowledgement in the confirmation task before the run continues. The risk review task lists the same records and records the links and notes a person reviewed. Nothing creates a second calendar or changes those source records.

## Required steps and recorded outcomes

The five prep tasks are required. Each requires a completion note and its declared fields. The confirmation task requires the schedule-confirmed checkbox. The risk task requires the reviewed checkbox, and the outcome task requires an outcome and an evidence reference. A task can be waived through the normal workflow task path with a reason and a recorded actor. A run completes only after every required task is completed or waived. Expired tasks fail the run.

The outcome is recorded on the window with notes, evidence, the person and the time. The client's **Patch-window prep** panel shows upcoming windows and their prep completion state. It also shows the last outcome and the full window history, with conflict and notice state on each window. The same data is in the workflow run ledger. A blocked or cancelled window opens at most one follow-up project task when follow-up is requested.

## Who can see what

The client patching view requires client view permission and follows the client's restricted visibility list. Schedule changes, manual starts and the workflow actions require admin edit permission and run as the workflow owner under the owner's checks. Another organisation cannot read a client's patch windows or notification rows. Both tables use org row-level security.

## What this workflow does not do

It does not run patches, connect to remote management or keep an automated maintenance-window enforcement engine. It does not create a second calendar or availability model, and it does not add a notification transport. Notices use the existing outbound email stack. The template is deterministic with no AI nodes. Any future AI-assisted variant must be labelled and keep a deterministic fallback, human approval before any external send, and no hidden sends.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Run workflows, schedule them and complete tasks](admin-workflow-tasks-runs.md)
- [Use the Workflow Studio canvas](admin-workflow-studio.md)
- [Edit the emails Marula sends](admin-email-templates.md)
- [Configure SLA calendars and escalation ladders](admin-sla-calendars.md)
