---
description: "Describe a report or a whole dashboard in typed words or on-device speech, review the checks, then accept it into the builders."
---

# Describe reports and dashboards

> **Audience:** both — admins and staff with Reporting create and view access.
> The same AI admission rules apply to described reports and dashboards.

Open **Reports** (`/reports`), **Describe a report** (`/reports/author`) or
**Dashboards** (`/dashboards`) and choose **Describe a report** or **Describe a
dashboard**. The draft uses the same views, measures, filters, card shapes and
sizes as the report builder. Nothing is saved until you accept it.

## Describe a report

Type what the report should answer. Include the data view, the grouping, the
measure, any filter and the chart or table you expect. Choose **Generate a
draft**.

The server validates the proposal against the reporting registry and runs it
through the same inline execution path as **Run**. You see the plain-English
read-back, the shape, window, refresh and size, a structural diff, typed
registry issues and the data-check findings. A chart with no rows, a stat with
no value, a table with no headers or a window wider than its refresh is a
finding, not a draft you can accept.

Choose **Accept and save** to store it through the existing report definition
route. **Edit in the builder** opens the same builder at the same spec.
**Reject** removes the draft and writes nothing.

## Describe a dashboard

Choose **Describe a dashboard** on `/dashboards`. Say which cards the
dashboard should show and which one matters first. Generate a draft to receive
up to eight saved-report cards, each with its own name, read-back, diff,
issues and findings.

The preview shows the proposed order on the twelve-column grid. A card that
was duplicated, missing or out of range in the model's answer is corrected in a
visible "Order adjusted" note. Every card is checked through the real data
path. Accept stays off when a card fails, a finding survives or the data check
did not run.

Choose **Add to dashboard** to keep your current cards and append the new ones
in the drafted order. Choose **Replace dashboard** to replace the layout with
only these cards; saved reports are not deleted. Accept creates each report
through the normal definition route, then writes the arrangement once through
your dashboard settings.

If a report cannot be created, the panel attempts to remove earlier reports
from that attempt and does not change the dashboard. Cleanup can fail: an
earlier report may remain saved. Use **Review reports** to handle any reports
listed there before trying again. If the reports are created and the
arrangement write fails, the reports stay in **Reports** and the panel offers
**Retry placing reports**. That retry uses the existing reports and does not
create duplicates. Once reports from the draft exist, accepting again and
**Reject** are unavailable until placement is retried or the reports are
handled in **Reports**. Before any report is created, **Reject** writes
nothing.

Each card has **Edit in builder**, which opens the shared report builder for
that card and returns the edited card to the draft. The server re-checks the
edited card before acceptance, so a fixed card can clear a finding and the
edited spec is what Accept saves. After acceptance, edit a card in the ordinary
**Reports** builder. The dashboard draft creates saved-report cards only;
built-in widgets and plugin widgets on the dashboard are not generated or
deleted.

## Talk instead of typing

The report and dashboard composers accept on-device speech. Choose **Talk**,
speak, then choose **Stop and review**. Final words append to the text box and
can be edited before you generate the draft. Pause stops listening and Resume
continues. Cancel discards that voice pass and keeps the text that was already
there.

Voice runs only when the browser exposes on-device speech recognition with
`processLocally`. Marula does not fall back to a remote recognizer. The browser
turns speech into text and discards the audio; Marula does not record, store or
upload audio, and the authoring endpoint receives text only.

When the browser cannot transcribe on this device, the composer says so and
asks you to type. Permission denial, a missing microphone and a missing
on-device language pack each have their own message. Allow microphone access
for the site in browser settings, or type instead.

## AI gates and refusals

Described reports and dashboards use the shared AI admission path. The org
master switch, the surface grant for the signed-in person, the model catalogue,
the credential and the usage cap apply exactly as they do to other AI help.
There is no separate report AI switch.

A refusal before the model runs appears as a typed notice with its remedy.
Common causes are AI switched off for the org, no grant for the user, no model
credential, a cap reached or a model that is not on the allowlist. No draft and
no save exists for a refused request.

## What the checks mean

The **What was checked** list names the boundaries and data rules the draft
passed. **Repaired before this draft was offered** shows findings the model
fixed within the bounded repair rounds. **What the data could not fill** lists
what still fails; those findings are attached to their card and keep Accept
off. A draft whose data check did not run says **Not checked** and is never
shown as ready.

## Related

- [Manage dashboards and report schedules](admin-dashboards-reports.md)
- [Analytics metric definitions](../reference/analytics-metrics.md)
- [Build a workflow with AI](admin-workflow-ai-authoring.md) shares the same
  proposal and review pattern.
