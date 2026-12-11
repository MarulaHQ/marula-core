// Unified ticket timeline — one chronological activity stream.
//
// Purpose: merge the sources the API actually exposes for one ticket:
// (a) structured notes (comments, badged internal / client-visible /
// in-house), (b) key ticket events from the audit trail (status changes,
// board moves — action prefix `ticket.`, filtered to this ticket's id),
// (c) time-entry activity from the ticket's time-entries read, and
// (d) the ticket's email ledger rows (GET /tickets/{id}/emails: inbound +
// outbound with reply-chain parents and outbound delivery state).
// Non-purpose: no authoring here (the notes composer owns writes).

"use client";

import type { components } from "@marula-core/sdk";
import {
  Badge,
  Spinner,
} from "@marula-core/ui";
import { useEffect, useMemo, useState, type ReactNode } from "react";

import { api } from "../../lib/api";
import type { TicketComment } from "../../lib/instant/read-models";
import { LocalTime } from "../local-time";

type AuditEvent = components["schemas"]["AuditEvent"];
type TimeEntry = components["schemas"]["TimeEntry"];
type TicketEmailRow = components["schemas"]["TicketEmailRow"];

export type TimelineFilterKind = "all" | "notes" | "events" | "time" | "email";
export type TimelineFilterVisibility = "all" | "internal" | "client_visible";

const NOTE_KIND_LABEL: Record<string, string> = {
  internal: "Internal",
  client_visible: "Client-visible",
  in_house_update: "In-house update",
};

const EVENT_ACTION_LABEL: Record<string, string> = {
  "ticket.status_change": "Status changed",
  "ticket.board_move": "Moved to another board",
  "ticket.created": "Ticket created",
};

function kindBadge(kind: string): "neutral" | "success" | "warning" {
  if (kind === "client_visible") return "success";
  if (kind === "in_house_update") return "warning";
  return "neutral";
}

interface TimelineEntry {
  id: string;
  at: string;
  kind: "notes" | "events" | "time" | "email";
  /** Visibility dimension, applied only to notes. */
  visibility: "internal" | "client_visible" | null;
  title: string;
  detail?: string | null;
  badge?: string | null;
  badgeTone?: "neutral" | "success" | "warning";
  /** Extra meta line for email rows (delivery / scan state). */
  meta?: string | null;
  /** Reply-thread parent id inside this ticket's stream. */
  parentId?: string | null;
}

export interface TimelineProps {
  ticketId: string;
  comments: TicketComment[];
  /** Org directory rows keyed by user id (author display names). */
  namesByUser: Map<string, string>;
}

