---
description: "Run the seeded New-hire onboarding workflow to invite a new staff member inactive and track identity-provider access, licences, equipment and training sign-off."
---

# How to run a new-hire onboarding workflow

> **Audience:** admin — this guide is for workspace administrators who onboard new staff members.

The **New-hire onboarding** workflow is a seeded default template with the stable key `new-hire-onboarding`. It acts on a staff `user` subject, runs manually and is deterministic: it contains no AI nodes and works with AI switched off. It is marked as having external side effects, so a seeded copy installs paused until you confirm setup and enable it.

## What the start action creates

Starting the workflow creates the Marula user through the normal invitation path. The user row lands **inactive** with an unusable password hash. The run never sets a password and never bypasses the invite token or invitation email. The starter also gets the one-time setup token in the start response, shown once, so it can be delivered out of band when email transport is not configured.

Before anything is created, the start validates the inputs:

- the email format and the required employee name and email
- the primary role and any additional roles against the same builtin preset rules as **Settings → Team**
- an optional manager/owner as an active staff member
- the duplicate email check across every user state in the org

A duplicate email returns a typed `409 user_email_taken`. An unknown role returns a typed `422 invalid_org_role`. Neither creates a user, invite, job, event or email. A start for a new hire also requires an `idempotency_key`: repeating the same key and payload returns the same user, invite token and job, and creates no second user, invite or email. Reusing the key with a different payload returns `409 idempotency_key_reused`.

The start requires **Admin edit** and **Manage users** for the caller, and the workflow owner must hold the same grants because runs execute as their owner. An org or caller without those grants is refused before any user exists.

## Inputs

| Input | Required for a new hire | What it is |
| --- | --- | --- |
| `employee_name` | Yes | Name shown on the new account and invitation. |
| `employee_email` | Yes | Work email for the invitation. |
| `role` | Yes | Primary builtin role preset: `owner`, `admin`, `dispatcher`, `senior_tech`, `technician`, `bookkeeper`, `auditor` or `read_only`. |
| `additional_roles` | No | Comma, semicolon or newline separated additional builtin role presets. |
| `start_date` | No | Planned start date (`YYYY-MM-DD`). |
| `manager_user_id` | No | Active staff user who owns the onboarding tasks and final review. When omitted the run starter owns every step. |
| `equipment_notes` | No | Notes about tools, kits, devices or loans to prepare. |
| `licence_notes` | No | Notes about required software licences. |
| `required_training` | No | Required reading, training or policy acknowledgements. |

Starting for an existing user subject is also possible. That path skips the invite and uses the selected user record.

## Steps and evidence

Every step is a `human.task` with a checklist, a due date, an expiry (`7d`, `14d`, `21d` or `30d`) and an evidence note requirement. A task expires and fails the run when it is not completed, waived or already closed. Completion records who did it and when. Waiver requires a written reason and records the actor. Required form fields must be supplied with the completion note.

| Step | What is automatic | What a person records |
| --- | --- | --- |
| Account and role | The invite creates the inactive user with the validated roles, stores the hashed setup token, queues the invitation email, emits `user.invited` and writes the audit trail. The run links the new user as its subject. | Confirm the requested role(s) for review, wait for the person to accept the invitation and become active, or waive with a reason. |
| Account opening check | `user.onboardingStatus` reads the real active flag, invite acceptance state, roles, tool checkouts, equipment serial whereabouts and assigned stock locations into the run timeline. | — |
| Identity-provider account | — | Provider, username or UPN, completion date and an optional existing connection reference. Marula does not call an identity provider and offers no external provisioning. |
| Licences | The run passes your licence notes into the task instructions and refuses nothing on its own. There is no licence procurement integration. | List each licence with its name, reference or assignment. Record its owner and due date, and attach evidence. Never copy licence keys or passwords. |
| Equipment | The run passes your equipment notes into the task instructions, then reads real tool checkouts and assigned stock locations into the timeline. | Allocate tracked tools, kits, devices or loans through the existing stock, tool, asset or loan records where they exist and link the record. When no record models the item, record the manual handover with an owner and return due date. |
| Equipment check | `user.onboardingStatus` lists the real linked record ids for checkouts, kits, stock items, serials and locations. | — |
| Training and policy sign-off | The run passes the required training set into the task instructions. Existing documents, KB articles and sign-off records stay the source. There is no separate LMS or policy engine. | Link the document, KB article or sign-off record where available, record who acknowledged it and when, attach the acknowledgement when one exists and summarise the evidence. |
| Final onboarding review | — | The manager/owner (or run starter when no manager is set) confirms every required step is done or waived and records the confirmation. |

A run completes only after every human step, including the final review, is completed or waived. The final timeline and audit record the invite state, actions, linked records and evidence. Invite tokens, token hashes, passwords and secret values never appear in run output, task fields, notes or audit details.

The shipped template is deterministic and works with AI switched off. It contains no AI steps. If your organisation wants AI suggestions for role-specific onboarding items, fork a copy and add the AI steps there as an explicit mode.

## Start the workflow

1. Open **Automations → Templates & examples**, use or enable the seeded New-hire onboarding default, and confirm setup. The seeded copy starts paused.
2. Open **Settings → Team** and press **Start onboarding** next to **Invite member**. The form asks for the name, work email, role(s), start date, manager/owner, equipment notes, licence notes and required training set.
3. Submit the form. The invite is created, the invitation email is queued and the workflow starts its checklist.

To start from an API client:

```bash
curl -X POST "$MARULA_API_URL/api/v1/workflows/documents/$WORKFLOW_ID/run" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{
    "subject_kind": "user",
    "idempotency_key": "new-hire-ada-2027-01",
    "inputs": {
      "employee_name": "Ada Newhire",
      "employee_email": "ada@example.com",
      "role": "technician",
      "additional_roles": "senior_tech",
      "start_date": "2027-02-01",
      "equipment_notes": "Laptop and toolbox",
      "licence_notes": "Microsoft 365 E3",
      "required_training": "Security policy"
    }
  }'
```

The completed run is visible on the new user's row in **Settings → Team** under **Workflows**, on **Automations → Runs**, and its tasks appear in **Automations → My tasks**. Complete or waive them with evidence there.

## What it deliberately does not do

- It never sets a password or bypasses the invite-token and invitation-email path. The user accepts the invite at `/accept-invite` like any team invite.
- It does not provision external identity-provider accounts, buy or assign software licences, or build a learning-management or policy-sign-off system.
- It does not copy secret values, passwords, licence keys or invite token hashes onto the run. Link the real record or attach evidence instead.
- It does not pretend activation: if the invited person has not accepted, leave the account step open or waive it with a reason.
- It does not change roles after invite acceptance beyond the roles assigned at invite. Later role changes remain an explicit admin act.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Complete workflow tasks and read runs](admin-workflow-tasks-runs.md)
- [Manage users and invites](admin-users-invites.md)
- [Understand role permissions](admin-roles-and-permissions.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
