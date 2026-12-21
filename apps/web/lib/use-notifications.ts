// Notification center state for the web app.
//
// Purpose: one hook owning unread badge count, the inbox page (keyset
// cursor), mark-read actions, and the live notification leg off the
// org-wide SSE stream so badges and the dock update without polling. The
// stream reconnects itself and replays the bounded gap; missed events
// self-heal via REST refresh when the stream reopens.
//
// Non-purpose: no preferences editing (settings screen calls the SDK
// directly) and no toast/toast-queue UX — the dock is the only surface.
"use client";

import { api, useAuth } from "./api";
import { instantRuntime } from "./instant/runtime";
import {
  cachedBootstrapEventsCursor,
  cachedBootstrapSnapshotStartedAt,
  nextSnapshotOrder,
} from "./workspace-bootstrap";
import { useCallback, useEffect, useRef, useState } from "react";

export interface NotificationItem {
  id: string;
  kind: string;
  title: string;
  body: string | null;
  ticket_id: string | null;
  read_at: string | null;
  created_at: string;
}

export interface NotificationPage {
  items: NotificationItem[];
  next_cursor: string | null;
}

const KIND_LABELS: Record<string, string> = {
  mention: "Mention",
  assignment: "Assignment",
  sla_risk: "SLA at risk",
  sla_breach: "SLA breach",
  escalation: "Escalation",
  missing_time: "Missing time",
  ticket_update: "Ticket update",
  report_delivery: "Report delivery",
  ai_cap_warn: "AI usage warning",
  secret_rotation: "Secret rotation",
  dedupe_report: "Duplicate report",
  stock_low: "Low stock",
  scan_detection: "Malware quarantine",
};

export function kindLabel(kind: string): string {
  return KIND_LABELS[kind] ?? kind;
}

/** How many created-notification ids the live leg remembers to ignore a
 * re-delivered frame. Frames are at-least-once; the window only has to cover
 * a reconnect replay, not a session. */
const SEEN_CREATED_LIMIT = 200;