export function TicketTimeline({ ticketId, comments, namesByUser }: TimelineProps): ReactNode {
  const [kindFilter, setKindFilter] = useState<TimelineFilterKind>("all");
  const [visFilter, setVisFilter] = useState<TimelineFilterVisibility>("all");
  const [events, setEvents] = useState<AuditEvent[] | null>(null);
  const [entries, setEntries] = useState<TimeEntry[] | null>(null);
  const [emails, setEmails] = useState<TicketEmailRow[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  // Key events + time activity + email ledger: plain SDK reads scoped to
  // this ticket. Audit rows arrive org-wide for the `ticket.` action
  // prefix; we narrow client-side to this ticket's entity id (no entity
  // filter param exists).
  useEffect(() => {
    let cancelled = false;
    setLoadError(null);
    const run = async (): Promise<void> => {
      const [audit, time, mail] = await Promise.all([
        api.api.GET("/api/v1/audit-events", { params: { query: { action: "ticket.", limit: 200 } } }),
        api.api.GET("/api/v1/tickets/{id}/time-entries", { params: { path: { id: ticketId } } }),
        api.api.GET("/api/v1/tickets/{id}/emails", { params: { path: { id: ticketId } } }),
      ]);
      if (cancelled) return;
      if (audit.data === undefined) {
        setLoadError("Could not load ticket events");
      } else {
        setEvents(
          (audit.data.events ?? []).filter(
            (e) => e.entity_type === "ticket" && e.entity_id === ticketId,
          ),
        );
      }
      setEntries(time.data === undefined ? null : (time.data ?? []));
      setEmails(mail.data === undefined ? null : (mail.data.messages ?? []));
    };
    void run();
    return () => {
      cancelled = true;
    };
  }, [ticketId]);

  const stream = useMemo<TimelineEntry[]>(() => {
    const rows: TimelineEntry[] = [];
    for (const c of comments) {
      rows.push({
        id: `note-${c.id}`,
        at: c.created_at,
        kind: "notes",
        visibility: c.kind === "client_visible" ? "client_visible" : "internal",
        badge: NOTE_KIND_LABEL[c.kind] ?? c.kind,
        badgeTone: kindBadge(c.kind),
        title: namesByUser.get(c.author_id ?? "") ?? "Unknown author",
        detail: c.body,
      });
    }
    for (const e of events ?? []) {
      const label = EVENT_ACTION_LABEL[e.action] ?? e.action;
      const detail = e.detail as Record<string, unknown> | null;
      const from = typeof detail?.from_name === "string" ? detail.from_name : null;
      const to = typeof detail?.to_name === "string" ? detail.to_name : null;
      rows.push({
        id: `event-${e.id}`,
        at: e.occurred_at,
        kind: "events",
        visibility: "internal",
        badge: "Event",
        badgeTone: "neutral",
        title: label + (from !== null && to !== null ? `: ${from} → ${to}` : ""),
        detail: e.ip === null ? null : undefined,
      });
    }
    for (const t of entries ?? []) {
      rows.push({
        id: `time-${t.id}`,
        at: t.started_at,
        kind: "time",
        visibility: "internal",
        badge: t.billable ? "Time (billable)" : "Time (non-billable)",
        badgeTone: "neutral",
        title: `${Math.round(t.minutes)} min · ${namesByUser.get(t.user_id) ?? "Unknown"}`,
        detail: t.notes,
      });
    }
    for (const m of emails ?? []) {
      const inbound = m.direction === "inbound";
      const parts: string[] = [];
      if (inbound) {
        parts.push(`from ${m.from_address}`);
      } else {
        parts.push(`to ${m.to_addresses.join(", ")}`);
        if (m.delivery !== null && m.delivery !== undefined) {
          parts.push(`delivery: ${m.delivery.status}${m.delivery.last_error !== null && m.delivery.last_error !== undefined && m.delivery.last_error !== "" ? ` (${m.delivery.last_error})` : ""}`);
        }
      }
      if (m.scan_status === "infected") parts.push("SCAN: infected");
      rows.push({
        id: `email-${m.id}`,
        at: m.created_at,
        kind: "email",
        visibility: "internal",
        badge: inbound ? "Email in" : "Email out",
        badgeTone: inbound ? "success" : "neutral",
        title: m.subject ?? "(no subject)",
        detail: m.body_text,
        meta: parts.join(" · "),
        parentId: m.reply_to_message_id ?? null,
      });
    }
    rows.sort((a, b) => (a.at < b.at ? 1 : a.at > b.at ? -1 : 0));
    return rows;
  }, [comments, events, entries, emails, namesByUser]);

  const filtered = stream.filter((row) => {
    if (kindFilter !== "all" && row.kind !== kindFilter) return false;
    if (visFilter !== "all" && row.visibility !== visFilter) return false;
    return true;
  });

  return (
    <section className="grid content-start gap-2" data-testid="ticket-timeline" aria-label="Ticket timeline">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-xs font-semibold uppercase tracking-wide" style={{ color: "var(--m-text-muted)" }}>
          Timeline
        </h2>
        <div className="flex flex-wrap gap-1" role="group" aria-label="Filter by kind">
          {(
            [
              ["all", "All"],
              ["notes", "Notes"],
              ["events", "Events"],
              ["time", "Time"],
              ["email", "Email"],
            ] as const
          ).map(([value, label]) => (
            <button
              key={value}
              type="button"
              className="rounded-[var(--m-radius-container)] border px-2 py-0.5 text-[11px] transition-opacity duration-100"
              style={{
                borderColor: kindFilter === value ? "var(--m-accent)" : "var(--m-border)",
                color: kindFilter === value ? "var(--m-accent-text)" : "var(--m-text-muted)",
                opacity: kindFilter === value ? 1 : 0.85,
              }}
              data-testid={`timeline-filter-${value}`}
              aria-pressed={kindFilter === value}
              onClick={() => setKindFilter(value)}
            >
              {label}
            </button>
          ))}
        </div>
        <div className="flex flex-wrap gap-1" role="group" aria-label="Filter by visibility">
          {(
            [
              ["all", "Any visibility"],
              ["internal", "Internal"],
              ["client_visible", "Client-visible"],
            ] as const
          ).map(([value, label]) => (
            <button
              key={value}
              type="button"
              className="rounded-[var(--m-radius-container)] border px-2 py-0.5 text-[11px] transition-opacity duration-100"
              style={{
                borderColor: visFilter === value ? "var(--m-accent)" : "var(--m-border)",
                color: visFilter === value ? "var(--m-accent-text)" : "var(--m-text-muted)",
                opacity: visFilter === value ? 1 : 0.85,
              }}
              data-testid={`timeline-visibility-${value}`}
              aria-pressed={visFilter === value}
              onClick={() => setVisFilter(value)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      <TypedEmailGap emailCount={emails === null ? null : (emails.length ?? 0)} />

      {loadError !== null && (
        <p className="text-xs" style={{ color: "var(--m-status-danger-fg)" }} role="alert">{loadError}</p>
      )}
      {events === null && entries === null ? (
        <Spinner />
      ) : (
        <ol className="grid gap-1.5">
          {filtered.map((row) => (
            <li
              key={row.id}
              className="grid gap-0.5 rounded-[var(--m-radius-container)] border p-2 text-xs"
              style={{ borderColor: "var(--m-border)" }}
              data-testid={`timeline-row-${row.kind}`}
            >
              <div className="flex flex-wrap items-center gap-2">
                {row.badge !== null && row.badge !== undefined && (
                  <Badge tone={row.badgeTone ?? "neutral"}>{row.badge}</Badge>
                )}
                {row.parentId != null && (
                  <span
                    className="text-[11px]"
                    style={{ color: "var(--m-text-muted)" }}
                    title="Reply within this ticket's thread"
                  >
                    ↳ reply
                  </span>
                )}
                <span className="font-medium">{row.title}</span>
                <LocalTime
                  className="ml-auto"
                  style={{ color: "var(--m-text-muted)" }}
                  value={row.at}
                  kind="datetime"
                />
              </div>
              {row.meta != null && row.meta !== "" && (
                <p className="text-[11px]" style={{ color: "var(--m-text-muted)" }}>
                  {row.meta}
                </p>
              )}
              {row.detail != null && row.detail !== "" && (
                <p className="whitespace-pre-wrap" style={{ color: "var(--m-text-secondary)" }}>
                  {row.detail}
                </p>
              )}
            </li>
          ))}
          {filtered.length === 0 && (
            <li className="px-2 py-1 text-xs" style={{ color: "var(--m-text-muted)" }}>
              No activity matches the current filters.
            </li>
          )}
        </ol>
      )}
    </section>
  );
}

/**
 * Typed state for the email legs of the timeline: with the lane-6 read
 * endpoint (`GET /api/tickets/{id}/emails`) the rows render live; when the
 * read fails or a ticket genuinely has no ledger rows, say so explicitly —
 * never fake data.
 */
function TypedEmailGap({ emailCount }: { emailCount: number | null }): ReactNode {
  if (emailCount !== null && emailCount > 0) return null;
  const message =
    emailCount === null
      ? "Email in/out rows are not available yet — the per-ticket email read could not be loaded."
      : "No email in/out rows yet — nothing has been sent to or received from this ticket's mailbox.";
  return (
    <p
      className="rounded-[var(--m-radius-container)] border border-dashed px-2 py-1.5 text-[11px]"
      style={{ borderColor: "var(--m-border)", color: "var(--m-text-muted)" }}
      data-testid="timeline-email-gap"
    >
      {message}
    </p>
  );
}
