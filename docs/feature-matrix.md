# Feature matrix

What Marula Core does today, what is built and waiting for a release, and what
is planned. Every row is checked against the code, not against a plan.

**Status**

- **Shipped** means the capability is in a tagged `0.3.x` release.
- **Built** means it is implemented and tested in this repository and is not yet
  in a tagged release.
- **Later** means it is on the roadmap and not built.

**Surfaces:** Web, Native, Desktop, Portal, API, CLI.

Last checked against `main` on 2027-01-01. The API column counts the documented
surface: 865 paths in 133 groups, pinned in `fixtures/openapi/v1/openapi.json`.

## 1. Service desk

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Ticket workbench | Notes, timer, conversation, documents and the agent panel in one view | Web | Shipped | `apps/web/app/tickets/[id]` |
| Ticket list | Filters, saved views, pins and an accurate total count | Web, API | Shipped | `apps/web/app/tickets` |
| Boards | Statuses, transitions, groups, favourites, navigation order | Web, API | Shipped | `crates/core-api/src/routes/boards.rs` |
| Board access | Per-board membership, role checks and client workflow overrides | Web, API | Shipped | `crates/core-api/src/routes/board_access.rs`, `crates/core-api/src/routes/workflow_overrides.rs` |
| Custom fields | Field definitions per board with validated values | Web, API | Shipped | `crates/core-api/src/routes/custom_fields.rs` |
| Checklists | Per-ticket checklists and board-level templates | Web, API | Shipped | `crates/core-api/src/routes/checklists.rs` |
| Taxonomy and tags | Categories, types, retire and reparent, cross-board move | Web, API | Shipped | `crates/core-api/src/routes/taxonomy.rs`, `crates/core-api/src/routes/tags.rs` |
| Ticket relationships | Links, merge and a rollup of merged work | API | Shipped | `crates/core-api/src/routes/ticket_links.rs` |
| Conversation | Internal notes, client replies and email on the same record | Web, API | Shipped | `crates/core-api/src/routes/ticket_emails.rs` |
| Notes and tasks | One notes-led model, with tasks derived from it | Web | Shipped | `docs/notes-tasks-workbar.md` |
| Presence | Who is viewing or editing, with a short lease | Web, API | Shipped | `crates/core-api/src/routes/presence.rs` |
| Undo | Server-held undo stack and revert per record and per field | Web, API | Shipped | `crates/core-api/src/routes/undo.rs` |
| Instant writes | Idempotent autosave, typed conflicts, snapshot reads, delta reads | Web, API | Shipped | `docs/instant-first.md`, `crates/core-api/src/instant.rs` |
| Attachments | Upload, download, scan gate, quarantine, transcription | Web, API | Shipped | `crates/core-api/src/routes/attachments.rs`, `crates/core-api/src/scan_gate.rs` |
| Similar tickets | Semantic neighbours on the open ticket | Web, API | Shipped | `crates/core-api/src/routes/similar_tickets.rs` |
| SLA | Policies, business-hour calendars, ladders, live verdicts | Web, API | Shipped | `crates/core-api/src/routes/sla_admin.rs` |
| Missing time | Gap detection per person and day, audited by the worker | Web, API | Shipped | `crates/core-api/src/routes/time.rs` |
| Approvals | Queues for time and record changes | Web, API | Shipped | `apps/web/app/approvals` |
| Dispatch | Queue, technician lanes, capacity, planning, scheduling and travel | Web | Shipped | `apps/web/app/dispatch` |
| Dispatch connector | Scheduling and status exchange with an outside dispatch tool | API | Shipped | `crates/core-api/src/routes/dispatch_connector.rs` |
| Today and day pack | Stops grouped into trips, a consolidated grab list, availability | Web | Shipped | `apps/web/app/today`, `crates/core-api/src/routes/day_pack.rs` |
| Alerts | Sources, signed ingest, acknowledge, resolve | Web, API | Shipped | `crates/core-api/src/routes/alerts.rs` |
| Multi-window | Dockable panes with persisted layout and size limits | Web | Shipped | `packages/layout` |
| Keyboard | One command registry, an overlay and a cheat sheet | Web | Shipped | `apps/web/app/settings/shortcuts` |
| In-product help | Contextual help from a route map, plus guided tours | Web | Shipped | `docs/site/help-manifest.json` |
| Onboarding | Org wizard, per-user orientation, each step skippable | Web, API | Shipped | `crates/core-api/src/routes/onboarding.rs` |
| Search | Full-text and vector search with pins | Web, API | Shipped | `crates/core-api/src/routes/search.rs` |
| Classic ticket | The single-column ticket view remains available | Web | Shipped | `apps/web/app/tickets/classic` |
| Accessibility | Keyboard paths, focus handling and an axe baseline in CI | Web | Shipped | `e2e/flows/axe-audit.spec.ts` |

