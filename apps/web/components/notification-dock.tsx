// Notification dock — the bell + grouped inbox panel.
//
// Purpose: unread badge on the app header, a grouped (Today / Yesterday /
// Earlier) inbox list, per-item mark-read with deep-link to the ticket,
// bulk "mark all read", and an entry point to the preferences screen.
//
// Non-purpose: no toasts, no notification creation, no preference editing
// here — settings live at /settings/notifications.
"use client";

import { Button } from "@marula-core/ui";
import { Icon, IconButton } from "@marula-core/ui/kit";
import { useRouter } from "next/navigation";
import { useEffect, useRef, useState } from "react";
import { kindLabel, useNotifications, type NotificationItem } from "../lib/use-notifications";
import { requestFocus } from "../lib/popout/window-bus";
import { routeMarulaLink } from "../lib/desktop/windows";
import { NavCounter } from "./shell/nav-counter";

function relativeTime(iso: string): string {
  const diffMs = Date.now() - new Date(iso).getTime();
  const mins = Math.floor(diffMs / 60000);
  if (mins < 1) return "just now";
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  return `${Math.floor(hours / 24)}d ago`;
}

function dayBucket(iso: string): string {
  const d = new Date(iso);
  const now = new Date();
  const startOf = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const deltaDays = Math.round((startOf(now) - startOf(d)) / 86400000);
  if (deltaDays <= 0) return "Today";
  if (deltaDays === 1) return "Yesterday";
  return "Earlier";
}

const BUCKET_ORDER = ["Today", "Yesterday", "Earlier"];

function BellIcon() {
  return <Icon name="bell" size={16} />;
}

function NotificationRow({
  item,
  onOpen,
}: {
  item: NotificationItem;
  onOpen: (item: NotificationItem) => void;
}) {
  const unread = item.read_at === null;
  return (
    <button
      type="button"
      onClick={() => onOpen(item)}
      className="w-full text-left px-3 py-2.5 flex gap-2.5 items-start border-b transition-colors last:border-b-0 hover:bg-[var(--m-canvas-light)]"
      style={{ borderColor: "var(--m-border)" }}
    >
      <span
        aria-hidden="true"
        className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full"
        style={{ background: unread ? "var(--m-accent)" : "transparent" }}
      />
      <span className="min-w-0 flex-1">
        <span className="flex items-baseline justify-between gap-2">
          <span
            className="text-[13px] truncate"
            style={{ color: "var(--m-text)", fontWeight: unread ? 600 : 400 }}
          >
            {item.title}
          </span>
          <span className="text-[11px] shrink-0" style={{ color: "var(--m-text-muted)" }}>
            {relativeTime(item.created_at)}
          </span>
        </span>
        {item.body ? (
          <span
            className="block text-[12px] mt-0.5 line-clamp-2"
            style={{ color: "var(--m-text-secondary)" }}
          >
            {kindLabel(item.kind)} · {item.body}
          </span>
        ) : (
          <span className="block text-[12px] mt-0.5" style={{ color: "var(--m-text-secondary)" }}>
            {kindLabel(item.kind)}
          </span>
        )}
      </span>
    </button>
  );
}

