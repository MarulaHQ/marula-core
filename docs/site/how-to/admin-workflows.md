---
description: "Run workflows across tickets, clients, invoices and organisation-wide records, with typed inputs, schedules, human tasks and optional AI steps."
---

# How to run and schedule workflows

> **Audience:** admin — workflow authoring, schedules and AI steps are admin work. Human tasks are completed by the assignee or a member of the assigned role.

A workflow is a versioned document that runs a sequence of typed nodes against a subject. This page covers the expanded engine: what a workflow can act on, how to start one, how to schedule it, how human tasks park a run, and how deterministic and AI-augmented workflows differ. Ticket lifecycle defaults (confirmations, arrival triage, status/board follow-ups, CSAT and post-close work) live in [Ticket lifecycle default workflows](admin-workflow-ticket-lifecycle.md).

## 1. Pick the subject and trigger

Every workflow declares a **subject kind**, which is one of `ticket`, `board`, `client`, `asset`, `user`, `invoice`, `contract` or `organization`. The subject decides what the run is about and which permissions and client scope checks apply.

- Ticket and board workflows keep the original behaviour.
- Client, asset, user, invoice and contract workflows resolve the record through its org-scoped service and check that the caller can see its client.
- Organization workflows carry no record id. Use them for period closes and other org-wide jobs with typed inputs.

Event triggers accept a closed filter (`trigger_filter`) for a board, a client, and exact event payload fields. Filters are data, not scripts: they cannot name arbitrary events or SQL.

## 2. Declare typed inputs and run on demand

A workflow may declare `inputs` with `text`, `long_text`, `number`, `boolean`, `date`, `select` or `user` types, including required flags and defaults. Inputs are validated before anything is queued.

Use **Run now** (`POST /api/v1/workflows/documents/{id}/run`) to start any workflow against a valid subject with typed inputs. The caller needs the workflow's edit permission and permission on the subject. Manual runs record who pressed Run now. The run still executes as the workflow owner under the owner's current permissions, which are re-checked on every start and resume.

## 3. Schedule automatic starts

Schedules are typed cadences, not cron expressions: `daily`, `weekly` or `monthly`, at a wall-clock time in an IANA timezone. A monthly schedule may use day `0` for the last calendar day of the month, which keeps month-end closes on the right date. Weekly and monthly shapes are validated at save time.

A schedule is scoped to the whole organisation or to one subject, and there is one schedule per workflow and scope. Creating, changing, enabling and disabling a schedule is audited. The worker sweeps due schedules on the existing queue: each slot is claimed once, recorded in a per-slot ledger, and skipped if its workflow is disabled. When an outage crosses later slots, the sweep records the missed slot and advances to the first future occurrence instead of replaying a backlog.

`trigger.schedule` is wired to these schedule rows. A scheduled start is refused when the workflow has no valid, enabled schedule for its scope. A scheduled run has no operator to fill inputs, so a workflow with a required input that has no default is refused when you attach or enable a schedule. Give the input a default or make it optional first.

## 4. Assign human tasks

Use `human.task` when a person must do work and record evidence. The run parks in `waiting` until the task is completed, waived or expired.

| Field | What it controls |
|---|---|
| `title`, `instructions` | What the assignee sees. |
| `assignee` | A named user, a role's members, the subject owner, the run starter, or any eligible member. |
| `dueIn` / `dueAt` | When the task is due. The task surface derives an overdue flag. |
| `expiresIn`, `onExpiry` | When the task expires and whether the run fails, continues or routes to its error branch. |
| `fields`, `checklist`, `evidence` | A structured form, checklist items and required evidence such as a note or attachments. Completion validates these rules, and attachment ids go through the existing attachment and malware-scan gate. |

Only an entitled assignee or role member can complete or waive a task, and the caller must still see the task's client under client scope. A waiver requires a reason. Completion and waiver are atomic, so two people cannot close or advance the same task twice. Completed, waived and expired tasks are addressable downstream through `$ref` and conditions.

`flow.awaitApproval` is still the approval gate for a yes/no decision on an agent proposal. Use it for approval decisions and `human.task` for work and evidence. `human.task` also works inside `flow.foreach`, creating one task per item.

The task inbox (`GET /api/v1/workflow-tasks`) lists your assigned tasks, includes overdue counts and status filters, and returns completed history when asked.

## 5. Test with simulation before running

`POST /api/v1/workflows/documents/{id}/simulate` validates the document, subject and inputs and evaluates the graph without side effects. It reports the steps that would run, the actions and effects that would be attempted, the human tasks that would be created, and the AI steps that would be called. Simulation never writes a record, creates a task, sends a notification or calls a model.

Step values resolve through explicit namespaces: `event.<path>`, `subject.<path>`, `inputs.<path>` and `nodes.<id>.<path>`, or a typed `$ref` object with `from: inputs | event | subject | nodes`. A missing reference is a typed failure, not a silent null. There are no expressions or scripts.

## 6. Know whether a workflow uses AI

Every document has an execution mode. **Deterministic** workflows contain no AI node and always run with AI switched off. **AI-augmented** workflows name their AI steps explicitly with `decision.ask`, `ai.completion` or `ai.transcription`. The mode is derived from the nodes when omitted, and declaring a mode that conflicts with the graph is refused.

AI nodes run through the same admission pipeline as the rest of Marula: the organization AI setting, per-surface grants and allowlists, model policy, sealed credentials, usage caps and the usage ledger. Refusals are typed (`ai_features_disabled`, `ai_surface_disabled`, `ai_surface_not_granted`, cap, credential and model errors). The run ledger records per-step AI evidence: node id, surface, provider and model, token usage, decision answers and verdicts, and whether the step was skipped or refused.

AI steps can fail deterministically. Set `onError: route` on an AI node and connect its error edge to a fallback branch, or inspect the failure output (`available: false`, `error`, `errorCode`) downstream. An AI failure never silently continues down a branch that assumed an answer. Non-idempotent AI calls are refused by retry paths, and each completed AI node call is stored against its invocation so replaying a queue job reuses the result instead of buying the call again.

## What you learned

- Workflows act on eight subject kinds and carry typed inputs validated before a run.
- Schedules are typed cadences with audited writes, a worker sweep, idempotent slot claims and skipped missed slots.
- `human.task` is work with evidence and works in parallel and foreach flows, while `flow.awaitApproval` remains the approval decision.
- Simulation previews every step and effect without touching records, tasks, notifications or models.
- Deterministic workflows run without AI. AI-augmented workflows opt in node by node and obey the organization's AI admission rules and caps, with audit records.