## 2. Time

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Timer | One server-owned timer per person, pause, resume across tickets | Web, Native, API | Shipped | `crates/core-api/src/routes/timers.rs` |
| Time entries | Recorded from the timer or by hand, with fix and reopen | Web, Native, API | Shipped | `crates/core-api/src/routes/time.rs` |
| Categories | Time categories, capture defaults and work-type mapping | Web, API | Shipped | `crates/core-api/src/routes/time_categories.rs` |
| Approvals | Submit and decide queues for recorded time | Web, API | Shipped | `crates/core-api/src/routes/time.rs` |
| Billing suggestions | A suggested billing action per entry and per ticket | Web, API | Shipped | `crates/core-api/src/routes/time.rs` |
| Expenses and costs | Ticket cost lines, expenses, invoice candidates | Web, API | Shipped | `crates/core-api/src/routes/costs.rs` |
| Settings | Rounding and time policy per organisation | Web, API | Shipped | `crates/core-api/src/routes/time.rs` |

## 3. Billing and money

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Invoices | Draft, issue with a locked FX snapshot, send, render, void, chase | Web, API | Shipped | `crates/core-api/src/routes/invoices.rs` |
| Invoice runs | Batch billing from approved time | Web, API | Shipped | `crates/core-api/src/routes/billing.rs` |
| Billing preview | What a period would bill before it is issued | Web, API | Shipped | `crates/core-api/src/routes/billing.rs` |
| Verification | Review queue, per-entry action and a sign-off | Web, API | Shipped | `crates/core-api/src/routes/verification.rs` |
| Credit notes | Inherit the original invoice's FX snapshot, apply, refund and void | Web, API | Shipped | `crates/core-api/src/routes/credit_notes.rs` |
| Contracts | Types, billing preview, change orders and SLA credits | Web, API | Shipped | `crates/core-api/src/routes/billing.rs` |
| FX | Versioned ISO 4217 table, append-only rate book, resolution, reconciliation | Web, API | Shipped | `crates/core-api/src/routes/fx.rs` |
| Tax foundation | Legal profiles, registrations and nexus, client/vendor tax profiles, exemption certificates, tax codes, versioned effective-dated releases and a deterministic offline calculation engine with preview | Web, API | Built | `crates/core-api/src/routes/tax.rs`, `crates/core-domain/src/tax/` |
| Payments | A payment provider seam, a Stripe adapter and typed declines | Web, API | Shipped | `crates/core-api/src/routes/billing_provider.rs` |
| Accountant package | One period of money rows with their references, mapped to accounts, as JSON or CSV; holds when a class has no account | API | Shipped | `crates/core-api/src/routes/accounting_export.rs` |
| Project billing | Phase and milestone releases with cost rollup | Web, API | Shipped | `crates/core-api/src/routes/projects.rs` |

## 4. Sales

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Catalog | Items, pricing, archive | Web, API | Shipped | `crates/core-api/src/routes/catalog.rs` |
| Pricing feeds | Distributor batches applied with reconciliation | API | Shipped | `crates/core-api/src/routes/catalog.rs` |
| Pipeline | Deals, stages, stage moves | Web, API | Shipped | `crates/core-api/src/routes/pipeline.rs` |
| Quotes | Lines, send, accept or decline, convert to invoice | Web, API | Shipped | `crates/core-api/src/routes/quotes.rs` |
| Client approval | A client accepts or declines in the portal | Portal | Shipped | `apps/web/app/portal/quotes` |

