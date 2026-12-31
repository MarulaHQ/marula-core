"use client";

import { Badge, Button, EmptyState, Spinner, SurfaceHeader } from "@marula-core/ui";
import Link from "next/link";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { PageFrame } from "../../../components/knowledge/ledger";
import { WorkflowStudioNav } from "../../../components/workflow-studio/studio-nav";
import { useRequireAuth } from "../../../lib/api";
import {
  completeWorkflowTask,
  listWorkflowTasks,
  waiveWorkflowTask,
  type WorkflowTaskView,
} from "../../../lib/workflow-canvas/api";

function subjectHref(task: WorkflowTaskView): string | null {
  if (!task.subject_id || !task.subject_kind) return null;
  switch (task.subject_kind) {
    case "ticket":
      return `/tickets/${encodeURIComponent(task.subject_id)}`;
    case "client":
      return `/clients/${encodeURIComponent(task.subject_id)}`;
    case "asset":
      return `/assets/${encodeURIComponent(task.subject_id)}`;
    case "invoice":
      return `/billing/${encodeURIComponent(task.subject_id)}`;
    case "contract":
      return `/contracts/${encodeURIComponent(task.subject_id)}`;
    case "user":
      return "/settings/team";
    default:
      return null;
  }
}

export default function WorkflowTasksPage() {
  const { status } = useRequireAuth();
  const [tasks, setTasks] = useState<WorkflowTaskView[]>([]);
  const [overdue, setOverdue] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [history, setHistory] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [notes, setNotes] = useState<Record<string, string>>({});
  const [waiveReasons, setWaiveReasons] = useState<Record<string, string>>({});
  const [fields, setFields] = useState<Record<string, Record<string, string>>>({});
  const [files, setFiles] = useState<Record<string, string>>({});
  const requestSeq = useRef(0);
  const historyRef = useRef(history);

  useEffect(() => {
    historyRef.current = history;
  }, [history]);

  const load = useCallback(
    async (opts?: { clear?: boolean; history?: boolean }) => {
      const seq = ++requestSeq.current;
      setLoading(true);
      setError(null);
      if (opts?.clear) {
        setTasks([]);
        setOverdue(0);
      }
      try {
        const res = await listWorkflowTasks({ history: opts?.history ?? historyRef.current });
        if (seq !== requestSeq.current) return;
        setTasks(res.tasks);
        setOverdue(res.overdue_count);
      } catch (e) {
        if (seq !== requestSeq.current) return;
        setTasks([]);
        setOverdue(0);
        setError(e instanceof Error ? e.message : "Could not load tasks.");
      } finally {
        if (seq === requestSeq.current) setLoading(false);
      }
    },
    [],
  );

  useEffect(() => {
    if (status === "authed") void load({ clear: true, history });
  }, [status, history, load]);

  const openTasks = useMemo(() => tasks.filter((t) => t.status === "open"), [tasks]);

  const complete = async (task: WorkflowTaskView) => {
    const taskFields = fields[task.id] ?? {};
    const values: Record<string, unknown> = {};
    for (const field of task.form) {
      const raw = taskFields[field.key];
      if (raw === undefined || raw === "") continue;
      const label = field.label ?? field.key;
      if (field.type === "checkbox" || field.type === "boolean") {
        values[field.key] = raw === "true";
      } else if (field.type === "number") {
        const n = Number(raw);
        if (!Number.isFinite(n)) {
          setError(`${label} must be a number.`);
          return;
        }
        values[field.key] = n;
      } else if (field.type === "record") {
        try {
          const parsed = JSON.parse(raw) as unknown;
          if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
            setError(`${label} must be a JSON object such as {"kind":"ticket","id":"…"}.`);
            return;
          }
          values[field.key] = parsed;
        } catch {
          setError(`${label} must be valid JSON such as {"kind":"ticket","id":"…"}.`);
          return;
        }
      } else if (field.type === "attachment") {
        values[field.key] = raw
          .split(",")
          .map((part) => part.trim())
          .filter(Boolean);
      } else {
        values[field.key] = raw;
      }
    }
    const fileList = (files[task.id] ?? "")
      .split(",")
      .map((part) => part.trim())
      .filter(Boolean);
    if ((task.evidence.minAttachments ?? 0) > fileList.length) {
      setError(`This task needs at least ${task.evidence.minAttachments} attachment id(s).`);
      return;
    }
    setBusyId(task.id);
    setError(null);
    try {
      await completeWorkflowTask(task.id, {
        note: notes[task.id] ?? undefined,
        fields: values,
        ...(fileList.length > 0 ? { files: fileList } : {}),
      });
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not complete the task.");
    } finally {
      setBusyId(null);
    }
  };

  const waive = async (task: WorkflowTaskView) => {
    const reason = (waiveReasons[task.id] ?? "").trim();
    if (!reason) {
      setError("A waiver reason is required.");
      return;
    }
    setBusyId(task.id);
    setError(null);
    try {
      await waiveWorkflowTask(task.id, reason);
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not waive the task.");
    } finally {
      setBusyId(null);
    }
  };

  if (status === "loading") {
    return (
      <div style={{ padding: 32 }}>
        <Spinner />
      </div>
    );
  }

  return (
    <PageFrame>
      <div style={{ display: "grid", gap: 16, paddingTop: 20 }}>
        <SurfaceHeader
          title="My tasks"
          meta={
            <Badge tone={overdue > 0 ? "danger" : "neutral"}>
              {openTasks.length} open{overdue > 0 ? ` · ${overdue} overdue` : ""}
            </Badge>
          }
          actions={
            <label className="wf-check" style={{ fontSize: 13 }}>
              <input
                type="checkbox"
                checked={history}
                onChange={(e) => {
                  historyRef.current = e.target.checked;
                  setHistory(e.target.checked);
                }}
              />
              Show completed history
            </label>
          }
        />
        <WorkflowStudioNav />
        <p style={{ margin: 0, fontSize: 13, color: "var(--m-text-secondary)" }}>
          Work assigned to you or your roles by workflows. Complete with evidence, or waive with a
          recorded reason.
        </p>
        {error ? (
          <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
            <p role="alert" style={{ margin: 0, color: "var(--m-danger)", fontSize: 13 }}>
              {error}
            </p>
            <Button variant="secondary" size="sm" data-testid="workflow-tasks-retry" onClick={() => void load()}>
              Retry
            </Button>
          </div>
        ) : null}
        {loading ? <Spinner /> : null}
        {!loading && !error && tasks.length === 0 ? (
          <EmptyState message="Nothing is assigned to you right now." />
        ) : null}
        <div data-testid="workflow-task-list" style={{ display: "grid", gap: 12 }}>
          {!loading && tasks.map((task) => {
            const href = subjectHref(task);
            const overdueTask = task.status === "open" && task.overdue;
            return (
              <article
                key={task.id}
                style={{
                  border: "1px solid var(--m-border)",
                  borderRadius: 12,
                  background: "var(--m-surface)",
                  padding: 14,
                  display: "grid",
                  gap: 8,
                }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                  <strong style={{ fontSize: 15 }}>{task.title}</strong>
                  <Badge tone={overdueTask ? "danger" : "neutral"}>
                    {overdueTask ? "Overdue" : task.status === "open" ? "Open" : task.status}
                  </Badge>
                  {task.due_at ? (
                    <span style={{ fontSize: 12, color: "var(--m-text-muted)" }}>
                      Due {new Date(task.due_at).toLocaleString()}
                    </span>
                  ) : null}
                  {task.subject_kind && task.subject_id ? (
                    href ? (
                      <Link href={href} style={{ fontSize: 12, color: "var(--m-primary)" }}>
                        Open {task.subject_kind}
                      </Link>
                    ) : (
                      <span style={{ fontSize: 12, color: "var(--m-text-muted)" }}>
                        {task.subject_kind} {task.subject_id}
                      </span>
                    )
                  ) : null}
                  {task.rule_id ? (
                    <Link href={`/automations/canvas?rule=${encodeURIComponent(task.rule_id)}`} style={{ fontSize: 12, color: "var(--m-primary)" }}>
                      Workflow
                    </Link>
                  ) : null}
                  <Link href={`/automations/runs/${encodeURIComponent(task.run_id)}`} style={{ fontSize: 12, color: "var(--m-primary)" }}>
                    Run
                  </Link>
                </div>
                {task.instructions ? (
                  <p style={{ margin: 0, fontSize: 13, color: "var(--m-text-secondary)" }}>
                    {task.instructions}
                  </p>
                ) : null}
                {task.checklist.length > 0 ? (
                  <ul style={{ margin: 0, paddingLeft: 20, fontSize: 13 }}>
                    {task.checklist.map((item, i) => (
                      <li key={i}>{item}</li>
                    ))}
                  </ul>
                ) : null}
                {task.status === "open" ? (
                  <>
                    {task.form.length > 0 ? (
                      <div style={{ display: "grid", gap: 6 }}>
                        {task.form.map((f) => {
                          const raw = fields[task.id]?.[f.key] ?? "";
                          const required =
                            Boolean(f.required) ||
                            (task.evidence.requiredFields ?? []).includes(f.key);
                          const setRaw = (value: string) =>
                            setFields((prev) => ({
                              ...prev,
                              [task.id]: { ...(prev[task.id] ?? {}), [f.key]: value },
                            }));
                          const inputStyle = {
                            height: 32,
                            border: "1px solid var(--m-input)",
                            borderRadius: 6,
                            background: "var(--m-surface)",
                            color: "var(--m-text)",
                            padding: "0 8px",
                          } as const;
                          return (
                            <label key={f.key} style={{ fontSize: 12, display: "grid", gap: 2 }}>
                              {f.label ?? f.key}
                              {required ? " *" : ""}
                              {f.options && f.options.length > 0 ? (
                                <select
                                  value={raw}
                                  aria-required={required}
                                  onChange={(e) => setRaw(e.target.value)}
                                  style={inputStyle}
                                >
                                  <option value="">Choose…</option>
                                  {f.options.map((o) => (
                                    <option key={o} value={o}>
                                      {o}
                                    </option>
                                  ))}
                                </select>
                              ) : f.type === "checkbox" || f.type === "boolean" ? (
                                <input
                                  type="checkbox"
                                  aria-required={required}
                                  checked={raw === "true"}
                                  onChange={(e) => setRaw(e.target.checked ? "true" : "false")}
                                />
                              ) : f.type === "long_text" ? (
                                <textarea
                                  className="wf-fi wf-fi-area"
                                  aria-required={required}
                                  placeholder={f.description ?? ""}
                                  value={raw}
                                  onChange={(e) => setRaw(e.target.value)}
                                />
                              ) : (
                                <input
                                  className="wf-fi"
                                  aria-required={required}
                                  type={f.type === "number" ? "number" : f.type === "date" ? "date" : "text"}
                                  placeholder={
                                    f.description ??
                                    (f.type === "record"
                                      ? '{"kind":"ticket","id":"…"}'
                                      : f.type === "attachment"
                                        ? "Attachment UUIDs, comma-separated"
                                        : f.type === "user"
                                          ? "User id"
                                          : "")
                                  }
                                  value={raw}
                                  onChange={(e) => setRaw(e.target.value)}
                                  style={inputStyle}
                                />
                              )}
                            </label>
                          );
                        })}
                      </div>
                    ) : null}
                    <label style={{ fontSize: 12, display: "grid", gap: 2 }}>
                      Completion note
                      {task.evidence.requireNote ? " *" : ""}
                      <textarea
                        className="wf-fi wf-fi-area"
                        aria-required={Boolean(task.evidence.requireNote)}
                        placeholder="What did you do, check or find?"
                        value={notes[task.id] ?? ""}
                        onChange={(e) => setNotes((prev) => ({ ...prev, [task.id]: e.target.value }))}
                      />
                    </label>
                    {(task.evidence.minAttachments ?? 0) > 0 ? (
                      <label style={{ fontSize: 12, display: "grid", gap: 2 }}>
                        Attachment ids (comma-separated, at least {task.evidence.minAttachments})
                        <input
                          className="wf-fi wf-fi-mono"
                          placeholder="Upload id, upload id…"
                          value={files[task.id] ?? ""}
                          onChange={(e) => setFiles((prev) => ({ ...prev, [task.id]: e.target.value }))}
                        />
                      </label>
                    ) : null}
                    <label style={{ fontSize: 12, display: "grid", gap: 2 }}>
                      Waive reason
                      <input
                        className="wf-fi"
                        placeholder="If you are waiving this, say why"
                        value={waiveReasons[task.id] ?? ""}
                        onChange={(e) => setWaiveReasons((prev) => ({ ...prev, [task.id]: e.target.value }))}
                      />
                    </label>
                    <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                      <Button variant="primary" size="sm" disabled={busyId === task.id} onClick={() => void complete(task)}>
                        Complete task
                      </Button>
                      <Button variant="secondary" size="sm" disabled={busyId === task.id} onClick={() => void waive(task)}>
                        Waive
                      </Button>
                    </div>
                  </>
                ) : task.completion_note || task.waiver_reason ? (
                  <p style={{ margin: 0, fontSize: 13, color: "var(--m-text-secondary)" }}>
                    {task.waiver_reason ? `Waived: ${task.waiver_reason}` : `Completed: ${task.completion_note}`}
                  </p>
                ) : null}
              </article>
            );
          })}
        </div>
      </div>
    </PageFrame>
  );
}
