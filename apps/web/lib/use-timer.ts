// Timer read-model for the docked bar and Today strip.
//
// Purpose: one hook owning the caller's working set (running first),
// live-reconciled off the org-wide SSE stream — every `timer.*` event
// triggers a REST refetch so the server stays the single source of truth
// (§4.4: render optimistically, reconcile via snapshot + events). The
// stream owns reconnection. A 1s local ticker derives display elapsed from
// the SERVER-recorded segments; drift self-corrects on every event or
// refetch.
//
// Non-purpose: no mutations — components POST start/pause/resume/stop via
// the SDK and call `refresh()`; no notification concerns (use-notifications
// owns its own subscription).
"use client";

import { api, useAuth } from "./api";
import { instantRuntime } from "./instant/runtime";
import {
  cachedBootstrapEventsCursor,
  cachedBootstrapSnapshotStartedAt,
  nextSnapshotOrder,
} from "./workspace-bootstrap";
import type { components } from "@marula-core/sdk";
import { useCallback, useEffect, useRef, useState } from "react";

export type TimerSession = components["schemas"]["TimerSession"];

function segmentElapsed(
  s: { started_at: string; ended_at?: string | null },
  nowMs: number,
): number {
  const start = new Date(s.started_at).getTime();
  const end = s.ended_at != null ? new Date(s.ended_at).getTime() : nowMs;
  return Math.max(0, Math.floor((end - start) / 1000));
}

/// Elapsed seconds for a session at time `nowMs` (server segments only).
export function sessionElapsedSecs(session: TimerSession, nowMs: number): number {
  return (session.segments ?? []).reduce(
    (total, seg) => total + segmentElapsed(seg, nowMs),
    0,
  );
}

export function formatElapsed(totalSecs: number): string {
  const h = Math.floor(totalSecs / 3600);
  const m = Math.floor((totalSecs % 3600) / 60);
  const s = totalSecs % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(h)}:${pad(m)}:${pad(s)}`;
}

/// The latest recorded pause/switch reason on a session, if any.
export function lastSegmentReason(session: TimerSession): string | null {
  const ended = (session.segments ?? []).filter((seg) => seg.ended_at != null);
  const last = ended[ended.length - 1];
  return last?.reason ?? last?.end_kind ?? null;
}

// One working set per tab: the dock, Today and the ticket workbench all read
// and reconcile the same timer sessions. Sharing the reconciled set keeps a
// later mount from seeding itself with the cold-load bootstrap snapshot after
// another surface already started or refreshed a timer.
let sharedSessions: TimerSession[] | null = null;
let lastReconciledBootstrapTimer: string | null = null;
// Request ordering for both publication paths: working-set refreshes and
// bootstrap snapshots share one monotonic request-order boundary, so a delayed
// older response from either side cannot overwrite a newer reconciliation.
let refreshSequence = 0;
let lastPublishedOrder = 0;
let sessionGeneration = 0;
const sessionListeners = new Set<(sessions: TimerSession[] | null) => void>();

function publishSessions(next: TimerSession[] | null): void {
  sharedSessions = next;
  for (const fn of [...sessionListeners]) fn(next);
}

/** Suite seam: drop the shared working set between tests. */
export function __resetTimerCacheForTests(): void {
  sharedSessions = null;
  lastReconciledBootstrapTimer = null;
  refreshSequence = 0;
  lastPublishedOrder = 0;
  sessionGeneration = 0;
  sessionListeners.clear();
}

export function useTimer() {
  const auth = useAuth();
  const bootstrap = auth.bootstrap;
  const [sessions, setSessions] = useState<TimerSession[] | null>(() => sharedSessions);
  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    sessionListeners.add(setSessions);
    return () => {
      sessionListeners.delete(setSessions);
    };
  }, []);

  const refresh = useCallback(async () => {
    const startedAt = nextSnapshotOrder();
    const sequence = ++refreshSequence;
    const generation = sessionGeneration;
    const ws = await api.api.GET("/api/v1/timers/working-set");
    if (!ws.data) return;
    if (sequence !== refreshSequence) return;
    if (generation !== sessionGeneration) return;
    if (startedAt < lastPublishedOrder) return;
    lastPublishedOrder = startedAt;
    publishSessions(ws.data);
  }, []);

  useEffect(() => {
    if (auth.status === "anonymous") {
      // Invalidate pending working-set reads so a response completing after
      // logout cannot repopulate the shared set.
      sessionGeneration += 1;
      lastReconciledBootstrapTimer = null;
      lastPublishedOrder = 0;
      if (sharedSessions !== null) publishSessions(null);
      return;
    }
    if (auth.status !== "authed") return;
    if (bootstrap !== null) {
      // The shell snapshot carries the caller's recent working sessions. A
      // refresh that actually moved working_timer publishes the new snapshot;
      // an unrelated bootstrap replacement (profile save, counter refresh)
      // leaves the shared reconciled set alone. A snapshot whose request
      // started before the latest working-set refresh may have read the old
      // timer state (e.g. before a stop), so it must not overwrite that newer
      // reconciliation.
      const timerJson = JSON.stringify(bootstrap.working_timer ?? []);
      const snapshotStartedAt = cachedBootstrapSnapshotStartedAt();
      const olderThanPublished =
        snapshotStartedAt !== null && snapshotStartedAt <= lastPublishedOrder;
      if (
        !olderThanPublished &&
        (sharedSessions === null || timerJson !== lastReconciledBootstrapTimer)
      ) {
        lastReconciledBootstrapTimer = timerJson;
        if (snapshotStartedAt !== null) lastPublishedOrder = snapshotStartedAt;
        publishSessions(bootstrap.working_timer as TimerSession[]);
      }
      return;
    }
    if (sharedSessions === null) void refresh();
  }, [auth.status, bootstrap, refresh]);

  // Live leg: the stream delivers this caller's own timer.* frames (the server
  // filters a per-user frame to its recipient), and the check against
  // `me.user_id` is the assertion that the contract held. Each one reconciles
  // the working set by refetch: the frame is identity-only — it says which
  // session moved, not what the session now holds — so a refetch is the only
  // honest update, and the server stays the single source of truth (§4.4).
  // The stream owns reconnection and gap replay.
  const runtime = instantRuntime();
  const skipOpeningRefresh = useRef(true);
  const hasBootstrap = useRef(bootstrap !== null);
  hasBootstrap.current = bootstrap !== null;
  useEffect(() => {
    if (auth.status !== "authed" || !auth.me) return;
    const meId = auth.me.user_id;
    const offEvents = runtime.bus.subscribe((event) => {
      if (!event.type.startsWith("timer.")) return;
      if (event.recipient_user_id !== meId) return;
      void refresh();
    });
    const offStatus = runtime.stream.onStatus((status) => {
      if (status !== "open") return;
      if (skipOpeningRefresh.current) {
        skipOpeningRefresh.current = false;
        // A bootstrap snapshot with an events cursor replays the gap before
        // live frames; without a usable cursor the first open must reconcile.
        if (hasBootstrap.current && cachedBootstrapEventsCursor() !== null) return;
      }
      void refresh();
    });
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

  // Display ticker: only while something is running.
  const sessionList = Array.isArray(sessions) ? sessions : [];
  const running = sessionList.find((s) => s.stopped_at === null) ?? null;
  useEffect(() => {
    if (running === null) return;
    const t = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(t);
  }, [running !== null]); // eslint-disable-line react-hooks/exhaustive-deps

  return {
    sessions: sessionList,
    active: running,
    nowMs,
    refresh,
  };
}
