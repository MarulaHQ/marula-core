---
description: "Set up the backup verification workflow for a client, record verification and restore results with evidence, and follow up on failures and missed checks."
---

# How to run backup verification for a client

> **Audience:** admin — this guide is for workspace administrators who schedule backup checks and review their results.

The built-in **Backup verification** workflow gives each client a recurring check. Each run opens a verification period, asks a person to confirm backups ran and record a real result, includes a periodic restore check when the period calls for one, and opens one follow-up ticket when a check fails or is missed.

## What one run does

1. **Open the period.** The run opens the verification period for the client and decides whether this period needs a restore check.
2. **Check backups ran.** A task named **Check backups ran** asks for a result (`pass`, `fail` or `not_verified`), the backup scope checked, an evidence reference and a completion note. Nothing is pre-selected. A person must choose the result.
3. **Record the result.** The workflow stores the typed result with its notes, evidence, the person who checked and the completion time.
4. **Restore check when due.** If the period is due for a restore check, a second task asks for the restore source and point, result, evidence and note. When a restore check is not due, that branch ends the run without creating the task. An unresolved due restore carries forward to the next period, so the cadence cannot silently skip it.
5. **Follow up.** A failure opens a follow-up ticket. A missed period or a missing restore proof opens one when it passes its due date.

## Schedule a client

The template ships installed by default and starts paused because it creates tasks and tickets. Confirm its setup and enable it when your team is ready, then open the client record page and use the **Backup verification** panel.

Set these schedule fields:

- **Cadence** — daily, weekly or monthly, plus the check time in the schedule's IANA timezone. Weekly schedules also pick a day of the week. Monthly schedules pick a day from 1 to 28, or 0 for the last calendar day of the month.
- **Responsible team** and **Responsible user ID** — who owns the check for this client.
- **Backup sources or labels** — the free-text list of backup sources this check covers.
- **Restore check every N periods** — how often a restore check is required. The default is 4. The first period is always restore-due.
- **Escalation assignee user ID** — the staff user assigned to follow-up tickets.
- **Schedule enabled** — turn the schedule off without deleting its configuration.

Every input is optional, so a schedule can be created with an empty input object and still runs with the defaults. Saving the schedule stores its inputs on the schedule. Every run started by that schedule receives them.

## How cadence and due dates work

Slots follow the schedule's wall-clock time in its timezone. On a spring-forward day the missing local time is skipped, and a fall-back ambiguity uses the earlier occurrence. If the worker misses a slot because of an outage, the missed slot is recorded and skipped instead of firing a backlog of runs.

A period is due 24 hours after its slot. A verification result or restore result recorded after the due date still counts, and it resolves the open follow-up for that period when the result is a pass.

## What counts as pass, fail or miss

- **Pass** — a person chose `pass` after checking the backups or restore and supplied the required scope, evidence and note. A later pass on the same period resolves the open follow-up for that failure kind.
- **Fail** — a person chose `fail`. A failed verification opens a `verification_failed` follow-up. A failed restore opens a `restore_failed` follow-up.
- **Not verified** — a person could not verify the backup or restore and chose `not_verified`. It is stored as recorded, opens no follow-up and resolves no existing one.
- **Missed** — the worker's overdue sweep finds a period past its due date with no verification result and opens a `missed` follow-up.
- **Restore missed** — the period has a verification result, still requires a restore check, and has no restore result past its due date. The sweep opens a `restore_missed` follow-up.

Waiving a task or letting it expire does not record a pass. The period stays without a result, and the due-date sweep treats it as missed.

## Follow-ups and resolution

Each client and period can have at most one follow-up of a given failure kind. Repeating a failed report, replaying the worker sweep or retrying a schedule sweep returns the existing follow-up instead of creating a duplicate. A new follow-up creates one normal ticket on the organization's default board, linked to the client and period and assigned to the escalation assignee when one is configured. When a later pass records the matching verification or restore result, the open follow-up is marked resolved with its resolution time and stays in the client's follow-up list.

## Who can see what

The client panel shows the last verification, the last restore date, open follow-up count, schedule configuration, period history and follow-ups. The team queue lists clients that are failing, overdue or otherwise need attention.

Reading a client's history requires client view permission and follows the client's restricted visibility list. The team queue requires admin view permission and hides restricted clients the viewer cannot open. Another organization cannot read either surface.

## What this workflow does not do

The workflow records a person's check. It does not connect to a backup vendor, inspect backup files, run a restore or certify compliance. A person must confirm the result and enter an evidence reference such as a job link, report name or backup date. Notes are limited to 8,000 characters and evidence to 4,000 characters. Any AI-assisted variant may draft wording, but a person still confirms the recorded result and follow-up.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Run workflows, schedule them and complete tasks](admin-workflow-tasks-runs.md)
- [Use the Workflow Studio canvas](admin-workflow-studio.md)