## 5. Clients and field supply

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Clients and contacts | Records, detail view and portal provisioning | Web, API | Shipped | `crates/core-api/src/routes/clients.rs` |
| Config items | Devices, interfaces, field precedence and observed values | Web, API | Shipped | `crates/core-api/src/routes/config_items.rs` |
| Configuration identity | Merge candidates, batch decisions, split, a workbench | Web, API | Shipped | `crates/core-api/src/routes/config_items.rs`, `apps/web/app/inventory/workbench` |
| Entity dedupe | Client and contact matching across feeds with confidence | Web, API | Shipped | `crates/core-api/src/routes/entity_dedupe.rs` |
| Connectors | NinjaOne, Hudu, M365 Graph, UniFi, 3CX, QuickBooks and Xero exports, DMS sync, CI feeders, Mapbox, Cloudflare | API, CLI | Shipped | `plugins/connectors` |
| Connector admin | Enable, disable, test and read the sync ledger | Web, API | Shipped | `crates/core-api/src/routes/connector.rs` |
| Assets | Asset records and taxonomy with a client scope | Web, API | Shipped | `crates/core-api/src/routes/assets.rs` |
| Stock | Items, locations, movements, consumables | Web, Native, API | Shipped | `crates/core-api/src/routes/stock.rs` |
| Stock consumption costs | A part drawn from stock writes the cost in the same commit and reverses once, with an optional reason recorded; a ticket draw bills to the ticket's client, and a direct project draw rolls up on the project money tab and invoices only under the project's linked contract | Web, API | Built | `crates/core-api/src/routes/stock.rs`, `crates/core-api/src/routes/costs.rs`, `crates/core-db/migrations/0270_project_stock_draws.sql` |
| Unit-aware weight and landed costs | Stock, purchase order and e-waste weights in grams, kilograms or pounds stored as exact nanograms, receipt weight snapshots, and weight splits for landed costs | Web, API | Built | `crates/core-api/src/routes/stock.rs`, `crates/core-domain/src/mass.rs`, `crates/core-db/migrations/0269_weight_ng_and_mass_units.sql` |
| Tools and kits | Tool catalog, kits, check-out and return | Web, Native, API | Shipped | `crates/core-api/src/routes/tools.rs` |
| Client loans | Devices on loan to a client, with return tracking | Web, API | Shipped | `crates/core-api/src/routes/loans.rs` |
| Purchasing | Vendors, purchase orders, receiving, billing, deeplinks | Web, API | Shipped | `crates/core-api/src/routes/purchasing.rs` |
| Unit identity and custody | One class per physical unit across stock, serials and assets, with an append-only class-movement ledger | API | Built | `crates/core-api/src/routes/stock.rs`, `crates/core-domain/src/entities/stock.rs` |
| Purchase intent and recharges | A purchase declares what it is for and where it lands, and a client purchase resolves its recharge rule at cost, markup, fixed or none | API | Built | `crates/core-api/src/routes/purchasing.rs` |
| Rentals | An owned rental pool, client leases billed through invoice runs, and vendor rentals with returns | API | Built | `crates/core-api/src/routes/loans.rs` |
| E-waste custody | Client e-waste intake and disposition, with certificates where required and a destruction state | API | Built | `crates/core-api/src/routes/ewaste.rs` |
| Invoice sourcing and credit lines | Every invoice line names the source it bills; selected ticket cost lines and expenses bill onto one invoice; a credit can name the invoice line it corrects, and a physical credit line restocks sale stock, commissions the pool, holds for refurbishment, records a parts use or opens an e-waste intake once, with the line, movement or custody record and invoice line citing each other | Web, API | Built | `crates/core-api/src/routes/costs.rs`, `crates/core-api/src/routes/credit_notes.rs`, `crates/core-db/migrations/0275_credit_line_dispositions.sql` |
| Labels and printing | Templates, preview and ZPL through the desktop shell | Web, Desktop, API | Shipped | `crates/core-api/src/routes/labels.rs`, `desktop/src/printers.rs` |
| Scanning | Keyboard-wedge and camera scans resolved to records | Web, Native, API | Shipped | `crates/core-api/src/routes/labels.rs`, `native/app/(tabs)/scan.tsx` |
| Imports | Dry run, chunked staging, saved templates and finish | Web, API | Shipped | `crates/core-api/src/routes/imports.rs` |
| Vendor migration | Pull and push sessions by data family | API | Shipped | `crates/core-api/src/routes/connector.rs` |

## 6. Projects

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Projects | Projects with status, the client, the dates and the delivery record | Web, API | Shipped | `crates/core-api/src/routes/projects/mod.rs` |
| Plan and timeline | Phases, tasks, dependencies, drag ordering and date previews, plus baselines and the critical path | Web, API | Shipped | `crates/core-api/src/routes/projects/plan.rs`, `apps/web/components/project-plan-surface.tsx` |
| Schedule and calendars | Working week, calendar zones and cross-project collision checks | API | Shipped | `crates/core-projects/src/schedule.rs` |
| Task workbench and pods | One task with status, blocker, time, materials, links and notes | Web, API | Shipped | `crates/core-api/src/routes/projects/tasks.rs`, `apps/web/app/projects/[id]/tasks` |
| Portfolio | Quarter view grouped by client, at-risk reasons, an undated tray and shared snapshots | Web, API | Shipped | `crates/core-api/src/routes/project_delivery/portfolio.rs` |
| Templates | Gallery, preview, instantiate, fork, versions and lessons | Web, API | Shipped | `crates/core-api/src/routes/project_delivery/templates.rs`, `crates/core-api/src/routes/projects/templates.rs` |
| Change orders | Draft to billed, client acknowledgement, and separate apply and billing acts | Web, API | Shipped | `crates/core-api/src/routes/project_delivery/change_orders.rs` |
| Billing releases | Phase or milestone billing with cancellation | Web, API | Shipped | `crates/core-api/src/routes/projects/money.rs` |
| Risk findings | Nine rules over the plan, with severity and an explanation | Web, API | Shipped | `crates/core-api/src/routes/projects/risk.rs` |
| Recurring schedules | Recurring ticket templates and a worker run ledger | Web, API | Shipped | `crates/core-api/src/routes/recurring.rs` |

