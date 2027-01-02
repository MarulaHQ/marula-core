---
description: "Use, customise, fork and update shipped workflow templates and default workflows."
---

# How to use workflow templates and default workflows

> **Audience:** admin — this guide is for workspace administrators who author and run workflows.

Templates are versioned workflow examples shipped with Marula. Templates marked **Default** install into an organisation as editable workflows. All templates carry a subject kind, trigger, deterministic or AI-assisted mode, required setup and plain-language steps.

## Browse and use a template

1. Open **Automations → Templates & examples**.
2. Search by name, category, step or tag. Filter by category or by **Deterministic** / **AI-assisted** mode.
3. Press **Preview** to read the steps and inspect the example workflow document.
4. Press **Use template** or **Customize**. Marula creates an editable workflow draft and opens it on the canvas. Nothing is enabled automatically.

A deterministic template works with AI switched off. An AI-assisted template names the AI steps and surfaces it needs and, where available, the deterministic fallback template. Seeded default workflows with side effects install paused. A workflow created from the gallery starts as a draft.

## Edit, fork and archive

A workflow created from a template is an ordinary organisation workflow. You can edit its steps, rename it and change its owner. Template lineage keeps its key and version so updates can be offered.

**Fork** creates an independent copy and records the original as its fork origin. A fork does not receive template updates. **Archive** disables the workflow while keeping its document and history. **Restore** brings the archived copy back paused. Recreating from the template is an explicit action, not an automatic duplicate.

## Setup before activation

Side-effecting defaults install paused. The setup banner names what is missing, such as the email transport, an SMS provider, the client portal or an AI decision/completion surface. Configure the named capability, then choose **Confirm setup & enable**. A gallery workflow with required setup also shows the banner. One without it stays a draft until you configure its steps and press **Enable**.

If the workflow owner lacks the authority its steps need, the workflow shows **Blocked** with the reason. Transfer ownership to an eligible person or adjust the role, then enable it. A fresh organisation never sends external email or makes privileged changes just because a default workflow was installed.

## Apply a template update

When an upgrade ships a newer version of a template you already use, the workflow shows **Update available**.

1. Open **Review update** to see the installed and latest versions and the structural difference.
2. **Apply update** merges the shipped changes into your copy as a new revision and records the new baseline version. Steps you did not touch take the template change. Your edits, added steps and removals stay. If both changed the same step, your copy wins and the conflict is written to the audit event.
3. **Reset to default** replaces your copy with the shipped document as an explicit reset action.
4. **Keep mine** dismisses that version until a newer one is shipped.

All three choices are audited. Nothing is overwritten until you choose Apply or Reset, and a forked copy stays independent.

## Related pages

- [Run a new-hire onboarding workflow](admin-workflow-new-hire-onboarding.md)
- [Ticket lifecycle default workflows](admin-workflow-ticket-lifecycle.md)
- [CSAT surveys](admin-csat-surveys.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
- [People and data in workflows](admin-workflow-people-data.md)
- [Build with AI](admin-workflow-ai-authoring.md)
