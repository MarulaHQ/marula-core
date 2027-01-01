---
description: "Run the built-in Offboarding workflow for a staff user or a client portal contact, with a tracked checklist and evidence for every step."
---

# How to run an offboarding workflow

> **Audience:** admin — this guide is for workspace administrators who offboard staff users or client portal contacts.

The built-in **Offboarding** workflow turns an offboarding checklist into a tracked run. One template covers two subjects: a **staff user** and a **client portal contact**. The workflow reads the subject kind and follows the matching steps. It runs in deterministic mode, works with AI switched off, and never contains AI steps.

## Start an offboarding

- **Staff user:** Open **Settings → Team**, press **Workflows** on the person's row, and press **Run now** on Offboarding.
- **Client portal contact:** Open the client record and use **Workflows & tasks → Run now** on Offboarding.
- **From the studio:** Open **Automations → Templates & examples**, use or enable the Offboarding default, and run it for a user or client record.

Two optional inputs refine the run:

- **Reassign open work to** — an active staff user who receives open tickets and project tasks. Leave it empty to record manual handover on the checklist.
- **Portal user email** — for a client subject, the email of the portal user to disable. Leave it empty to disable the portal access from portal admin and record evidence on the task.

A second start for the same subject is refused while an earlier offboarding run is still open. Repeating a step does not repeat a destructive action.

## Staff user steps

| Step | What runs | Automatic or manual |
| --- | --- | --- |
| Disable Marula account | Deactivates the account through org user management and revokes live sessions. | Automatic |
| Revoke machine access | Revokes active API keys owned by the person through API key management. | Automatic |
| Shared credentials and shares | Revokes active share links created by the person, then asks a person to review shared vault entries and record revocation or rotation. | Automatic revoke, manual review |
| Offboarding inventory | Lists owned API keys, open tickets, project tasks, open tool custody and active share links from real records. | Automatic |
| Open work handover | Reassigns open tickets and project tasks when a reassign-to user is supplied. Otherwise the checklist asks a person to reassign each item or create a follow-up with an owner and due date. | Automatic when input is supplied, manual otherwise |
| Recover devices and keys | Lists tool checkouts, kits, loans and assets linked to the person and records each as returned, outstanding or follow-up assigned. Items with no ownership link stay a manual checklist note with evidence. | Manual |
| Final access review | Confirms every step is done or waived, with a recorded reason, actor and evidence. | Manual |

## Client portal contact steps

| Step | What runs | Automatic or manual |
| --- | --- | --- |
| Disable portal access | Disables the portal user through the portal admin path when a portal email is supplied. Otherwise the checklist asks a person to disable the portal user and record evidence. | Automatic when email is supplied, manual otherwise |
| Review portal access | Confirms the portal user is disabled and reviews portal-visible sessions and access. | Manual |
| Return client devices and keys | Records each client device or key as returned, outstanding or follow-up assigned. | Manual |
| Handle open portal requests | Reviews open portal requests, tickets and assignments, reassigns or closes them, and notifies the client account owner. | Manual |
| Final portal review | Confirms every step is done or waived with evidence. | Manual |

Every human task has a checklist, an owner, a due date and a completion note requirement. A task can be completed only with the required evidence, or waived with a written reason. The run cannot finish while a required task is still open.

## Automatic actions, permissions and refusals

Actions that change access call the same permission-checked paths as the staff screens. They do not run direct SQL. Destructive steps refuse protected cases with typed errors:

- A user cannot deactivate their own account.
- The last active owner or admin cannot be deactivated.
- Portal users outside the caller's client visibility cannot be disabled.
- Missing grants refuse the action and write an audit row.

The workflow runs as its owner. The owner needs **Admin edit**, **Manage users**, **Manage API keys**, **Portal admin** and **Secrets edit** to enable and run the Offboarding workflow. The steps that only collect evidence are assigned to the run starter by default. An admin can transfer workflow ownership from the canvas if the current owner leaves.

## No delete, no secret values

Offboarding disables access and records evidence. It never deletes users, tickets, devices, share links, portal users or history. Disabling an account signs the person out and blocks login; the account remains in the directory and can be reactivated.

Run output, timeline and tasks record key ids, key names, prefixes, share ids and record links only. Secret values, passwords, token hashes and key material are never copied into the run, a completion note or a task. When a credential has no automatic revoke path, record a manual checklist step with evidence and rotate the credential outside the run.

## Review the run

Open **Automations → Runs** to inspect the timeline, step output and links to the real ticket, task, key and share records. Open **Automations → My tasks** to complete or waive checklist steps. Every action, refusal and waiver is written to the audit trail with the acting user and time.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Complete workflow tasks and read runs](admin-workflow-tasks-runs.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
- [Manage users and invites](admin-users-invites.md)
- [Set up the portal](admin-portal-setup.md)