## 7. Knowledge and documents

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Knowledge base | Articles, category trees, rich content and search | Web, Portal, API | Shipped | `crates/core-api/src/routes/kb.rs` |
| Client hub and search | Client directory, completeness, one search across every store | Web, API | Shipped | `crates/core-api/src/routes/knowledge_home.rs` |
| Infrastructure records | Racks, networks, domains and procedures with linked records | Web, API | Shipped | `crates/core-api/src/routes/knowledge_home.rs` |
| Expiry rollup | Domain registrations and certificates, plus document reviews and warranty dates, plus credential rotation | Web, API | Shipped | `crates/core-api/src/routes/knowledge_home.rs` |
| Embeds | Provider registry, embed resolution and per-article embeds | Web, API | Shipped | `crates/core-api/src/routes/kb.rs` |
| External documents | Synced documents with link checking | API | Shipped | `crates/core-api/src/routes/kb.rs` |
| Knowledge import | Bundle ingest with external keys and visibility | CLI, API | Shipped | `crates/core-kb/src/import.rs` |
| Documents | Typed layouts, client scope, immutable versions and links | Web, API | Shipped | `crates/core-api/src/routes/documents.rs` |
| Passwords | Staff credential store with history | Web, API | Shipped | `crates/core-api/src/routes/passwords.rs` |
| Templates | Organisation or global templates, fork, restore, render | Web, API | Shipped | `crates/core-api/src/routes/templates.rs` |
| Reply snippets | Fork and render per organisation or person | Web, API | Shipped | `crates/core-api/src/routes/reply_snippets.rs` |
| Email signatures | Per-person signatures under an organisation policy | API | Shipped | `crates/core-domain/src/email_signature.rs` |
| Sign-offs | A witnessed signature with the consent wording recorded | Web, API | Shipped | `crates/core-api/src/routes/sign_offs.rs` |

## 8. Secrets

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Folder trees | Nested folders, fork and per-tree grants | Web, API | Shipped | `crates/core-api/src/routes/secrets.rs` |
| Records | Records, bulk create, file payloads and links | Web, API | Shipped | `crates/core-api/src/routes/secrets.rs` |
| Access control | Category RBAC, restricted chains and junior defaults | Web, API | Shipped | `crates/core-domain/src/policy.rs` |
| Reveal auditing | Every reveal is an audited event | API | Shipped | `crates/core-api/src/routes/secrets.rs` |
| Sharing | One-time share links with claim and revoke | Web, API | Shipped | `crates/core-api/src/routes/secret_share.rs` |
| Rotation | Hooks, reminders, an automation trigger | API | Shipped | `docs/reference/plugin-capabilities.md` |
| Scale-out | Write budgets, paced ingestion and streaming decrypt | API | Shipped | `crates/core-api/src/vault_scale.rs` |
| Plugin ingress | A ciphertext-only `vault:ingress` capability | API | Shipped | `docs/reference/plugin-capabilities.md` |

