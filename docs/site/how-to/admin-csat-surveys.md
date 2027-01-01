---
description: "Set up satisfaction surveys on ticket resolution through the ticket-closed-csat default workflow, with intervals, link validity, quiet hours and delay."
---

# How to set up CSAT surveys on resolution

> **Audience:** admin — survey policy lives in a default workflow, and the mail
> transport it depends on is an Email-settings decision.

## Prerequisites

- Admin access to **Settings → Surveys** or Workflow Studio.
- An outbound mail transport configured under **Settings → Email**. With
  transport `none`, nothing sends — surveys are not queued and the CSAT
  sections on scorecards stay honestly empty.

## One sentence of doctrine

> "One survey per resolved ticket, at most one per client per interval,
> never inside quiet hours even when a delay is set, and every link works
> exactly once."

## 1. How the default owns the policy

The seeded workflow **CSAT survey on close** (`ticket-closed-csat`) is the
organisation's survey switch and policy document. Its trigger is
`ticket.closed` and its single action is the code-backed `csat.request` node.

- **Enabled** means send a survey when a ticket closes.
- **Paused or disabled** means no new survey is queued on ticket close. There
  is no hidden fallback to the old worker consumer. A survey an earlier close
  already scheduled across quiet hours or a delay remains in the delivery queue
  and still sends when due.
- Its inputs hold the policy: minimum interval per client, response-link
  validity, quiet-hours start and end in the org timezone, and an optional
  delay such as `24h` or `30m`.
- The survey row, single-use token hash, response link, scorecard storage and
  response storage stay in code and the database.

Fresh organisations install the workflow paused. Existing organisations that
already had CSAT enabled are migrated to an enabled workflow with their
saved interval and link validity. Its quiet hours are copied too. Organisations
with CSAT off get the workflow paused with the same copied values.

## 2. Turn surveys on and shape the policy

Use **Settings → Surveys** for the focused form. It edits the same
`ticket-closed-csat` workflow document: the send-on-resolve checkbox enables
or pauses the workflow, and the fields update the workflow inputs.

For advanced changes, open **Automations → Workflows** and edit **CSAT survey
on close** directly. You can fork a copy, change its trigger filter, archive
it, reset it to the shipped template, or inspect its runs. Changing its
trigger or removing `csat.request` changes when or whether surveys run.

- **Minimum interval per client** (default 168 hours): a client who already
  received a survey inside the window is skipped. The skip is recorded with
  reason `min_interval` so you can see the policy working.
- **Response link validity** (default 14 days): how long the emailed link
  works. Links are single-use regardless. A second open gets an honest
  "invalid, used, or expired" page, never a second ballot.
- **Quiet hours** (optional `HH:MM` window in the org timezone): surveys
  arriving inside the window are deferred to its end, then sent. Leave both
  bounds empty and set no delay to send as soon as a survey is queued.
- **Delay**: optional wait before a survey becomes due. The worker's deferred
  sweep sends it when the time arrives, including across quiet hours.

The workflow runs as its owner and re-checks authority at run time. Its owner
needs Admin edit, and the ticket must still be visible to that owner under
client scope.

## 3. Where responses land

- **Scorecards** — each tech's card gains a CSAT block (responses, average
  score, low scores at ≤ 2) once the org has real responses. Before that the
  section stays "not yet available" instead of showing a fake zero.
- **Team scorecards → Client satisfaction** — the per-client rollup table
  for owners and admins.
- **Automations** — the *CSAT response recorded* trigger with the *CSAT score
  below N* condition fires on low scores. Use it to notify a manager or add an
  internal note while the ticket is still fresh.

## 4. The response experience

Clients open the tokenized link from the resolution email and sign in to
the portal — the sign-in is the attribution, so responses are never
anonymous. They pick 1–5 with an optional comment and see a thank-you
state. The link in the email and the in-app route are the same single-use
token.

## Troubleshooting

- **No surveys arriving** — check the transport (Email settings), the
  `ticket-closed-csat` workflow's state on Workflow Studio, its owner's
  authority, and whether the client is inside the minimum interval or a quiet
  window.
- **A link does not work** — it was already used or its validity has run
  out; there is no override, by design.
- **Upgraded from an older release** — open Workflows → Runs for the
  `ticket-closed-csat` workflow and check the audit log for the migration
  record. The old `csat.*` settings are copied during migration. Later edits
  belong in the workflow.
