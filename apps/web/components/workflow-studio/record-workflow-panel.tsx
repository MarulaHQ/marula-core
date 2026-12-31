"use client";

import { Badge, Button } from "@marula-core/ui";
import Link from "next/link";
import { useCallback, useEffect, useRef, useState } from "react";
import { useAuth } from "../../lib/api";
import {
  listApplicableWorkflows,
  listWorkflowTasks,
  runWorkflowDocument,
  type ApplicableWorkflowView,
  type WorkflowTaskView,
} from "../../lib/workflow-canvas/api";

/**
 * Compact Workflows / Tasks panel for record pages (issue 539).
 * Lists applicable enabled workflows and this record's workflow tasks, and
 * offers Run now for manual workflows. It never crowds the record: a single
 * collapsed summary is enough when there is nothing to show.
 */
export function RecordWorkflowPanel({
  subjectKind,
  subjectId,
  className,
}: {
  subjectKind: "ticket" | "client" | "asset" | "invoice" | "contract" | "user" | "organization";
  subjectId?: string;
  className?: string;
}) {
  const [workflows, setWorkflows] = useState<ApplicableWorkflowView[] | null>(null);
  const [tasks, setTasks] = useState<WorkflowTaskView[]>([]);
  const auth = useAuth();
  const canRun = auth.me?.permissions.includes("admin:edit") ?? false;
  const [error, setError] = useState<string | null>(null);
  const [busyIds, setBusyIds] = useState<Set<string>>(new Set());
  const [ranId, setRanId] = useState<string | null>(null);
  const requestSeq = useRef(0);

  const load = useCallback(async () => {
    if (!subjectId && subjectKind !== "organization") {
      setWorkflows(null);
      setTasks([]);
      setError(null);
      return;
    }
    const seq = ++requestSeq.current;
    try {
      const [w, t] = await Promise.all([
        listApplicableWorkflows(subjectKind, subjectId ?? ""),
        listWorkflowTasks({ subject_kind: subjectKind, subject_id: subjectId, history: true }),
      ]);
      if (seq !== requestSeq.current) return;
      setWorkflows(w);
      setTasks(t.tasks);
      setError(null);
    } catch (e) {
      if (seq !== requestSeq.current) return;
      setWorkflows([]);
      setTasks([]);
      setError(e instanceof Error ? e.message : "Could not load workflows.");
    }
  }, [subjectKind, subjectId]);

  useEffect(() => {
    requestSeq.current += 1;
    setWorkflows(null);
    setTasks([]);
    setError(null);
    setRanId(null);
    void load();
  }, [load]);

  if (workflows === null && tasks.length === 0 && !error) return null;

  const run = async (workflow: ApplicableWorkflowView) => {
    if (busyIds.has(workflow.id)) return;
    const seq = requestSeq.current;
    setBusyIds((current) => new Set(current).add(workflow.id));
    setError(null);
    try {
      await runWorkflowDocument(workflow.id, { subject_kind: subjectKind, subject_id: subjectId });
      if (seq !== requestSeq.current) return;
      setRanId(workflow.id);
      await load();
    } catch (e) {
      if (seq !== requestSeq.current) return;
      setError(e instanceof Error ? e.message : "Could not start the workflow.");
    } finally {
      setBusyIds((current) => {
        if (!current.has(workflow.id)) return current;
        const next = new Set(current);
        next.delete(workflow.id);
        return next;
      });
    }
  };

  const applicable = workflows ?? [];
  if (applicable.length === 0 && tasks.length === 0 && !error) return null;

  return (
    <section
      aria-label="Workflows and tasks"
      className={className}
      style={{
        border: "1px solid var(--m-border)",
        borderRadius: 12,
        background: "var(--m-surface)",
        padding: 12,
        fontSize: 12,
        display: "grid",
        gap: 8,
      }}
    >
      <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
        <strong style={{ fontSize: 13 }}>Workflows &amp; tasks</strong>
        <span style={{ flex: 1 }} />
        <Link href="/automations" style={{ color: "var(--m-primary)" }}>
          Open studio
        </Link>
      </div>
      {error ? (
        <span role="alert" style={{ color: "var(--m-danger)" }}>
          {error}
        </span>
      ) : null}
      {applicable.length > 0 ? (
        <div style={{ display: "grid", gap: 6, maxHeight: 180, overflowY: "auto", paddingRight: 4 }}>
          {applicable.map((w) => (
            <div key={w.id} style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <Link href={`/automations/canvas?rule=${encodeURIComponent(w.id)}`} style={{ color: "var(--m-text)", fontWeight: 500 }}>
                {w.name}
              </Link>
              <Badge tone={w.uses_ai ? "warning" : "neutral"}>
                {w.uses_ai ? "AI-assisted" : "Deterministic"}
              </Badge>
              <span style={{ color: "var(--m-text-muted)" }}>{w.trigger_event}</span>
              {w.trigger_event === "trigger.manual" ? (
                canRun ? (
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={busyIds.has(w.id)}
                    onClick={() => void run(w)}
                  >
                    {busyIds.has(w.id) ? "Starting…" : ranId === w.id ? "Started" : "Run now"}
                  </Button>
                ) : (
                  <span style={{ color: "var(--m-text-muted)" }} title="Starting a workflow requires Admin edit permission">
                    Needs Admin edit permission
                  </span>
                )
              ) : null}
            </div>
          ))}
        </div>
      ) : null}
      {tasks.length > 0 ? (
        <div style={{ display: "grid", gap: 4, maxHeight: 170, overflowY: "auto", paddingRight: 4 }}>
          {tasks.slice(0, 5).map((t) => (
            <div key={t.id} style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <span style={{ fontWeight: 500 }}>{t.title}</span>
              <Badge tone={t.status === "open" && t.overdue ? "danger" : "neutral"}>
                {t.status === "open" && t.overdue ? "Overdue" : t.status}
              </Badge>
              <Link href={`/automations/runs/${encodeURIComponent(t.run_id)}`} style={{ color: "var(--m-primary)" }}>
                Run
              </Link>
            </div>
          ))}
          <Link href="/automations/tasks" style={{ color: "var(--m-primary)" }}>
            Open My tasks
          </Link>
        </div>
      ) : null}
    </section>
  );
}