## 9. Automation and workflows

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Automation rules | Typed triggers, conditions and actions, with a test run | Web, API | Shipped | `crates/core-api/src/routes/automation_authoring.rs` |
| Workflow documents | Versioned and validated documents behind the canvas | Web, API | Shipped | `crates/core-api/src/routes/workflow_documents.rs` |
| Node registry | Built-in nodes and plugin-contributed nodes | Web, API | Shipped | `crates/core-domain/src/node_registry.rs` |
| Runs | Run ledger, steps, retries and per-client overrides | Web, API | Shipped | `crates/core-api/src/routes/workflow_runs.rs` |
| Workflow subjects and triggers | Subject kinds spanning tickets through boards, clients, assets, users, invoices, contracts and organizations, closed trigger filters and typed inputs | API | Built | `crates/core-domain/src/workflow_subjects.rs`, `crates/core-db/src/workflow_subjects.rs` |
| Manual runs and simulation | Run now with validated inputs; side-effect-free simulation of steps, effects, human tasks and AI previews | API | Built | `crates/core-api/src/routes/workflow_execution.rs`, `crates/core-domain/src/workflow_sim.rs` |
| Workflow schedules | Typed daily/weekly/monthly cadence in IANA timezones, org or subject scope, idempotent slot ledger, missed-slot skipping and audited writes | API | Built | `crates/core-api/src/routes/workflow_schedules.rs`, `crates/worker/src/workflow_schedule_sweep.rs` |
| Human tasks | First-class assigned work with instructions, due/expiry, forms, evidence, atomic complete/waive and an inbox with overdue projection; distinct from approval gates | API | Built | `crates/core-api/src/routes/workflow_tasks.rs`, `crates/core-db/src/workflow_tasks.rs` |
| Deterministic and AI-augmented modes | Explicit execution mode, per-step AI evidence, typed AI refusals with routing and retry protection | API | Built | `crates/core-api/src/routes/internal.rs`, `crates/worker/src/workflow.rs` |
| Node coverage contract | Every executable registry node has a worker executor path and test; non-executable nodes are refused at author time | API | Built | `crates/worker/src/workflow.rs`, `crates/core-domain/src/node_registry.rs` |
| Canvas | The visual authoring surface | Web | Shipped | `apps/web/app/automations/canvas` |
| Workflow templates and lifecycle | Versioned template catalogue with idempotent default seeding, fork/archive/restore and the full template update and setup lifecycle | Web, API | Built | `crates/core-domain/src/workflow_templates.rs`, `crates/core-api/src/routes/workflow_templates.rs` |
| Workflow Studio | Unified canvas-first studio with drag-and-drop nodes and template nodes, human help metadata, advanced code/logic editor, template gallery and My tasks inbox | Web, API | Built | `apps/web/app/automations`, `apps/web/app/automations/templates`, `apps/web/app/automations/tasks` |
| Workflow authoring agent tools | Product-owned authoring skill pack, node/template/help/example/capability/data tools, draft validation and reviewable Build with AI drafts | API, Web | Built | `crates/core-api/src/routes/workflow_skills.rs`, `crates/core-api/src/routes/workflow_authoring.rs` |
| New-client onboarding default workflow | Starts for an existing or new client, materialises onboarding tasks and records portal, folder, welcome-email and handover evidence with completion gates | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/new_client_onboarding.rs`, `crates/core-api/src/services/workflow_actions.rs` |
| New-hire onboarding default workflow | Starts from validated name, email and role(s), invites the user inactive through the normal invite path, links the user to the run and tracks identity-provider, licence, equipment and training evidence with waiver gates | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/new_hire_onboarding.rs`, `crates/core-api/src/routes/workflow_execution.rs`, `crates/core-api/src/services/org_invites.rs` |
| Offboarding default workflow | Staff and client-contact offboarding uses permission-checked account/portal disable and revocation actions. It includes open-work inventory and reassignment with waiver gates | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/offboarding.rs`, `crates/core-api/src/services/workflow_actions.rs` |
| Ticket triage and routing default workflow | New-ticket trigger or manual start with at most one active run per ticket, validated classification/routing/SLA writes and real first-response verification | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/ticket_triage.rs`, `crates/core-api/src/routes/internal.rs` |
| Major-incident comms default workflow | Manual or optional major-incident-link start with one active run per incident, derived member/link audience, audience-explicit internal/in-house/client-visible updates, logged email delivery, handoffs, resolution and post-incident review | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/major_incident_comms.rs`, `crates/core-api/src/services/workflow_actions.rs`, `apps/web/components/workflow-studio/incident-comms-panel.tsx` |
| Ticket lifecycle default workflows | Deterministic editable defaults for inbound confirmations and arrival triage. They cover follow-ups after status or board moves, CSAT on close and post-close work. Legacy confirmation copy and CSAT settings migrate once, and fresh orgs start paused | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/ticket_*.rs`, `crates/core-db/src/workflow_templates.rs`, `crates/core-api/src/services/workflow_actions.rs`, `crates/core-api/src/services/csat.rs` |
| CSAT through the workflow engine | The `csat.request` node owns survey queueing, single-use tokens, interval, quiet hours and delay, while Settings → Surveys and Workflow Studio edit the same `ticket-closed-csat` document | Web, API | Built | `crates/core-api/src/services/csat.rs`, `crates/worker/src/csat.rs`, `crates/core-api/src/services/workflow_actions.rs` |
| Backup verification default workflow | Per-client schedules with timezone-aware cadence, typed verification and restore results, deduped follow-ups and overdue detection in the worker | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/backup_verification.rs`, `crates/core-db/src/backup_verification.rs`, `crates/worker/src/backup_verification_sweep.rs` |
| Patch-window prep default workflow | Per-client schedule with lead time and timezone/DST handling, manual ad-hoc starts, conflict acknowledgement, editable notice email with honest delivery state, linked risk review, lined-up project tasks and recorded outcome history | Web, API | Built | `crates/core-domain/src/workflow_templates/entries/patch_window_prep.rs`, `crates/core-domain/src/patch_window.rs`, `crates/core-db/src/patch_window.rs`, `apps/web/components/workflow-studio/patch-window-panel.tsx` |
| Domain events | A typed event catalogue with a deprecation clock | API | Shipped | `crates/core-events` |
| Outbound webhooks | Subscriptions, signed deliveries, a ledger and a test | Web, API | Shipped | `crates/core-api/src/routes/webhooks.rs` |
| Inbound webhooks | A generic source with HMAC verification and alert ingest | API | Shipped | `crates/core-api/src/routes/webhook_receiver.rs` |
| Outbox | Transactional outbox, consumer deliveries and redrive | API, CLI | Shipped | `crates/worker/src/consumer.rs` |
| Notifications | Kinds, preferences, org defaults, digests, email | Web, API | Shipped | `crates/core-api/src/routes/notifications.rs` |

## 10. AI and agents

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Master switch | AI is off by default and the switch is a kill switch | Web, API | Shipped | `apps/web/app/settings/ai` |
| Availability matrix | Per-surface grants per role or person | Web, API | Shipped | `crates/core-api/src/routes/ai_policy.rs` |
| Surfaces | Note assist, document drafting, email drafting, chat, plus plugin surfaces for automation writing, dashboards, analysis, transcription | Web, API | Shipped | `docs/site/how-to/admin-ai-access.md` |
| Chat runner | Sessions and turns on granted surfaces | API | Shipped | `crates/core-api/src/routes/chat_runner.rs` |
| Agent proposals | Proposed record changes that a person approves or declines | Web, API | Shipped | `crates/core-api/src/routes/agent_platform.rs` |
| Agent skills | Installed skill artefacts that can be enabled or disabled | Web, API | Shipped | `crates/core-api/src/routes/agent_platform.rs` |
| MCP | A stdio and HTTP MCP server with a scoped tool catalogue | API, CLI | Shipped | `crates/mcp-server` |
| Tool routing | Confidence-gated routing and loop termination | API | Shipped | `crates/core-api/src/routes/decision_edge.rs` |
| Decision harness | Nine decision surfaces, shadow then live, thresholds, a run log | Web, API | Shipped | `crates/core-api/src/routes/decision_config.rs` |
| Credentials | Organisation and personal keys in a sealed store | Web, API | Shipped | `crates/core-api/src/routes/byok.rs` |
| Model catalogue | Catalog entries and a model choice per surface | Web, API | Shipped | `crates/core-api/src/routes/ai_policy.rs` |
| Usage and caps | An append-only ledger, caps, a graceful pause | Web, API | Shipped | `crates/core-api/src/routes/ai_policy.rs` |
| Retrieval | Chunks, query, per-source delete and deletion receipts | API, CLI | Shipped | `crates/core-api/src/routes/rag.rs` |
| Retrieval modes | Embedding spaces, retrieval mode and reindex on change | API, CLI | Shipped | `docs/site/how-to/operator-embedding-model.md` |
| Suggesters | Triage, dispatch, alerts, contract scope, billing audit and record match | Web, API | Shipped | `crates/core-api/src/routes/decision_suggestions.rs` |
| Transcription | Audio attachments turned into text under a surface grant | API | Shipped | `crates/core-api/src/routes/transcription.rs` |

## 11. Reporting

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Report catalogue | Kinds, measures, filters, views | Web, API | Shipped | `crates/core-reports/src/catalog.rs` |
| Definitions | Saved specs that run on demand | Web, API | Shipped | `crates/core-api/src/routes/report_defs.rs` |
| Ad-hoc run | A spec run server-side | API | Shipped | `crates/core-api/src/routes/reports.rs` |
| Schedules | Delivery on a schedule with history | Web, API | Shipped | `crates/core-api/src/routes/report_schedules.rs` |
| Dashboards | A widget grid of pinned views | Web | Shipped | `apps/web/app/dashboards` |
| Described reports and dashboards | Type or speak a report or a multi-card dashboard, review per-card checks and findings, then accept through the ordinary report and dashboard routes | Web, API | Shipped | `crates/core-api/src/routes/report_authoring.rs`, `apps/web/components/reports/dashboard-draft-panel.tsx` |
| Scorecards | Organisation, client, personal scorecards | Web, API | Shipped | `crates/core-api/src/routes/scorecards.rs` |
| Read models | Documented `ops.v1_*` views, including invoice FX/base snapshot columns, behind a read API | API, CLI | Shipped | `docs/reference/read-model.md` |
| Analytics marts | Versioned utilisation, recurring-revenue, profitability, cohort and money-fact views with shared metric definitions | API, CLI, BI | Shipped | `docs/reference/analytics-metrics.md`, `crates/core-db/migrations/0281_analytics_marts.sql` |
| Business analytics reports | Utilisation trends, forecast-vs-actual MRR, profitability and churn cohorts with drill-downs, coverage warnings and financial/client gates | Web, API, BI | Shipped | `crates/core-api/src/routes/analytics_reports.rs`, `docs/site/how-to/analytics-reports.md` |
| BI export connectors | Scoped read-only dataset API (JSON, CSV, NDJSON with cursor, filters and checksums) and the admin connection lifecycle for Metabase, Superset, Power BI and generic targets | API, BI | Shipped | `crates/core-api/src/routes/analytics_datasets.rs`, `crates/core-api/src/routes/bi_connections.rs`, `crates/core-db/migrations/0288_bi_connections.sql` |
| Dataset manifest | Machine-readable mart columns, measures, grain, coverage, metrics and gates | API | Shipped | `GET /api/report-catalog/datasets`, `crates/core-reports/src/manifest.rs` |
| Export | CSV from tables and organisation exports with signed links | Web, API | Shipped | `crates/core-api/src/routes/export.rs` |

## 12. Client portal

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Portal auth | Password and magic-link sign-in on an isolated session | Portal, API | Shipped | `crates/core-api/src/routes/portal.rs` |
| Requests | Submit and follow tickets on exposed boards | Portal | Shipped | `apps/web/app/portal/tickets` |
| Projects | Shared plan, updates and change-order acknowledgement | Portal | Shipped | `apps/web/app/portal/projects` |
| Invoices | List, open, download and pay | Portal | Shipped | `apps/web/app/portal/invoices` |
| Quotes | Approve or decline | Portal | Shipped | `apps/web/app/portal/quotes` |
| Knowledge | Browse and search client-visible articles | Portal | Shipped | `apps/web/app/portal/kb` |
| Documentation | Client-visible documents and guides with review dates | Portal | Shipped | `apps/web/app/portal/knowledge` |
| Scheduling | Available slots, appointment requests and cancellation | Portal | Shipped | `apps/web/app/portal/schedule` |
| CSAT | Survey tokens and a resolution survey page | Portal, API | Shipped | `crates/core-api/src/routes/portal.rs` |
| Branding | Logo, colour and a custom domain with DNS verification | Web, API | Shipped | `crates/core-api/src/routes/org_custom_domain.rs` |

## 13. Email

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Inbound email | Routing to boards, per-board identities and collision checks | Web, API | Shipped | `crates/core-api/src/routes/email_admin.rs` |
| Outbound email | SMTP and SES transports with sealed credentials | Web, API | Shipped | `crates/core-mail` |
| Delivery ledger | Per-message state and permanent versus transient failures | Web, API | Shipped | `crates/core-api/src/routes/email_admin.rs` |
| Holds | An inbound hold queue with a human decision | Web, API | Shipped | `crates/core-api/src/routes/email_admin.rs` |
| Test send | A probe against the configured transport | API | Shipped | `crates/core-api/src/routes/email_admin.rs` |
| Sender binding | The inbound sender must match the bound identity | API | Shipped | `crates/core-db/migrations` |
| Notification email | Branded notifications and digest policy | API | Shipped | `crates/core-mail/src/brand.rs` |

## 14. Identity and access

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Login | Password sign-in, sessions, refresh, logout, rate limits and locks | Web, API | Shipped | `crates/core-api/src/auth` |
| Verification and reset | Email verification and password reset | Web, API | Shipped | `apps/web/app/verify-email` |
| Magic link | Passwordless staff sign-in on the same session machinery | Web, API | Shipped | `apps/web/app/magic-link` |
| MFA | TOTP, WebAuthn, recovery codes and step-up | Web, API | Shipped | `crates/core-api/src/auth` |
| SSO | OIDC, a federation bundle seam and conservative linking | Web, API | Shipped | `crates/core-api/src/routes/oidc.rs` |
| Edge auth | Signed proxy assertions exchanged for a session | API | Shipped | `crates/core-api/src/routes/edge.rs` |
| Directory groups | Groups, membership, role mapping | Web, API | Shipped | `crates/core-api/src/routes/directory_groups.rs` |
| Roles | Preset roles and a custom role editor | Web, API | Shipped | `crates/core-api/src/routes/roles.rs` |
| Tenancy | Organisation scope on every query, with Postgres RLS | API | Shipped | `docs/adr/0019-tenancy-boundary.md` |
| API keys | Scoped keys with rotation and revoke | Web, API | Shipped | `crates/core-api/src/routes/api_keys.rs` |
| Service accounts | Machine principals with scopes | API | Shipped | `crates/core-api/src/routes/service_accounts.rs` |
| Audit | An append-only event trail with an export cursor | Web, API | Shipped | `crates/core-api/src/routes/audit.rs` |
| Provenance | Field-level history beside the event trail | Web, API | Shipped | `crates/core-api/src/routes/provenance.rs` |
| Data lifecycle | Retention, purge, export before suspension | Web, API, CLI | Shipped | `crates/marula-core-cli/src/data.rs` |
| Quarantine | A scan-only quarantine store with operator release | Web, API | Shipped | `crates/core-api/src/routes/quarantine_admin.rs` |
| Trusted proxies | Client addresses trusted only from declared proxies | API | Shipped | `crates/core-api/src/client_ip.rs` |
| Organisation governance | Suspension notice, usage reporting and verified entitlements | Web, API | Shipped | `crates/core-api/src/routes/org_suspension.rs` |

## 15. Platform and extensibility

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Plugin runtime | WASM isolation, limits, per-install storage, quarantine, audit | API, CLI | Shipped | `crates/plugin-host` |
| Capabilities | A closed vocabulary, with grants that cannot exceed the manifest | Web, API | Shipped | `docs/reference/plugin-capabilities.md` |
| PDK and SDK | An Apache-2.0 plugin kit, the ABI and signed builds | CLI | Shipped | `packages/plugin-kit`, `packages/sdk` |
| Distribution | Zip, GitHub, registry, skills and theme packs with staged consent | Web, API | Shipped | `crates/core-api/src/routes/plugin_distribution.rs` |
| Signing | Artifact signing with key rotation and a trust store | CLI, API | Shipped | `packages/plugin-kit/bin/sign.mjs` |
| Marketplace | Catalogue, publishers, ratings, verification, revoke | Web, API | Shipped | `crates/core-api/src/routes/plugins.rs` |
| Plugin surfaces | Widgets, automation actions, report kinds, validators, triggers, read nodes | Web, API | Shipped | `crates/plugin-host/src/surface.rs` |
| Plugin credentials | Secrets handed to a plugin without exposing them | API | Shipped | `crates/core-api/src/routes/plugin_credentials.rs` |
| Install health | Pins, lifecycle state, last-good digest and quarantine | Web, API | Shipped | `crates/plugin-host/src/lifecycle.rs` |
| Themes | Three presets, per-person override and theme packs | Web, API | Shipped | `packages/ui/src/theme.ts` |
| API contract | 865 documented paths, a canonical v1 mount and golden pins | API, CLI | Shipped | `fixtures/openapi/v1/openapi.json` |
| SDK | A typed client generated from the OpenAPI pin | CLI | Shipped | `packages/sdk` |
| API reference | An interactive reference served by the API | API | Shipped | `crates/core-api/src/routes/openapi.rs` |
| Entitlement artifact | A signed file is verified and its revision reported | API | Shipped | `crates/core-api/src/routes/entitlements.rs` |

## 16. Deployment and operations

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Compose stack | Development, demo, all-in-one and preview shapes | CLI | Shipped | `deploy/docker-compose.yml` |
| Kubernetes | A Helm chart | CLI | Shipped | `deploy/helm` |
| Capacity floors | Measured host requirements enforced at boot | CLI | Shipped | `deploy/profiles` |
| Installer app | Five decisions, a live config preview and a developer path | Desktop, CLI | Shipped | `apps/installer` |
| Install wizard | The same flow over loopback, plus a text plan | CLI | Shipped | `crates/marula-core-cli/src/install` |
| CLI | Install, update, upgrade scan, deploy checks, migrate and seed | CLI | Shipped | `crates/marula-core-cli` |
| Desktop app | A signed macOS shell with updates, deep links and printing | Desktop | Shipped | `desktop/` |
| Native app | Auth, offline cache, replay-safe writes, live sync, scan, time and stock | Native | Built | `native/` |
| Observability | Traces, metrics and logs with redaction and a low-cardinality contract | CLI | Shipped | `crates/core-otel` |
| Self-host view | Stack health, scanner state, quarantine counts and links | Web, API | Shipped | `crates/core-api/src/routes/self_host.rs` |
| Backup and restore | Runbooks and published targets | CLI | Shipped | `deploy/backup` |
| Upgrades | Compatibility policy, upgrade matrix and a Postgres 18 path | Web, CLI | Shipped | `docs/upgrade-compatibility-policy.md` |
| Release pipeline | Images, a manifest with digests and signing keys | CLI | Shipped | `release-keys/` |
| Local stack | A deterministic seed, isolated runs and a reaper | CLI | Shipped | `scripts/e2e-stack.sh` |
| Docs publishing | A deterministic renderer with link checks | CLI | Shipped | `docs/site` |

## 17. Settings

| Capability | What it does | Surface | Status | Where it lives |
|---|---|---|---|---|
| Organisation settings | A registry of settings with defaults | Web, API | Shipped | `crates/core-domain/src/settings.rs` |
| Appearance | Theme preset, density, appearance per person | Web, API | Shipped | `apps/web/app/settings/appearance` |
| Taxonomy | Categories, tags, labels, toolboxes | Web, API | Shipped | `apps/web/app/settings` |
| Workflow | Board statuses, transitions, templates, fields | Web, API | Shipped | `apps/web/app/settings/boards` |
| Desk configuration | SLA, time categories, snippets, surveys, recurring schedules | Web, API | Shipped | `apps/web/app/settings` |
| Team and security | People, invites, roles, MFA and sessions | Web, API | Shipped | `apps/web/app/settings/team` |
| AI and agents | Master switch, matrix, decision harness, keys, caps | Web, API | Shipped | `apps/web/app/settings/ai` |
| Integrations | Connectors, email, portal, FX, plugins and self-host | Web, API | Shipped | `apps/web/app/settings` |
| Connectors | Roster, scoped connections, destinations, health and audience | Web, API | Shipped | `crates/core-api/src/routes/connector_actions.rs`, `apps/web/app/settings/connectors` |
| Email templates | Outbound mail, placeholders, preview, fork and restore | Web, API | Shipped | `crates/core-api/src/routes/templates.rs`, `apps/web/app/settings/email/templates` |
| Dead work | Abandoned jobs and email, plus webhooks and stream events, with redrive and cancel, plus resume a paused destination | Web, API | Shipped | `crates/core-api/src/routes/dead_work.rs` |
| Object integrity | Orphan and missing-bytes findings from the object pass | Web, API | Shipped | `crates/core-api/src/routes/object_integrity_admin.rs` |
| Shortcuts and onboarding | Command registry, tours, onboarding resets | Web, API | Shipped | `apps/web/app/settings/shortcuts` |
| Export and quarantine | Data export and quarantine review | Web, API | Shipped | `apps/web/app/settings/export` |

## Not built yet

| Item | What it would do | Status |
|---|---|---|
| Localization | Interface, email and portal copy in the reader's language, with en-GB and en-US as separate locales and next packs for French, Spanish, Mandarin and Arabic | Later |

## Keeping this current

The list follows the code. When a capability ships, its status changes and the
release notes say so. When one is removed, its row goes with it. The counts at
the top come from the OpenAPI pin and should be regenerated with it.
