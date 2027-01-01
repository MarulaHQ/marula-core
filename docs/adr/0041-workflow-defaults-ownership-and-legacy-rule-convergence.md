# ADR 0041 — Workflow defaults, ownership and legacy-rule convergence

**Status:** Accepted · 2027-01-01
**Scope:** ticket-lifecycle customization (issue #559), amending ADR 0016

## Context

ADR 0016 made the workflow document the engine and kept the legacy
`automation_rules` builder as a separate first-class path. The engine now
supports typed inputs, schedules, human tasks and deterministic execution, and
the template catalogue (issue #539) can ship versioned defaults into
every organisation.

Several ticket behaviors still bypass the engine: the inbound-email
confirmation is enqueued in the email pipeline, CSAT scheduling is a dedicated
worker consumer reading `csat.*` settings, and arrival/status/board side
effects need legacy rules or are hard-coded. An organisation cannot inspect
one place for when these run, edit the copy or policy, or turn them off
without a hidden fallback.

The safety boundary matters as much as the customization path. Creation
identity, SLA initialisation, transition validation, WIP caps, board RBAC,
close checklist and task gates, audit, inbound threading and alert-storm
grouping are invariants. They must stay in core and must not become optional
workflow steps.

## Decision

1. **The workflow engine is the primary customization path for ticket
   lifecycle behavior.** New deterministic behavior an organisation may
   customise ships as a versioned default workflow template. It does not ship
   as a dedicated consumer, a settings switch or a fixed branch.
2. **Ownership follows the boundary.**
   - Core keeps safety and identity guarantees. Delivery rules stay there too,
     along with accounting and the transition and permission gates.
   - Code-backed nodes perform complex internal mechanics that need typed
     checks: `ticket.sendConfirmation`, `ticket.addChecklistItem` and
     `csat.request`, alongside the established ticket actions.
   - Default workflows own the when, which scope and what happens: triggers,
     editable inputs, conditions, recipients and follow-up actions.
3. **No arbitrary code or eval in workflow documents.** ADR 0016 decision 4
   is unchanged. Complex mechanics remain closed, schema-validated nodes; the
   new nodes add no script or expression surface.
4. **Defaults are deterministic, editable, duplicable and resettable.**
   Every shipped ticket-lifecycle default runs with AI off. It is seeded
   through the #539 catalogue with template lineage, can be edited, forked,
   disabled, archived, restored and reset, and has a stable key. Side-effecting
   defaults install paused for fresh organisations.
5. **Migration preserves existing behavior once, with no hidden fallback.**
   Migration 0293 marks organisations that existed before these defaults
   shipped. The worker's template sync reads that marker when it installs the
   defaults. A legacy organisation gets the inbound-email confirmation enabled with any stored
   confirmation copy moved into the workflow inputs, and gets the CSAT
   workflow enabled or paused to match `csat.send_on_resolve` with its interval,
   link validity and quiet hours copied into the workflow inputs. Every default
   seeded during that upgrade writes a `workflow.template_installed` audit row.
   Disabling or deleting a workflow behavior removes it; core does not send a
   fallback. Fresh organisations receive all side-effecting defaults paused.
6. **One owner per behavior.** The email pipeline no longer enqueues a
   confirmation; the worker no longer consumes `ticket.closed` for survey
   policy. The confirmation and survey nodes are the only execution paths. The
   worker keeps a deferred-survey sweep for surveys the workflow scheduled
   across quiet hours or a delay, and keeps delivery/retry mechanics.
7. **Legacy `automation_rules` v1 converge into workflow documents and one
   execution owner.** Issue #561 owns the convergence and retirement of the old
   builder/consumer path. During transition both forms run without duplicating
   the migrated behaviors, and new behavior does not add legacy-rule actions.
8. **Hard-coded side effects need a recorded invariant or guarantee reason.**
   The classification for the ticket lifecycle is in
   [`docs/reference/ticket-lifecycle-workflow-boundary.md`](../reference/ticket-lifecycle-workflow-boundary.md).

## Consequences

- An administrator edits confirmation copy, arrival triage, status/board
  follow-ups, CSAT policy and post-close work in Workflow Studio, or through
  the focused Settings → Surveys editor that updates the same
  `ticket-closed-csat` document. There is no second workflow store.
- Existing organisations keep their active confirmation and CSAT behavior
  after upgrade, with the same parameters, and the migration report shows what
  was installed and whether it started enabled or paused.
- Fresh organisations never surprise-send mail or mutate tickets until an
  administrator enables the relevant default and holds its authority.
- Workflow runs still execute as the workflow owner, re-check permissions,
  board visibility and node authority on every start and resume, and emit
  normal events through loop-protection rules. A denied node refuses typed and
  writes an audit row.
- The old rule builder remains readable and executable while #561 converges it.
  This ADR changes its status from a parallel first-class destination to a
  compatibility path.