export function useNotifications() {
  const auth = useAuth();
  const bootstrap = auth.bootstrap;
  const [unread, setUnread] = useState(0);
  const [items, setItems] = useState<NotificationItem[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [inboxLoaded, setInboxLoaded] = useState(false);
  const [inboxError, setInboxError] = useState(false);
  // Whether the inbox page has ever been requested. A primed shell paints
  // the unread badge from the bootstrap snapshot and keeps the inbox read
  // lazy until the dock opens; event refetches then keep both current.
  const inboxLoadedRef = useRef(false);
  const inboxInFlight = useRef(false);
  const inboxPendingRefresh = useRef(false);
  // The server snapshot that last seeded the badge. Local settings/principal
  // patches preserve `version`; a changed version (or a new principal) is a
  // fresh server snapshot and may reseed, a patch may not.
  const seededBootstrapKey = useRef<string | null>(null);
  // Request-order stamp of the latest badge source (bootstrap snapshot, live
  // event, mark-read, or unread-count read) so a delayed older source cannot
  // overwrite a newer reconciliation.
  const badgeAppliedOrder = useRef(0);
  const unreadSequence = useRef(0);

  const refreshUnread = useCallback(async () => {
    const startedOrder = nextSnapshotOrder();
    const sequence = ++unreadSequence.current;
    badgeAppliedOrder.current = startedOrder;
    try {
      const count = await api.api.GET("/api/v1/notifications/unread-count");
      if (sequence !== unreadSequence.current) return;
      if (badgeAppliedOrder.current !== startedOrder) return;
      if (count.data) setUnread(count.data.count);
    } catch {
      // A failed badge read leaves the last known count in place.
    }
  }, []);

  const refreshInbox = useCallback(async () => {
    if (inboxInFlight.current) {
      // A live frame invalidated the page while the first read was open:
      // drain one more read after it settles.
      inboxPendingRefresh.current = true;
      return;
    }
    inboxInFlight.current = true;
    setLoading(true);
    try {
      do {
        inboxPendingRefresh.current = false;
        setInboxError(false);
        let ok = false;
        try {
          const page = await api.api.GET("/api/v1/notifications", {
            params: { query: { limit: 50 } },
          });
          if (page.data) {
            inboxLoadedRef.current = true;
            setInboxLoaded(true);
            // The inbox read model resolves asynchronously; a malformed/null
            // payload never becomes a non-array here — the dock guards before
            // map/filter, this hook guarantees the invariant at the source.
            setItems(
              Array.isArray(page.data.items) ? (page.data.items as NotificationItem[]) : [],
            );
            setNextCursor(page.data.next_cursor ?? null);
            ok = true;
          }
        } catch {
          // Leave the page unloaded so reopening the dock can retry.
        }
        if (!ok) {
          if (!inboxLoadedRef.current) setInboxError(true);
          break;
        }
      } while (inboxPendingRefresh.current);
    } finally {
      inboxInFlight.current = false;
      setLoading(false);
    }
  }, []);

  const refresh = useCallback(async () => {
    await refreshUnread();
    if (inboxLoadedRef.current) await refreshInbox();
    else if (inboxInFlight.current) inboxPendingRefresh.current = true;
  }, [refreshUnread, refreshInbox]);

  /** Load the inbox page on first dock open (no-op after it has loaded). */
  const loadInbox = useCallback(async () => {
    if (inboxLoadedRef.current) return;
    await refreshInbox();
  }, [refreshInbox]);

  useEffect(() => {
    if (auth.status !== "authed") {
      seededBootstrapKey.current = null;
      unreadSequence.current += 1;
      badgeAppliedOrder.current = 0;
      return;
    }
    if (bootstrap !== null) {
      // The shell snapshot carries the unread count; no cold-load badge or
      // inbox request is needed. Only a new server snapshot reseeds the
      // badge; a settings-only patch keeps the event-reconciled count. A
      // delayed bootstrap whose request started before a newer unread
      // reconciliation must not replace that newer count.
      const primed = bootstrap.counters.unread_notifications;
      const key = `${bootstrap.principal.org_id}:${bootstrap.principal.user_id}:${bootstrap.version}`;
      if (typeof primed === "number" && seededBootstrapKey.current !== key) {
        seededBootstrapKey.current = key;
        const snapshotOrder = cachedBootstrapSnapshotStartedAt();
        if (snapshotOrder === null || snapshotOrder > badgeAppliedOrder.current) {
          badgeAppliedOrder.current = snapshotOrder ?? nextSnapshotOrder();
          setUnread(primed);
        }
      }
      return;
    }
    seededBootstrapKey.current = null;
    void refreshUnread();
    void refreshInbox();
  }, [auth.status, bootstrap, refreshUnread, refreshInbox]);

  // Live leg: the SSE stream delivers this caller's own notification frames,
  // because the server filters a per-user frame to its recipient. The check
  // against `me.user_id` is the assertion that the contract held — never the
  // routing itself.
  //
  // `notification.created` bumps the badge optimistically: the frame reached
  // this connection, so the row is this user's. `notification.read` does not,
  // because it is the caller marking something read and raising the count
  // there would show an unread badge after a read. Both then refetch, and the
  // refetch stays authoritative: it runs after the row committed, so it
  // settles on the same number the bump predicted. A re-delivered frame for a
  // notification already counted is ignored by its `entity_id`, and the seen
  // set is bounded so a long-lived tab does not hoard ids.
  const runtime = instantRuntime();
  const seenCreated = useRef<Set<string>>(new Set());
  // The snapshot's unread count predates the stream's first open, so the
  // opening event is not new information; a reconnect still reconciles.
  const skipOpeningRefresh = useRef(true);
  const hasBootstrap = useRef(bootstrap !== null);
  hasBootstrap.current = bootstrap !== null;
  useEffect(() => {
    if (auth.status !== "authed" || !auth.me) return;
    const meId = auth.me.user_id;
    const offEvents = runtime.bus.subscribe((event) => {
      const created = event.type === "notification.created";
      if (!created && event.type !== "notification.read") return;
      if (event.recipient_user_id !== meId) return;
      if (!created) {
        void refresh();
        return;
      }
      const id = event.entity_id;
      if (id !== null) {
        if (seenCreated.current.has(id)) return;
        seenCreated.current.add(id);
        if (seenCreated.current.size > SEEN_CREATED_LIMIT) {
          const oldest = seenCreated.current.values().next().value;
          if (oldest !== undefined) seenCreated.current.delete(oldest);
        }
      }
      badgeAppliedOrder.current = nextSnapshotOrder();
      setUnread((n) => n + 1);
      void refresh();
    });
    const offStatus = runtime.stream.onStatus((status) => {
      if (status !== "open") return;
      if (skipOpeningRefresh.current) {
        skipOpeningRefresh.current = false;
        // The bootstrap snapshot's event cursor is replayed before live
        // frames on this connection, closing the snapshot-to-subscribe gap.
        // Only without that resume point must the opening count read run.
        if (hasBootstrap.current && cachedBootstrapEventsCursor() !== null) return;
      }
      void refresh();
    });
    // A replay past the server buffer arrives as a `resync` signal rather
    // than frames; reconcile the badge (and loaded inbox) when it starts.
    const offResync = runtime.stream.onResyncing((resyncing) => {
      if (resyncing) void refresh();
    });
    const offScope = runtime.stream.subscribeOrg();
    return () => {
      offEvents();
      offStatus();
      offResync();
      offScope();
    };
  }, [auth.status, auth.me, refresh, runtime]);

  const markRead = useCallback(async (ids: string[]) => {
    if (ids.length === 0) return;
    await api.api.POST("/api/v1/notifications/mark-read", { body: { ids } });
    setItems((prev) =>
      (Array.isArray(prev) ? prev : []).map((n) =>
        ids.includes(n.id) ? { ...n, read_at: n.read_at ?? new Date().toISOString() } : n,
      ),
    );
    badgeAppliedOrder.current = nextSnapshotOrder();
    setUnread((n) => Math.max(0, n - ids.length));
    void refresh();
  }, [refresh]);

  const markAllRead = useCallback(async () => {
    await api.api.POST("/api/v1/notifications/read-all");
    setItems((prev) =>
      (Array.isArray(prev) ? prev : []).map((n) => ({ ...n, read_at: n.read_at ?? new Date().toISOString() })),
    );
    badgeAppliedOrder.current = nextSnapshotOrder();
    setUnread(0);
  }, []);

  const loadMore = useCallback(async () => {
    if (!nextCursor || loading) return;
    setLoading(true);
    try {
      const { data } = await api.api.GET("/api/v1/notifications", {
        params: { query: { limit: 50, cursor: nextCursor } },
      });
      if (data) {
        setItems((prev) => [
          ...(Array.isArray(prev) ? prev : []),
          ...(Array.isArray(data.items) ? (data.items as NotificationItem[]) : []),
        ]);
        setNextCursor(data.next_cursor ?? null);
      }
    } finally {
      setLoading(false);
    }
  }, [nextCursor, loading]);

  return {
    unread,
    items,
    nextCursor,
    loading,
    inboxLoaded,
    inboxError,
    refresh,
    loadInbox,
    markRead,
    markAllRead,
    loadMore,
  };
}
