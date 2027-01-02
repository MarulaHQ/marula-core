"use client";

// Incident communications timeline for the incident ticket (issue #418).
// Shows the audience-tagged updates and outbound notice delivery state for a
// ticket that has major-incident member links. Staff-only: the portal never
// mounts this panel and the API withholds internal and in-house notes there.
import { Badge, formatInTimeZone } from "@marula-core/ui";
import { useEffect, useMemo, useState } from "react";
import { api } from "../../lib/api";
import { useTimeFormat } from "../../lib/use-time-format";

interface TicketLinkRow {
  id: string;
  from_ticket_id: string;
  to_ticket_id: string;
  link_type: string;
}

interface LinksResponse {
  from?: TicketLinkRow[];
  to?: TicketLinkRow[];
}

interface CommentMeta {
  kind?: string;
  phase?: string;
  audience?: string;
  delivery_state?: string;
}

interface CommentRow {
  id: string;
  body: string;
  kind: "internal" | "in_house_update" | "client_visible";
  author_id?: string | null;
  created_at: string;
  workflow_meta?: CommentMeta | null;
}

interface EmailRow {
  id: string;
  direction: string;
  subject?: string | null;
  to_addresses?: string[];
  body_text?: string | null;
  created_at: string;
  delivery?: { status: string } | null;
}

type Audience = "internal" | "in_house_update" | "client_visible";

interface Entry {
  id: string;
  at: string;
  audience: Audience;
  label: string;
  body: string;
  meta: string | null;
  delivery: string | null;
}

const AUDIENCE_LABEL: Record<Audience, string> = {
  internal: "Internal",
  in_house_update: "In-house update",
  client_visible: "Client-visible",
};

export function IncidentCommsPanel({ ticketId }: { ticketId: string }) {
  const { timeZone } = useTimeFormat();
  const [hasMembers, setHasMembers] = useState(false);
  const [memberCount, setMemberCount] = useState(0);
  const [comments, setComments] = useState<CommentRow[] | null>(null);
  const [emails, setEmails] = useState<EmailRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setHasMembers(false);
    setMemberCount(0);
    setComments(null);
    setEmails(null);
    setError(null);
    void (async () => {
      const links = await api.api.GET("/api/v1/tickets/{id}/links", {
        params: { path: { id: ticketId } },
      });
      if (cancelled) return;
      const view = (links.data ?? null) as LinksResponse | null;
      const incoming = (view?.to ?? []).filter(
        (link) => link.link_type === "major_incident" && link.to_ticket_id === ticketId,
      );
      if (incoming.length === 0) return;
      setHasMembers(true);
      setMemberCount(incoming.length);
      const [commentRes, emailRes] = await Promise.all([
        api.api.GET("/api/v1/tickets/{id}/comments", { params: { path: { id: ticketId } } }),
        api.api.GET("/api/v1/tickets/{id}/emails", { params: { path: { id: ticketId } } }),
      ]);
      if (cancelled) return;
      if (commentRes.data === undefined) {
        setError("Could not load incident communications.");
        return;
      }
      setComments((commentRes.data ?? []) as CommentRow[]);
      const emailData = (emailRes.data ?? null) as { messages?: EmailRow[] } | null;
      setEmails(emailData?.messages ?? []);
    })().catch(() => {
      if (!cancelled) setHasMembers(false);
    });
    return () => {
      cancelled = true;
    };
  }, [ticketId]);

  const { entries, resolved } = useMemo(() => {
    const list: Entry[] = [];
    let sawResolution = false;
    for (const comment of comments ?? []) {
      const audience: Audience =
        comment.kind === "client_visible"
          ? "client_visible"
          : comment.kind === "in_house_update"
            ? "in_house_update"
            : "internal";
      const meta = comment.workflow_meta ?? null;
      if (meta?.kind === "incident_comms" && meta.phase === "resolution") {
        sawResolution = true;
      }
      const rawDelivery =
        meta?.kind === "incident_comms" && meta.delivery_state
          ? meta.delivery_state
          : null;
      const delivery =
        rawDelivery === null || rawDelivery === "not_requested"
          ? audience === "client_visible" && rawDelivery === "not_requested"
            ? "ticket only"
            : null
          : rawDelivery;
      list.push({
        id: `comment-${comment.id}`,
        at: comment.created_at,
        audience,
        label: AUDIENCE_LABEL[audience],
        body: comment.body,
        meta:
          meta?.kind === "incident_comms" && meta.phase
            ? `incident comms · ${meta.phase}`
            : null,
        delivery,
      });
    }
    for (const email of emails ?? []) {
      if (email.direction !== "outbound") continue;
      const delivery = email.delivery?.status ?? "queued";
      list.push({
        id: `email-${email.id}`,
        at: email.created_at,
        audience: "client_visible",
        label: "Client-visible email",
        body: email.subject ?? "(no subject)",
        meta: (email.to_addresses ?? []).join(", "),
        delivery,
      });
    }
    list.sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0));
    return { entries: list, resolved: sawResolution };
  }, [comments, emails]);

  if (!hasMembers) return null;

  return (
    <section
      aria-label="Incident communications"
      data-testid="incident-comms-panel"
      style={{
        border: "1px solid var(--m-border)",
        borderRadius: 12,
        background: "var(--m-surface)",
        padding: 12,
        fontSize: 12,
        display: "grid",
        gap: 8,
        marginTop: 12,
      }}
    >
      <header style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
        <strong style={{ color: "var(--m-text)", fontSize: 13 }}>Incident communications</strong>
        <Badge tone={resolved ? "success" : "warning"}>{resolved ? "Resolved" : "Active"}</Badge>
        <span style={{ color: "var(--m-text-muted)" }}>
          {memberCount} linked member ticket{memberCount === 1 ? "" : "s"}
        </span>
      </header>
      {error !== null && (
        <p role="alert" style={{ color: "var(--m-status-danger-fg)", margin: 0 }}>
          {error}
        </p>
      )}
      {comments === null && error === null ? (
        <p style={{ color: "var(--m-text-muted)", margin: 0 }}>Loading incident timeline…</p>
      ) : entries.length === 0 ? (
        <p style={{ color: "var(--m-text-muted)", margin: 0 }}>
          No incident communications recorded yet.
        </p>
      ) : (
        <ol style={{ display: "grid", gap: 8, listStyle: "none", margin: 0, padding: 0 }}>
          {entries.map((entry) => (
            <li
              key={entry.id}
              data-testid={`incident-comms-entry-${entry.audience}`}
              style={{
                border: "1px solid var(--m-border)",
                borderRadius: 8,
                padding: 8,
                display: "grid",
                gap: 4,
              }}
            >
              <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                <Badge
                  tone={
                    entry.audience === "client_visible"
                      ? "success"
                      : entry.audience === "in_house_update"
                        ? "warning"
                        : "neutral"
                  }
                >
                  {entry.label}
                </Badge>
                {entry.delivery !== null && (
                  <span data-testid="incident-comms-delivery" style={{ color: "var(--m-text-muted)" }}>
                    Delivery: {entry.delivery}
                  </span>
                )}
                <span style={{ marginLeft: "auto", color: "var(--m-text-muted)" }}>
                  {formatInTimeZone(entry.at, timeZone, "datetime")}
                </span>
              </div>
              <div className="whitespace-pre-wrap text-xs" style={{ color: "var(--m-text-secondary)" }}>
                {entry.body}
              </div>
              {entry.meta !== null && (
                <div className="text-xs" style={{ color: "var(--m-text-muted)" }}>{entry.meta}</div>
              )}
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
