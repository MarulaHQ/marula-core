---
description: "Each how-to guide gives you a direct checklist for one specific job in Marula. If you are brand new and want a guided walkthrough from start to finish…"
---

# Admin how-to guides

Each how-to guide gives you a direct checklist for one specific job in Marula. If you are brand new and want a guided walkthrough from start to finish, begin with [Tutorials](../tutorials/index.md). If you want the reasoning behind a product rule, read [Explanation](../explanation/index.md). For field-level schemas and endpoints, see [Reference](../reference/index.md).

Every guide lists its target **Audience** (`admin`, `staff`, or `both`) right under the title so you know whether it requires administrator settings access or is part of everyday service desk work.

Not sure which guide you need? [Start here](../start/index.md) routes by role, and [Troubleshooting](../troubleshooting.md) starts from a symptom when something is broken rather than unconfigured.

## Daily guides for technicians and service desk staff

- [Work a ticket](staff-work-a-ticket.md) — Open a ticket from your morning queue, run the timer, post internal or customer-visible notes, and send your hours to approvals.
- [Work a project](staff-work-a-project.md) — Build a plan from phases and tasks, put the work in the order it runs, move bars on the timeline through the preview, and capture a baseline you can measure change against.
- [Find a runbook, a credential and a client's records](staff-knowledge-base.md) — Start at the client hub, search every documentation store at once, read the infrastructure records, and reveal a credential without leaving a trail.
- [Dispatch from the board](staff-dispatch.md) — See technician capacity across the day, drag unassigned tickets onto open calendar slots, and resolve scheduling conflicts.
- [Plan the week ahead](staff-dispatch-planning.md) — Read the seven-day horizon: demand by priority against roster hours, capacity per technician, skill gaps, and project load already committed.
- [Log travel and reconcile mileage](staff-dispatch-travel.md) — Record trips against tickets, check the 14-day reconciliation, merge duplicate trips, and turn drafts into time entries and expenses.
- [Set up meeting types and scheduling groups](staff-dispatch-scheduling.md) — Create the bookable templates and availability pools behind ticket scheduling links, including duration, buffer, window and auto-email.
- [Run a service day from the phone](technician-service-day.md) — Accept scheduled site visits, clock in and out on tickets, log mileage between stops, and work offline when you lose signal in a server room.
- [Work a day pack](staff-day-pack.md) — Review the tools and parts you need for today's scheduled stops before your van leaves the lot.
- [Check out tools and use parts on site](technician-tools-and-parts.md) — Check out tool kits, record parts used on a ticket from your phone, and return equipment when the job wraps up.
- [Move stock and check out tools in the field](technician-field-ops.md) — Scan barcodes and QR tags with your phone camera, transfer parts between your van and the stockroom, and confirm incoming shipments.
- [Use the Marula mobile app](technician-mobile-app.md) — Install the iOS or Android build, sign in with Face ID or Touch ID, and see how offline changes sync back to the office.
- [Run stock and use parts](staff-stock-and-parts.md) — Receive inventory, consume or ship parts directly from a ticket, transfer stock between locations, and set low-stock reorder alerts.
- [Check tools out, and run client loans](staff-tools-and-loans.md) — Track who has which serialized tool right now, check kits back in, and manage hardware loaned or leased to clients.
- [Scan barcodes and QR codes](staff-scanning.md) — Use a USB barcode scanner or keyboard on tickets, purchase orders, and stock screens without losing focus in your open form.
- [Log billable time with categories](staff-time-categories.md) — Pick the right work category when logging hours and record a required reason whenever work is marked non-billable.
- [Use reply snippets](admin-reply-snippets.md) — Insert canned responses into ticket replies with customer and ticket details filled in automatically.
- [Sign your own email](staff-email-signature.md) — Set up your personal greeting and email signature for ticket replies.
- [Use multiple windows](staff-multi-window.md) — Pop the dispatch board, stock lookup, or active tickets into separate windows across multiple monitors.
- [Use the keyboard shortcuts](staff-keyboard-shortcuts.md) — Hold `Alt` to see available shortcuts on any screen, press `?` for the full cheat sheet, or turn shortcuts off.
- [Use Marula with a keyboard, a screen reader, and themes](staff-accessibility.md) — Switch between light and dark or high-contrast themes, and navigate with a screen reader or keyboard alone.
- [Get help inside Marula](get-help.md) — Open the contextual `?` help drawer on any page and manage interactive feature tours.

## Guides for client portal users

- [Portal client-side tasks](client-portal-tasks.md) — Sign in to the client portal to follow requests and projects, answer a change order, read invoices and quotes, search help, open shared documentation, and book an appointment.
- [Approve or decline a quote](client-quote-approval.md) — Review line items and expiration dates on a sent quote and record your approval or decline reason.

## Billing and purchasing guides (office managers and bookkeepers)

- [Price a service contract](admin-contract-types.md) — Set up recurring retainers, time-and-materials rate cards, prepaid hour blocks, not-to-exceed caps, minimums, annual escalators, change orders, and service credits.
- [Draft a quote or contract from your notes](draft-a-quote-or-contract.md) — Describe the agreement in typed notes, speech or an upload, check the reading and its assumptions, then edit the draft in the ordinary builder before saving.
- [Bill project work](project-billing.md) — Link a project to a client contract, track phase budget burn, release completed milestones into invoice runs, and log project hours without creating a dummy ticket.
- [Verify a billing period](admin-billing-verification.md) — Review every logged hour in a billing window, categorize or write down entries with a recorded reason, and sign off before issuing invoices.
- [Buy: vendors, purchase orders, receiving, bills](admin-purchasing.md) — Create vendor records, issue purchase orders, scan arriving goods into stock, and post vendor bills against project budgets.
- [Install an entitlement file](admin-entitlements.md) — Verify a provider's signed entitlement, read back the revision Marula holds, and understand each refusal.
- [Record FX rates & read reconciliation](admin-fx-rates.md) — Add exchange rates to the append-only rate book and review multi-currency totals by line type.
- [Hand your accountant a period](admin-accounting-package.md) — One period of money rows, each mapped to an account and traceable to its Marula record.
- [Export approved time to payroll](admin-payroll-exports.md) — Connect a payroll provider, map workers and pay codes, preview the approved-time period, and generate, submit or download an export run with held and failed states explained.
- [Export approved time to Gusto](admin-gusto-payroll-export.md) — Connect the bundled Gusto provider, map workers and pay codes, and download a Smart Import hours CSV for approved time.

## Workspace setup and administration guides (admins and service desk leads)

- [Bootstrap your first organization](admin-org-bootstrap.md) — Create your organization on the sign-in screen and set your workspace name, ticket prefix, default timezone, and base currency.
- [Manage users and invites](admin-users-invites.md) — Invite teammates by email, set up two-factor authentication (TOTP and passkeys), and configure notification quiet hours.
- [Understand role permissions](admin-roles-and-permissions.md) — Read what each built-in role grants, which special grants sit beside the module matrix, and how to fork a preset into a custom role.
- [Connect an IdP (SSO)](admin-sso.md) — Connect Google Workspace, Microsoft Entra ID, Okta, Keycloak, or any standard OIDC identity provider.
- [Set up the portal](admin-portal-setup.md) — Choose which ticket boards each client can see and create portal accounts for their contacts.
- [Set workflow categories](admin-workflow-categories.md) — Customize board columns and ticket categories while keeping SLA timers and billing tied to stable underlying stages.
- [Configure SLA calendars & escalation ladders](admin-sla-calendars.md) — Define business hours and holidays alongside priority escalation rules.
- [Author automation rules](admin-automation-rules.md) — Create event-driven rules, test them with a dry run against sample tickets, and route incoming alerts.
- [Run and schedule workflows](admin-workflows.md) — Start workflows on demand or on a schedule, assign human tasks, preview changes and separate deterministic work from AI-augmented steps.
- [Use the Workflow Studio canvas](admin-workflow-studio.md) — Build on the drag-and-drop canvas, use template nodes, advanced view, test runs and lifecycle safety controls.
- [Use workflow templates and default workflows](admin-workflow-templates.md) — Browse templates, create drafts, fork, archive, confirm setup and apply template updates.
- [Configure ticket lifecycle default workflows](admin-workflow-ticket-lifecycle.md) — Set up the seeded confirmation, arrival triage, status and board follow-up, CSAT and post-close workflows.
- [Use people, channels and data templates](admin-workflow-people-data.md) — Choose people and channels, compose data-templated messages and preview output without sending.
- [Build a workflow with AI](admin-workflow-ai-authoring.md) — Describe a workflow in plain language, review the draft and understand AI-assisted authoring.
- [Complete workflow tasks and read runs](admin-workflow-tasks-runs.md) — Complete tasks with evidence, inspect the run ledger and start manual workflows from records.
- [Use the new-client onboarding workflow](admin-workflow-new-client-onboarding.md) — Start onboarding for an existing client or a new one, track checklist steps and handover, and see honest email delivery state.
- [Use the new-device onboarding workflow](admin-workflow-new-device-onboarding.md) — Register a client device or link an existing asset, record honest monitoring, labelling and access evidence, and materialise follow-up tasks.
- [Run a new-hire onboarding workflow](admin-workflow-new-hire-onboarding.md) — Invite a new staff member inactive, track identity-provider, licence, equipment and training steps, and finish with a manager review.
- [Use the offboarding workflow](admin-workflow-offboarding.md) — Run staff and client-contact offboarding with access revocation, custody and open-work handover.
- [Use the ticket triage and routing workflow](admin-workflow-ticket-triage.md) — Classify, prioritise, route and record a real first response for a new or existing ticket.
- [Run major-incident communications](admin-workflow-major-incident-comms.md) — Keep internal, in-house and client-visible updates separate through an incident, with logged email delivery and a review task.
- [Use the backup verification workflow](admin-workflow-backup-verification.md) — Schedule per-client verification, capture typed results and follow up failures and missed checks.
- [Use the patch-window preparation workflow](admin-workflow-patch-window-prep.md) — Schedule patch-window prep per client, confirm conflicts, notify contacts, line up work and record the outcome.
- [Configure email](admin-email.md) — Route inbound support emails to boards, set up SPF/DKIM/DMARC records, configure Postmark or SMTP sending, and manage organization-wide signature policies.
- [Edit the emails Marula sends](admin-email-templates.md) — Change the outbound invitation and confirmation messages, and the reset mail, insert the right placeholders, and preview with sample values without sending.
- [Write knowledge and keep client records current](admin-knowledge-base.md) — Publish an article through the three-condition portal gate, manage categories and secret grants, and keep the client's infrastructure records feeding the expiry rollup.
- [Connect a tool your team already uses](admin-connectors.md) — Install a connector, create a scoped connection, add destinations, prove health, and narrow who may use it.
- [Recover work that gave up](operator-dead-work.md) — Read the jobs, email, webhook deliveries and stream events a ledger abandoned, then redrive or cancel one row with the consequence in front of you.
- [Check that records and stored files still agree](operator-object-integrity.md) — Read the object-integrity pass's orphans and missing bytes, and verify a restore without asking for a repair button.
- [Set up CSAT surveys on resolution](admin-csat-surveys.md) — Send one-click customer satisfaction surveys when tickets close, respecting quiet hours and minimum intervals between surveys.
- [Set up labels and label templates](admin-labels.md) — Design QR and Code128 barcode labels for Zebra and DYMO printers.
- [Set up toolboxes and dispatch defaults](admin-toolboxes.md) — Group serialized tools into physical kits and auto-recommend parts on the day pack by ticket type or board.
- [Turn on travel time & mileage reconciliation](admin-routing-travel.md) — Configure drive-time estimates or live routing providers, set technician morning start points, and reimburse logged mileage.
- [Manage dashboards & report schedules](admin-dashboards-reports.md) — Build custom reports and dashboard widgets over the read model and schedule recurring email digests.
- [Describe reports and dashboards](describe-reports-and-dashboards.md) — Describe a report or a whole dashboard by typing or talking, review the card checks and findings, then accept the saved reports into the dashboard.
- [Read the business analytics reports](analytics-reports.md) — Compare utilisation trends and MRR variance, review profitability and churn cohorts, read the warnings and drill down while keeping the financial and client gates.
- [Connect a BI tool to analytics datasets](admin-bi-export.md) — Mint a read-only BI key, pull JSON, CSV or NDJSON dataset pages, rotate or revoke the key, and read the audit trail.
- [Run a dry-run import](admin-imports.md) — Preview CSV or JSON imports before writing a single row and save column mappings for repeat runs.
- [Customize without code](customize.md) — Add typed custom fields, reshape boards, and keep your changes safe across version upgrades.
- [Export your organization's data](export-data.md) — Build a versioned JSON bundle of the org's records, download it through a signed link, and track past bundles.

- [Configure tax profiles, codes and releases](admin-tax-configuration.md) — Set up the legal profile, registrations and nexus, tax codes, versioned releases, party tax profiles, exemption certificates and preview calculations.

## AI, plugins, API, and self-hosting guides (admins and developers)

- [Manage AI access](admin-ai-access.md) — Control the master AI switch, grant specific AI helpers to individual roles, and set usage caps.
- [Ask the assistant about the screen you are on](ask-the-assistant.md) — Use the palette's Ask mode, read the sources behind an answer, and understand why a proposed change waits for approval.
- [Bring up AI with your own API keys](admin-ai-bringup.md) — Make the six AI settings decisions in the order that makes the first live call work, with the refusal naming the step you skipped when you get the order wrong.
- [Run transcription and embeddings on your own hardware](admin-local-ai-models.md) — Run Whisper voice transcription and 768-dimension vector search locally with Ollama so no data leaves your network.
- [Change the embedding model](operator-embedding-model.md) — Pick a tier or a named model, read the capacity refusal, and watch the resumable re-index that follows a switch.
- [Choose the retrieval mode](operator-retrieval-mode.md) — Run the exact scan, pgvector's iterative HNSW walk, or VectorChord's prefiltered index, and read the refusal when the database cannot run your choice.
- [Configure the plugin consent flow](admin-plugin-consent.md) — Install digest-verified plugins and review capability permissions before enabling them.
- [Extend Marula with plugin surfaces](admin-plugin-surfaces.md) — Register declarative dashboard widgets, automation triggers, read nodes, action steps, and custom field validators.
- [Write and build a plugin](write-a-plugin.md) — Take a handler from an empty crate to a bundle an admin can install: the module contract, the manifest, the build step, the signing statement, and the audit row that tells you what happened.
- [Manage API keys](admin-api-keys.md) — Create narrowly scoped bearer tokens for external scripts and rotate keys without downtime.
- [Call the API](call-the-api.md) — Authenticate, read paged collections, handle optimistic write envelopes, and use `@marula-core/sdk`.
- [Report against the read model](read-model.md) — Connect your BI tool or SQL client to the stable `ops.v1_*` reporting views.
- [Watch your self-hosted services](admin-self-host-services.md) — Check container health probes, inspect ClamAV email quarantines, and link out to Grafana or Uptime Kuma.
- [Run the local demo stack](local-demo-stack.md) — Boot a seeded demo on your own machine with one command, including the BYOK checklist and the desktop alternative that needs no Docker.
- [Which installer do I want?](choose-your-installer.md) — Match the artifact to the goal: a server install, the desktop client, or Marula running on one machine with no server.
- [Install on a server from the terminal](install-on-a-server.md) — Read the plan, pick a shape the machine can carry, apply it, and check the result with the doctor.
- [Install from source](install-from-source.md) — Take a fresh clone to a running stack, run the web app with hot reload, and find the checks a pull request has to pass.
- [Install with the app](install-with-the-app.md) — Walk the five screens, from measuring the machine to the review that runs the plan, then manage the install from its lifecycle screen.
- [Install the desktop app](install-the-desktop-app.md) — Put Marula in a window on macOS, Linux, or Windows: the download, the first-run choice, and the uninstall.
- [Repair an install](repair-an-install.md) — Restore generated files, start stopped services, handle drift and a missing env file, and check the result with the doctor.
- [Change values in an install](reconfigure-an-install.md) — Review the engine's diff, read each change's effect, move shapes, and keep secrets masked before applying.
- [Remove an install](remove-an-install.md) — Keep the data for a reinstall, or purge volumes, files and backups after a typed confirmation and a backup.
- [Verify a release before you install it](verify-a-release.md) — Check the signed checksum list, the archive, the extracted tree, and the image digests, in that order.
- [Upgrade to the latest release](upgrade.md) — Run `marula upgrade --check`, back up PostgreSQL, and upgrade safely within the N-2 support window.
- [Keep the transport TLS certificates healthy](tls-lifecycle.md) — Check expiry and SAN drift, renew on a schedule, rotate with rollback, roll over the root with dual trust, and back up or restore the CA.
- [Revoke or replace a transport TLS certificate](tls-revocation.md) — Replace a leaked leaf, roll over the root with a dual-trust cutover, and run a rotation drill that checks the metrics and the audit trail.
- [Turn on internal TLS for the Helm chart](helm-tls.md) — Name the certificate Secret, read what the chart renders for the in-chart data plane and app pods, and roll workloads when the material renews.
- [Rotate the at-rest secret key](operator-secret-key-rotation.md) — Keep the old key for reads, migrate stored ciphertexts with `marula data rewrap-secrets`, move API-key clients to replacement keys, and remove the old key once both are done.
- Also see the full [Reference section](../reference/index.md) for self-hosting runbooks and schema catalogs.
