---
description: "Describe a report or a whole dashboard in typed words or on-device speech, review the checked draft, then save it."
---

# How to describe a report or dashboard

> **Audience:** admin

Use **Describe** when you know the question you want answered but not the fields or chart settings. Marula drafts a report or a multi-card dashboard from your description, checks it against the same report registry and real data path the builders use, and hands it back as a proposal. Nothing is stored until you accept it.

## Before you start

- You need an AI surface grant for `general_chat`, a usable model credential, and the reporting permissions the save route needs (reporting view and create). If the organization has switched AI off, or the surface or model is unavailable, the panel states the reason and the remedy instead of showing an empty draft.
- Every report or dashboard card reads one of the reporting views. Financial views require `invoicing:view` and `financial:read`. Client lifecycle and cohort views require `clients:view`. Authoring checks every card's view before it returns the draft, so a card you cannot read is refused rather than shown.

## 1. Pick the surface

- **One report or card:** open **Reports** (`/reports`) and choose **Describe a report**, or open `/reports/author`. `/reports` keeps its normal builder and saved-report list.
- **A whole dashboard:** open **Dashboards** (`/dashboards`) and choose **Describe a dashboard**. The existing **Describe a card** entry is still there for a single card.

On `/reports/author`, the side pane counts the views, shapes, card rules and prompt characters the model was given, and lists the views it looked up columns for. Column lists are never inlined into the prompt; the model fetches only the columns it needs.

## 2. Type or speak the description

Write it the way you would say it: the data it reads, what it groups by, what it counts or sums, how far back it looks, and the chart style. For a dashboard, name the cards you want and the order or sizes that matter.

You can also click **Talk** to dictate. Speech recognition runs in the browser on the device (`processLocally`) and is never uploaded:

- Spoken words appear in the same editable box as typed text, including live interim words. You can edit the box while listening. The edited text becomes the new starting point.
- **Pause** stops listening without losing the words you have, and **Resume** continues from the text already in the box. **Stop** finishes and keeps the words, waiting for the recognizer to settle its last ones before handing them over. **Cancel**, shown while listening, stops and drops the words from that listening stretch; text already in the box, including edits you made, stays.
- If microphone access is blocked, the browser has no on-device speech pack for your language, or speech recognition cannot start, the control says which and returns you to typing. A browser without on-device recognition shows an unavailable control with the reason — it never opens a remote microphone path.
- Microphone audio is never recorded to a file, uploaded, or sent to a server. Closing the panel stops the recognizer and releases the microphone.
- Drafts accept at most 8,000 characters. If your text grows past that, the counter warns you and **Generate a draft** stays off rather than silently truncating it.

**Generate a draft** stays off while the recognizer is listening; finish with **Stop** or **Pause** first. Review and edit the transcript, then click **Generate a draft**.

## 3. Review the draft before saving

A draft is never stored. The server parses the answer, validates every spec and card through the same boundary the save and run routes call, and, when a data path is available, runs the card through the real report query. If a card cannot be drawn (for example a chart whose filters resolve to no rows), it gets up to two repair rounds with the exact failure named. What a repair fixed is listed separately from what still fails.

For a draft to be **Ready to accept**, it must have a draft, no issues, a data check that actually ran, no surviving findings, and no transport error. An unchecked draft says **Not checked** and is never ready. **Accept and save** stays off until the draft has a clean data check and no remaining registry issues. Acceptance then checks names and sizes before any write.

- **Single report:** the draft row shows the spec, card facts, plain-English read-back, structural diff, and any findings. Use **Edit in the builder** to open the spec at `/reports?spec=...`.
- **Dashboard:** the review shows the dashboard read-back, a layout preview in the proposed order (placeholders only — no report queries run in the preview), and one section per card in arrangement order with its own name, read-back, structural diff, registry issues and data findings. Each card has an **Edit in report builder** link that opens that card in the existing builder in a new tab.
- The model may propose up to eight cards, each with a span and height. Order, span and height are the only placement fields kept. Row and column coordinates are ignored because the dashboard grid flows automatically. Cards left out of the proposed arrangement are appended in declaration order, and a slot size overrides the card's stored size.

## 4. Accept, retry and reject

### Saving a single report

**Accept and save** creates a private definition through the existing report-definitions route. For an edit it updates the definition you opened. The typed name is trimmed and capped at 200 characters.

### Saving a dashboard

Dashboard acceptance uses the existing routes, one card at a time:

1. **Preflight.** Every card must have a clean data check, a unique name (200 characters maximum), a size the catalogue lists, and the arrangement must place each card once. In **Add to my dashboard** mode the new cards must fit the 16-widget dashboard limit. **Replace my dashboard** always fits. An unreadable saved arrangement does not block the reports: they are saved but not placed. If your saved reports cannot be read, nothing is written.
2. **Create the cards.** Each card becomes a private report definition, in the order shown. Each create uses a stable retry key, so retrying a failure never duplicates a card that was already created.
3. **Place the cards once.** Only after every definition exists does Marula write your dashboard arrangement. **Add to my dashboard** keeps your current cards and appends the new ones in order. **Replace my dashboard** puts exactly the proposed arrangement on the grid while leaving your saved reports intact.

If a card fails, the draft stops before touching your dashboard arrangement and lists the cards already saved, the card that failed, and the cards it did not attempt. A network failure or a server error with no confirmed answer keeps the same request key and locks that card's name for the retry, so a card that was already saved is not duplicated. Retrying resumes from the failed card. If the server says the name is already used, rename that card in its section and retry; only that card's key resets. If all reports were saved but the dashboard write failed, **Retry placement** writes only the arrangement and does not create the reports again.

If you reject or dismiss a draft before any save request, nothing is stored. After a partial save, discarding names the reports already created. If a save failed without an answer, it also says that a report with that name may exist so you can check the saved reports list before trying again.

## 5. After you accept

- Reports saved as new private definitions appear in **Reports → Saved reports**, where you can run, edit, schedule or delete them like any other definition.
- A dashboard you updated reloads with its new cards. Each placed card reads its report definition, so later edits to the definition show up on the dashboard.
- Authoring writes an audit entry with the target, card count and verification classes, and records token usage under the existing AI usage ledger and surface caps.

## What you learned

- **Describe** turns a typed or on-device spoken description into a validated report or multi-card dashboard draft. Nothing is saved until you accept it.
- The server checks every card against the real registry and data path, names per-card failures, and never marks an unchecked draft as ready.
- Accepting writes through the existing report-definition and dashboard-settings routes, with honest partial-failure reporting and a retry that does not duplicate saved reports.
