---
description: "Describe a workflow in plain language, review the AI draft and understand AI-assisted authoring versus AI runtime steps."
---

# How to build a workflow with AI

> **Audience:** admin — this guide is for workspace administrators who author and run workflows.

**Build with AI** is the primary creation path in the Workflow Studio. You describe what should happen in plain language, Marula drafts a validated workflow document, and you review it on the canvas before saving. AI never saves, enables, sends or runs the workflow for you.

## Who can use it

AI authoring uses the organisation's existing AI admission settings: the AI master switch, a configured model, and a grant on the chat/completion surface with tool calling. An administrator configures these under **Settings → AI**. If AI is unavailable or refused, the panel explains why and links to Settings → AI. Templates and the manual canvas remain fully available.

## Describe a workflow

1. Open a workflow on the canvas and press **Build with AI**.
2. Optionally choose **Refine the workflow currently on the canvas** to edit the existing document instead of starting fresh.
3. Type the description, choose an example prompt, or press **Talk** to dictate it. Voice input runs on your device, turns speech into text, then discards the audio; you can also upload a text note. Mention the subject, trigger, people or channels, message content and whether AI should make a runtime decision.
4. Press **Generate draft**.

The authoring agent uses workflow-specific tools and skill guidance: the template catalogue, node help, org capability status, data-template previews, workflow examples and the engine validator. It prefers a shipped template when one fits and checks the draft before returning it.

## Review the draft

The review panel shows:

- the draft name and trigger event
- an explanation and any assumptions
- the people and channels the draft uses
- setup requirements with available or needs-setup status
- validation issues and a structural change summary.

When the draft validates, press **Use draft on canvas** to load it into the visual editor, then inspect and edit every step. **Discard** leaves the workflow unchanged. If the draft has validation issues, refine the description and generate again. The draft is not saved until you press **Save**.

## AI-assisted authoring versus AI-augmented runtime steps

These are different things:

- **AI-assisted authoring** helps you create the workflow document. It does not run as part of the workflow.
- **AI-augmented runtime steps** such as `decision.ask` or `ai.completion` run inside the workflow when it executes. They cost money, need the relevant AI surface and grant, are marked as AI steps in the canvas and run ledger, and should have a deterministic fallback or a human review step where the output drives an action.

A deterministic template works with AI off. An AI-assisted template explicitly names its AI steps, requirements and fallback.

## Agent skills and tools

The same product-owned workflow authoring skills and read-only tools are available to connected agents through MCP prompts and resources and the API skill endpoint. They are shipped with the release and versioned against the node and template catalogue; they are separate from organisation-uploaded Agent Skills data.

## Related pages

- [Workflow Studio canvas](admin-workflow-studio.md)
- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Run and schedule workflows](admin-workflows.md)
