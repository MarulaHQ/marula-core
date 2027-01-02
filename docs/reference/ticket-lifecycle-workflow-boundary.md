# Ticket lifecycle workflow boundary

**Decision of record:** [ADR 0041](../adr/0041-workflow-defaults-ownership-and-legacy-rule-convergence.md)
**Related:** [ADR 0016](../adr/0016-workflow-builder-foundation.md), issue #559

This page records which ticket-lifecycle behavior stays in core code, which
ships as an editable default workflow, and which internal mechanics run as
code-backed workflow nodes. The rule is simple: safety, identity and
accounting invariants stay in core. Wherever an administrator needs to change
when, which tickets or what happens, a default workflow is the editable path.

## Default workflows

| Template key | Trigger and scope | What it owns | Extraction / side effect |
|---|---|---|---|
| `ticket-created-confirmation` | `ticket.created` with `event.source = inbound_email` | Whether to acknowledge an inbound-email ticket, and the editable subject/body copy | External mail. Fresh orgs start paused. Legacy orgs are enabled with their saved copy. |
| `ticket-arrival-triage` | `ticket.created`. Clone and set the trigger board filter to scope per board | Optional assignee, priority, tag, in-app notification and email notification, plus an internal note and checklist item | Mutates the ticket and optionally sends mail. Seed inputs leave optional branches off. Fresh and legacy orgs start paused. |
| `ticket-status-followups` | `ticket.status_changed` into the waiting category | Optional user notification, internal note and checklist item when a ticket starts waiting on a client | Mutates the ticket and optionally notifies. Paused until enabled. |
| `ticket-board-move-followups` | `ticket.board_moved` | Optional user notification and internal note after a board move | Mutates the ticket and optionally notifies. The move's status remap, SLA policy and permission checks remain core. Paused until enabled. |
| `ticket-closed-csat` | `ticket.closed` | The send-on-resolve switch and per-client minimum interval, link validity, quiet hours and delay | Sends a survey email through the outbound ledger. Legacy orgs map their `csat.*` settings. Fresh orgs start paused. |
| `ticket-closed-followups` | `ticket.closed` | Optional human review task and optional user notification after close | Creates work and optionally notifies. Branches default off and the workflow is paused until enabled. |

All six templates are deterministic and run with AI off. They carry template
lineage from the #539 catalogue: edit, duplicate/fork, disable, archive,
restore, update and reset use the normal Workflow Studio lifecycle. Disabling a
default turns its behavior off with no hidden fallback.

## Code-backed nodes

| Node | Internal mechanics kept in code | Why it is a node rather than a workflow step list |
|---|---|---|
| `ticket.sendConfirmation` | Resolve the originating inbound message, thread `In-Reply-To`/`References`, render the closed email-template vocabulary, resolve org/board delivery identity, and write a deterministic idempotent outbound ledger row | Mail threading and ledger consistency are delivery invariants. The workflow owns copy and whether to send. |
| `csat.request` | Resolve the requester and client, apply the interval, queue one survey row per ticket, allocate the single-use token hash, defer across quiet hours/delay, and send through the outbound ledger | Single-use token, survey identity and delivery state cannot be split across editable steps. |
| `ticket.addChecklistItem` | Append a validated item at the ticket's current sort order and emit `ticket.checklist_updated` | Checklist rows have schema and ordering rules. The workflow chooses the text and timing. |

Each node runs inside the run author's org transaction, re-checks the
authority matrix and board/client visibility at dispatch, emits normal domain
events and records an audit row. The action nodes have no arbitrary code or
eval surface.

## Stays in core code

| Core invariant | Where it lives | Why workflows cannot own it |
|---|---|---|
| Ticket creation identity, number allocation, default board status and initial SLA state | `crates/core-api/src/email.rs`, `crates/core-api/src/routes/tickets.rs`, `crates/core-api/src/services/tickets.rs` | Every ticket needs a durable identity and clock starting point, including tickets created by workflows. |
| Inbound email scan gate, routing, idempotency, sender binding and threading | `crates/core-api/src/email.rs` | Security and deduplication boundaries. A workflow decides what happens after a clean ticket exists. |
| Transition matrix, WIP caps, reopen/close semantics and reopen history | `crates/core-api/src/services/tickets.rs`, `crates/core-api/src/routes/boards.rs` | A user-editable workflow must never bypass board rules or caps. |
| Board/client RBAC and restricted-client visibility | `crates/core-api/src/routes/board_access.rs`, `crates/core-api/src/routes/tickets.rs` | Node dispatch re-checks the run author's grants and board access. Denial is typed and audited. |
| Close checklist/task gates and required deps | `crates/core-api/src/routes/tickets.rs`, `crates/core-api/src/routes/checklists.rs` | The gate is the product's completion guarantee, not a suggestion. |
| Audit trail, instant-first mutation metadata and outbox events | `crates/core-api/src/org_tx.rs`, route and service mutations | Every mutation needs one consistent trail. |
| Alert-storm grouping and alert-to-ticket identity | `crates/core-api/src/routes/alerts.rs` | Correlation is an accounting and identity invariant. Default workflows start after the ticket event. |
| Delivery claim/retry/backoff and deferred CSAT sweep | `crates/worker/src/email.rs`, `crates/worker/src/csat.rs` | Transport mechanics and crash recovery stay outside editable graphs. |

## Audit classification

The audit below classifies each ticket-lifecycle behavior from issue #559.

| Classification | Behaviors |
|---|---|
| **Migrated default** | The inbound confirmation, CSAT survey policy on close, and the arrival, status, board move and post-close examples. |
| **Hybrid — core fact plus workflow action** | Arrival note, checklist and assignment after core creates the ticket. Status and board move actions after core validates and commits the transition or move. Close follow-ups after core passes close gates. Confirmation and survey mail after core owns threading, ledger, tokens and delivery. |
| **Legacy-rule convergence** | The old `automation_rules` builder and its action/condition vocabulary remain compatible during transition. Issue #561 converges them into workflow documents and one execution owner. This issue adds no new legacy-rule actions. |
| **Explicitly kept in code** | Ticket creation identity and numbering. Default board status and SLA clock initialisation. Inbound scan gate, idempotency, sender binding and threading. Transition matrix, WIP caps and reopen semantics. Board and client RBAC with restricted clients. Close checklist and task gates. Audit and outbox. Alert-storm grouping. Mail delivery claim and retry. Deferred CSAT send sweep. Database storage for tokens and surveys, plus scorecards. Reasons are in the core-invariants table above. |
