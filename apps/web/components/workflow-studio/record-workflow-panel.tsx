"use client";

import { Badge, Button } from "@marula-core/ui";
import Link from "next/link";
import { useCallback, useEffect, useRef, useState } from "react";
import { useAuth } from "../../lib/api";
import {
  listApplicableWorkflows,
  listWorkflowTasks,
  runWorkflowDocument,
  type ApplicableWorkflowInput,
  type ApplicableWorkflowView,
  type WorkflowTaskView,
} from "../../lib/workflow-canvas/api";

/**
 * Compact Workflows / Tasks panel for record pages (issue 539).
 * Lists applicable enabled workflows and this record's workflow tasks, and
 * offers Run now for any applicable workflow a manual start is allowed to
 * run (event and schedule workflow documents remain manually runnable). It
 * never crowds the record: a single collapsed summary is enough when there
 * is nothing to show.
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
  const [inputOpenId, setInputOpenId] = useState<string | null>(null);
  const [inputValues, setInputValues] = useState<Record<string, Record<string, string>>>({});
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
    setInputOpenId(null);
    setInputValues({});
    void load();
  }, [load]);

  if (workflows === null && tasks.length === 0 && !error) return null;

  const workflowInputs = (workflow: ApplicableWorkflowView) => workflow.inputs ?? [];

  const run = async (workflow: ApplicableWorkflowView, inputs?: Record<string, unknown>) => {
    if (busyIds.has(workflow.id)) return;
    const seq = requestSeq.current;
    setBusyIds((current) => new Set(current).add(workflow.id));
    setError(null);
    try {
      await runWorkflowDocument(workflow.id, {
        subject_kind: subjectKind,
        subject_id: subjectId,
        ...(inputs && Object.keys(inputs).length > 0 ? { inputs } : {}),
      });
      if (seq !== requestSeq.current) return;
      setRanId(workflow.id);
      setInputOpenId(null);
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

  const startWithInputs = (workflow: ApplicableWorkflowView, inputs: ApplicableWorkflowInput[]) => {
    const raw = inputValues[workflow.id] ?? {};
    const values: Record<string, unknown> = {};
    for (const input of inputs) {
      const text = (raw[input.key] ?? "").trim();
      if (text === "") {
        if (input.required && (input.default === undefined || input.default === null)) {
          setError(`Input "${input.label ?? input.key}" is required.`);
          return;
        }
        continue;
      }
      if (input.type === "number") {
        const parsed = Number(text);
        if (!Number.isFinite(parsed)) {
          setError(`Input "${input.label ?? input.key}" must be a number.`);
          return;
        }
        values[input.key] = parsed;
      } else if (input.type === "boolean") {
        if (text !== "true" && text !== "false") {
          setError(`Input "${input.label ?? input.key}" must be true or false.`);
          return;
        }
        values[input.key] = text === "true";
      } else {
        values[input.key] = text;
      }
    }
    void run(workflow, values);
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
        <div style={{ display: "grid", gap: 6, maxHeight: "min(180px, 24vh)", overflowY: "auto", paddingRight: 4 }}>
          {applicable.map((w) => (
            <div key={w.id} style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <Link href={`/automations/canvas?rule=${encodeURIComponent(w.id)}`} style={{ color: "var(--m-text)", fontWeight: 500 }}>
                {w.name}
              </Link>
              <Badge tone={w.uses_ai ? "warning" : "neutral"}>
                {w.uses_ai ? "AI-assisted" : "Deterministic"}
              </Badge>
              <span style={{ color: "var(--m-text-muted)" }}>{w.trigger_event}</span>
              {canRun ? (
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={busyIds.has(w.id)}
                  aria-expanded={
                    workflowInputs(w).length > 0 ? inputOpenId === w.id : undefined
                  }
                  onClick={() => {
                    if (workflowInputs(w).length > 0) {
                      setError(null);
                      setInputOpenId((current) => (current === w.id ? null : w.id));
                      return;
                    }
                    void run(w);
                  }}
                >
                  {busyIds.has(w.id) ? "Starting…" : ranId === w.id ? "Started" : "Run now"}
                </Button>
              ) : w.trigger_event === "trigger.manual" ? (
                <span style={{ color: "var(--m-text-muted)" }} title="Starting a workflow requires Admin edit permission">
                  Needs Admin edit permission
                </span>
              ) : null}
              {canRun &&
              inputOpenId === w.id &&
              workflowInputs(w).length > 0 ? (
                <div
                  style={{
                    display: "grid",
                    gap: 6,
                    flexBasis: "100%",
                    padding: "6px 8px",
                    border: "1px solid var(--m-border)",
                    borderRadius: 8,
                    background: "var(--m-surface-2)",
                  }}
                >
                  {workflowInputs(w).map((input) => {
                    const fieldId = `wf-run-input-${w.id}-${input.key}`;
                    const raw = inputValues[w.id]?.[input.key] ?? "";
                    const setRaw = (value: string) =>
                      setInputValues((prev) => ({
                        ...prev,
                        [w.id]: { ...(prev[w.id] ?? {}), [input.key]: value },
                      }));
                    const common = {
                      id: fieldId,
                      "aria-required": input.required ? true : undefined,
                      style: {
                        height: 30,
                        border: "1px solid var(--m-input)",
                        borderRadius: 6,
                        background: "var(--m-surface)",
                        color: "var(--m-text)",
                        padding: "0 8px",
                      } as const,
                    };
                    return (
                      <label key={input.key} htmlFor={fieldId} style={{ display: "grid", gap: 2, fontSize: 12 }}>
                        {input.label ?? input.key}
                        {input.required ? " *" : " (optional)"}
                        {input.description ? (
                          <span style={{ color: "var(--m-text-muted)" }}>{input.description}</span>
                        ) : null}
                        {input.type === "select" || input.type === "boolean" ? (
                          <select
                            {...common}
                            value={raw}
                            onChange={(e) => setRaw(e.target.value)}
                          >
                            <option value="">Choose…</option>
                            {(input.type === "boolean"
                              ? [
                                  { value: "true", label: "Yes" },
                                  { value: "false", label: "No" },
                                ]
                              : (input.options ?? []).map((option) => ({
                                  value: option,
                                  label: option,
                                }))
                            ).map((option) => (
                              <option key={option.value} value={option.value}>
                                {option.label}
                              </option>
                            ))}
                          </select>
                        ) : input.type === "long_text" ? (
                          <textarea
                            {...common}
                            rows={2}
                            value={raw}
                            onChange={(e) => setRaw(e.target.value)}
                          />
                        ) : (
                          <input
                            {...common}
                            type={
                              input.type === "number"
                                ? "number"
                                : input.type === "date"
                                  ? "date"
                                  : "text"
                            }
                            value={raw}
                            onChange={(e) => setRaw(e.target.value)}
                          />
                        )}
                      </label>
                    );
                  })}
                  <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                    <Button
                      variant="primary"
                      size="sm"
                      disabled={busyIds.has(w.id)}
                      data-testid={`workflow-run-submit-${w.id}`}
                      onClick={() => startWithInputs(w, workflowInputs(w))}
                    >
                      {busyIds.has(w.id) ? "Starting…" : "Start run"}
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={busyIds.has(w.id)}
                      onClick={() => setInputOpenId(null)}
                    >
                      Cancel
                    </Button>
                  </div>
                </div>
              ) : null}
            </div>
          ))}
        </div>
      ) : null}
      {tasks.length > 0 ? (
        <div style={{ display: "grid", gap: 4, maxHeight: "min(170px, 22vh)", overflowY: "auto", paddingRight: 4 }}>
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