export function NotificationDock() {
  const router = useRouter();
  const {
    unread,
    items,
    nextCursor,
    loading,
    inboxLoaded,
    inboxError,
    loadInbox,
    markRead,
    markAllRead,
    loadMore,
  } = useNotifications();
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);

  // The inbox page loads lazily on first open; the badge already came from
  // the shell bootstrap snapshot.
  useEffect(() => {
    if (open) void loadInbox();
  }, [open, loadInbox]);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const openItem = (item: NotificationItem) => {
    void markRead([item.id]);
    setOpen(false);
    // Missing-time nudges land on Today with the quick-log dialog open;
    // everything else deep-links to its ticket.
    if (item.kind === "missing_time") {
      router.push("/today?log=1");
      return;
    }
    if (item.ticket_id) {
      const path = `/tickets/${item.ticket_id}`;
      // Wave 38 dock routing: if another window already shows this entity,
      // FOCUS it there — never duplicate navigation (or toasts) in two
      // windows at once. Falls back to in-window navigation.
      if (requestFocus(path)) return;
      // Desktop fleet (lane 2): ask the shell to open-or-focus the ticket
      // ROLE window; when the shell declines (plain web), navigate here.
      void routeMarulaLink(`marula://ticket/${item.ticket_id}`).then(
        (routed) => {
          if (routed === null) router.push(path);
        },
      );
    }
  };

  // Pre-guard the map/filter: the dock can mount and open before the
  // notification read model resolves, and any non-array `items` (or a
  // non-integer unread badge) must render as empty state, never crash.
  const safeItems = Array.isArray(items) ? items : [];
  const safeUnread = typeof unread === "number" && unread > 0 ? unread : 0;
  const groups = BUCKET_ORDER.map((label) => ({
    label,
    rows: safeItems.filter((n) => n !== null && dayBucket(n.created_at) === label),
  })).filter((g) => g.rows.length > 0);

  return (
    <div ref={rootRef} className="relative">
      {/*
        The bell is a 40px bordered square like its neighbours in the dock
        cluster, and the unread count rides the corner rather than sitting
        beside the glyph: a badge in the flow shifts the bell sideways the
        moment a notification arrives, so the control moves under the pointer.
        The chip is aria-hidden; the count reaches a screen reader through the
        button's name.
      */}
      <IconButton
        aria-label={`Notifications${safeUnread > 0 ? ` (${safeUnread} unread)` : ""}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <BellIcon />
        <NavCounter count={safeUnread} className="absolute -right-1 -top-1" />
      </IconButton>

      {open && (
        <div
          role="dialog"
          aria-label="Notifications"
          className="absolute right-0 top-full mt-2 w-[360px] max-w-[calc(100vw-24px)] rounded-lg border shadow-mc z-50 overflow-hidden"
          style={{
            background: "var(--m-surface)",
            borderColor: "var(--m-border)",
          }}
        >
          <div
            className="flex items-center justify-between px-3 h-10 border-b"
            style={{ borderColor: "var(--m-border)" }}
          >
            <span className="text-[13px] font-semibold" style={{ color: "var(--m-text)" }}>
              Notifications
            </span>
            <div className="flex items-center gap-1">
              {safeUnread > 0 && (
                <Button variant="ghost" size="sm" onClick={() => void markAllRead()}>
                  Mark all read
                </Button>
              )}
            </div>
          </div>

          <div className="max-h-[420px] overflow-y-auto">
            {!inboxLoaded ? (
              inboxError && !loading ? (
                <div role="status" className="px-3 py-8 text-center">
                  <p className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
                    Couldn&apos;t load notifications.
                  </p>
                  <Button variant="secondary" size="sm" onClick={() => void loadInbox()}>
                    Retry
                  </Button>
                </div>
              ) : (
                <p
                  role="status"
                  className="px-3 py-8 text-center text-[13px]"
                  style={{ color: "var(--m-text-muted)" }}
                >
                  Loading notifications…
                </p>
              )
            ) : groups.length === 0 ? (
              <p className="px-3 py-8 text-center text-[13px]" style={{ color: "var(--m-text-muted)" }}>
                You&apos;re all caught up.
              </p>
            ) : (
              groups.map((group) => (
                <div key={group.label}>
                  <div
                    className="px-3 py-1.5 text-[11px] font-medium uppercase tracking-wide border-b"
                    style={{
                      color: "var(--m-text-muted)",
                      background: "var(--m-canvas)",
                      borderColor: "var(--m-border)",
                    }}
                  >
                    {group.label}
                  </div>
                  {group.rows.map((item) => (
                    <NotificationRow key={item.id} item={item} onOpen={openItem} />
                  ))}
                </div>
              ))
            )}
            {nextCursor && (
              <div className="p-2 text-center">
                <Button variant="secondary" size="sm" disabled={loading} onClick={() => void loadMore()}>
                  Load older
                </Button>
              </div>
            )}
          </div>

          <div
            className="border-t px-3 py-2 text-center"
            style={{ borderColor: "var(--m-border)" }}
          >
            <Button variant="ghost" size="sm" onClick={() => router.push("/settings/notifications")}>
              Notification settings
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
