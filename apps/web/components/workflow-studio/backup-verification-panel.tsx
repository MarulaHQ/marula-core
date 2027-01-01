"use client";
/**
 * Backup verification panel (issue 414).
 *
 * Client-side because it reads the viewer's authenticated history/queue and
 * edits the per-client schedule through the schedule API. Purpose: show one
 * client's backup verification state (last verification, last restore,
 * schedule/config, period history, follow-ups) next to the team queue of
 * due, overdue and failing clients. The panel never records a verification
 * itself — results come from the workflow's human task task recording path.
 * Non-purpose: no AI summary, no vendor backup API, no queue mutation.
 */
import { Badge, Button } from "@marula-core/ui";
import Link from "next/link";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { api, useAuth } from "../../lib/api";
import { LocalTime } from "../local-time";

interface UntypedClient {
  GET(path: string, opts?: unknown): Promise<{ data?: unknown; error?: unknown }>;
  POST(path: string, opts?: unknown): Promise<{ data?: unknown; error?: unknown }>;
  PATCH(path: string, opts?: unknown): Promise<{ data?: unknown; error?: unknown }>;
}

const client = api.api as unknown as UntypedClient;

interface VerificationPeriodView {
  id: string;
  workflow_id: string | null;
  run_id: string | null;
  client_id: string;
  period_key: string;
  slot: string | null;
  due_at: string;
  restore_due: boolean;
  verification_result: "pass" | "fail" | "not_verified" | null;
  verification_notes: string | null;
  verification_evidence: string | null;
  verified_by: string | null;
  verified_at: string | null;
  restore_result: "pass" | "fail" | "not_verified" | null;
  restore_notes: string | null;
  restore_evidence: string | null;
  restore_verified_by: string | null;
  restore_verified_at: string | null;
  created_at: string;
  updated_at: string;
}

interface VerificationFollowupView {
  id: string;
  client_id: string;
  period_key: string;
  failure_kind: string;
  status: string;
  ticket_id: string | null;
  summary: string;
  resolved_at: string | null;
  created_at: string;
}

interface ClientVerificationView {
  client_id: string;
  client_name: string;
  last_verification: VerificationPeriodView | null;
  last_restore_at: string | null;
  open_followups: number;
  periods: VerificationPeriodView[];
  followups: VerificationFollowupView[];
}

interface VerificationQueueRow {
  client_id: string;
  client_name: string;
  period_id: string;
  period_key: string;
  due_at: string;
  restore_due: boolean;
  verification_result: string | null;
  restore_result: string | null;
  state: "failing" | "overdue" | "attention" | string;
}

interface VerificationQueueView {
  rows: VerificationQueueRow[];
  total: number;
}

interface WorkflowScheduleView {
  id: string;
  workflow_id: string;
  name: string;
  cadence: string;
  time_of_day: string;
  day_of_week: number | null;
  day_of_month: number | null;
  timezone: string;
  scope_kind: string;
  scope_key: string;
  subject_kind: string | null;
  subject_id: string | null;
  inputs: Record<string, unknown>;
  enabled: boolean;
  next_run_at: string;
  last_run_at: string | null;
  last_error: string | null;
  updated_at?: string;
}

interface ScheduleListView {
  schedules: WorkflowScheduleView[];
}

interface WorkflowDocumentSummary {
  id: string;
  name?: string;
  template_key?: string | null;
  archived_at?: string | null;
  lifecycle_state?: string;
  enabled?: boolean;
}

interface WorkflowDocumentListView {
  documents: WorkflowDocumentSummary[];
}

interface ScheduleForm {
  cadence: "daily" | "weekly" | "monthly";
  timeOfDay: string;
  dayOfWeek: string;
  dayOfMonth: string;
  timezone: string;
  enabled: boolean;
  responsibleTeam: string;
  responsibleUserId: string;
  backupSources: string;
  restoreEvery: string;
  escalationAssigneeId: string;
}

const WEEKDAYS = [
  ["0", "Sunday"],
  ["1", "Monday"],
  ["2", "Tuesday"],
  ["3", "Wednesday"],
  ["4", "Thursday"],
  ["5", "Friday"],
  ["6", "Saturday"],
] as const;

function defaultForm(): ScheduleForm {
  return {
    cadence: "daily",
    timeOfDay: "08:30",
    dayOfWeek: "1",
    dayOfMonth: "0",
    timezone: "UTC",
    enabled: true,
    responsibleTeam: "operations",
    responsibleUserId: "",
    backupSources: "Primary backup set",
    restoreEvery: "4",
    escalationAssigneeId: "",
  };
}

function formFromSchedule(schedule: WorkflowScheduleView): ScheduleForm {
  const inputs = (schedule.inputs ?? {}) as Record<string, unknown>;
  const text = (key: string) =>
    typeof inputs[key] === "string" ? (inputs[key] as string) : "";
  const cadence =
    schedule.cadence === "weekly" || schedule.cadence === "monthly"
      ? schedule.cadence
      : "daily";
  return {
    cadence,
    timeOfDay: schedule.time_of_day.slice(0, 5),
    dayOfWeek: schedule.day_of_week == null ? "1" : String(schedule.day_of_week),
    dayOfMonth: schedule.day_of_month == null ? "0" : String(schedule.day_of_month),
    timezone: schedule.timezone,
    enabled: schedule.enabled,
    responsibleTeam: text("responsible_team"),
    responsibleUserId: text("responsible_user_id"),
    backupSources: text("backup_sources"),
    restoreEvery:
      typeof inputs.restore_check_every_n === "number"
        ? String(inputs.restore_check_every_n)
        : "4",
    escalationAssigneeId: text("escalation_assignee_id"),
  };
}

function messageOf(error: unknown, fallback: string): string {
  if (typeof error === "object" && error !== null) {
    const body = error as {
      error?: { message?: unknown; detail?: unknown };
      message?: unknown;
    };
    const nested = body.error?.message ?? body.error?.detail;
    if (typeof nested === "string" && nested.length > 0) return nested;
    if (typeof body.message === "string" && body.message.length > 0) return body.message;
  }
  return fallback;
}

async function apiGet<T>(path: string, fallback: string): Promise<T> {
  const { data, error } = await client.GET(path);
  if (error !== undefined || data === undefined) throw new Error(messageOf(error, fallback));
  return data as T;
}

function resultTone(result: string | null | undefined) {
  if (result === "pass") return "success" as const;
  if (result === "fail") return "danger" as const;
  if (result === "not_verified") return "warning" as const;
  return "neutral" as const;
}

function resultLabel(result: string | null | undefined) {
  if (result === "pass") return "Pass";
  if (result === "fail") return "Fail";
  if (result === "not_verified") return "Not verified";
  return "No result";
}

function queueTone(state: string) {
  if (state === "failing") return "danger" as const;
  if (state === "overdue") return "due" as const;
  return "warning" as const;
}

function queueLabel(state: string) {
  if (state === "failing") return "Failing";
  if (state === "overdue") return "Overdue";
  return "Attention";
}

function followupLabel(kind: string) {
  return kind.replaceAll("_", " ");
}

const inputStyle = {
  height: 30,
  border: "1px solid var(--m-input)",
  borderRadius: 6,
  background: "var(--m-surface)",
  color: "var(--m-text)",
  padding: "0 8px",
  fontSize: 12,
  width: "100%",
  boxSizing: "border-box" as const,
};

const sectionStyle = {
  border: "1px solid var(--m-border)",
  borderRadius: 10,
  background: "var(--m-surface)",
  padding: 10,
  display: "grid",
  gap: 8,
};

export interface BackupVerificationPanelProps {
  /** The client whose history, follow-ups and schedule are shown. */
  clientId?: string;
  /** Optional client name used in the schedule name before history loads. */
  clientName?: string;
  /** Show the team queue beside the client surface. Defaults to true. */
  showQueue?: boolean;
  className?: string;
}

export function BackupVerificationPanel({
  clientId,
  clientName,
  showQueue = true,
  className,
}: BackupVerificationPanelProps) {
  const uid = useId();
  const auth = useAuth();
  const canEdit = auth.me?.permissions.includes("admin:edit") ?? false;
  const [history, setHistory] = useState<ClientVerificationView | null>(null);
  const [queue, setQueue] = useState<VerificationQueueView | null>(null);
  const [historyUnavailable, setHistoryUnavailable] = useState(false);
  const [queueUnavailable, setQueueUnavailable] = useState(false);
  const [schedules, setSchedules] = useState<WorkflowScheduleView[] | null>(null);
  const [workflowDocuments, setWorkflowDocuments] = useState<WorkflowDocumentSummary[]>([]);
  const [workflowId, setWorkflowId] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [form, setForm] = useState<ScheduleForm>(defaultForm);
  const requestSeq = useRef(0);
  const hydratedKey = useRef<string | null>(null);
  const selectedWorkflowRef = useRef<string | null>(null);

  const load = useCallback(async () => {
    const seq = ++requestSeq.current;
    setLoading(true);
    setError(null);
    const jobs: Promise<unknown>[] = [
      apiGet<VerificationQueueView>(
        "/api/v1/workflows/backup-verification/queue",
        "Could not load the backup verification queue.",
      ),
    ];
    if (clientId) {
      jobs.push(
        apiGet<ClientVerificationView>(
          `/api/v1/workflows/backup-verification/clients/${encodeURIComponent(clientId)}`,
          "Could not load this client's backup verification history.",
        ),
        apiGet<ScheduleListView>(
          `/api/v1/workflows/schedules?subject_kind=client&subject_id=${encodeURIComponent(clientId)}`,
          "Could not load this client's schedules.",
        ),
        apiGet<WorkflowDocumentListView>(
          "/api/v1/workflows/documents",
          "Could not load the workflow catalogue.",
        ),
      );
    }
    const results = await Promise.allSettled(jobs);
    if (seq !== requestSeq.current) return;
    const errors: string[] = [];
    const value = <T,>(index: number): T | null => {
      const result = results[index];
      if (!result) return null;
      if (result.status === "fulfilled") return result.value as T;
      const rejected = result as PromiseRejectedResult;
      errors.push(
        rejected.reason instanceof Error ? rejected.reason.message : "Request failed.",
      );
      return null;
    };
    setQueueUnavailable(results[0]?.status === "rejected");
    setQueue(value<VerificationQueueView>(0));
    if (clientId) {
      setHistoryUnavailable(results[1]?.status === "rejected");
      setHistory(value<ClientVerificationView>(1));
      const scheduleList = value<ScheduleListView>(2)?.schedules ?? null;
      setSchedules(scheduleList);
      const documents = value<WorkflowDocumentListView>(3)?.documents ?? [];
      setWorkflowDocuments(documents);
      const candidates = documents.filter(
        (d) =>
          d.template_key === "backup-verification" &&
          d.archived_at == null &&
          d.lifecycle_state !== "archived",
      );
      const scheduledCandidates = scheduleList
        ?.filter(
          (schedule) =>
            schedule.subject_kind === "client" && schedule.subject_id === clientId,
        )
        .map((schedule) => candidates.find((d) => d.id === schedule.workflow_id))
        .filter((candidate): candidate is WorkflowDocumentSummary => Boolean(candidate));
      const workflow =
        scheduledCandidates?.find((candidate) => candidate.id === selectedWorkflowRef.current) ??
        scheduledCandidates?.[0] ??
        candidates.find(
          (candidate) => candidate.id === selectedWorkflowRef.current,
        ) ??
        candidates.find((d) => d.enabled || d.lifecycle_state === "active") ??
        candidates[0] ??
        null;
      selectedWorkflowRef.current = workflow?.id ?? null;
      setWorkflowId(workflow?.id ?? null);
    } else {
      setHistory(null);
      setHistoryUnavailable(false);
      setSchedules(null);
      setWorkflowDocuments([]);
      selectedWorkflowRef.current = null;
      setWorkflowId(null);
    }
    setError(errors[0] ?? null);
    setLoading(false);
  }, [clientId]);

  useEffect(() => {
    requestSeq.current += 1;
    setHistory(null);
    setQueue(null);
    setHistoryUnavailable(false);
    setQueueUnavailable(false);
    setSchedules(null);
    setWorkflowDocuments([]);
    selectedWorkflowRef.current = null;
    setWorkflowId(null);
    setError(null);
    setSaved(null);
    setFormError(null);
    hydratedKey.current = null;
    setForm(defaultForm());
    void load();
  }, [load]);

  const eligibleSchedules = useMemo(() => {
    if (!clientId || !schedules) return [];
    const eligibleWorkflowIds = new Set(
      workflowDocuments
        .filter(
          (document) =>
            document.template_key === "backup-verification" &&
            document.archived_at == null &&
            document.lifecycle_state !== "archived",
        )
        .map((document) => document.id),
    );
    return schedules.filter(
      (schedule) =>
        schedule.subject_kind === "client" &&
        schedule.subject_id === clientId &&
        eligibleWorkflowIds.has(schedule.workflow_id),
    );
  }, [clientId, schedules, workflowDocuments]);

  const existingSchedule = useMemo(() => {
    if (!clientId || !schedules) return null;
    return (
      eligibleSchedules.find((schedule) => schedule.workflow_id === workflowId) ?? null
    );
  }, [clientId, schedules, eligibleSchedules, workflowId]);

  useEffect(() => {
    if (!clientId) return;
    const key = existingSchedule
      ? `${clientId}:${existingSchedule.id}:${existingSchedule.updated_at ?? ""}`
      : `${clientId}:new`;
    if (hydratedKey.current === key) return;
    hydratedKey.current = key;
    setForm(existingSchedule ? formFromSchedule(existingSchedule) : defaultForm());
  }, [clientId, existingSchedule]);

  const setField = <K extends keyof ScheduleForm>(key: K, value: ScheduleForm[K]) => {
    setForm((current) => ({ ...current, [key]: value }));
    setSaved(null);
    setFormError(null);
  };

  const saveSchedule = async () => {
    if (!clientId) return;
    if (!canEdit) {
      setFormError("Schedule changes need Admin edit permission.");
      return;
    }
    if (!workflowId) {
      setFormError("No backup verification workflow is installed in this workspace.");
      return;
    }
    if (!/^\d{2}:\d{2}$/.test(form.timeOfDay)) {
      setFormError("Check time must be HH:MM.");
      return;
    }
    if (!form.timezone.trim()) {
      setFormError("Timezone is required.");
      return;
    }
    if (form.cadence === "weekly") {
      const day = Number(form.dayOfWeek);
      if (!Number.isInteger(day) || day < 0 || day > 6) {
        setFormError("Weekly schedules need a day of the week.");
        return;
      }
    }
    if (form.cadence === "monthly") {
      const day = Number(form.dayOfMonth);
      if (!Number.isInteger(day) || day < 0 || day > 28) {
        setFormError("Monthly schedules need a day of the month (0 for the last day).");
        return;
      }
    }
    const every = Number(form.restoreEvery);
    if (!Number.isInteger(every) || every < 1 || every > 365) {
      setFormError("Restore check cadence must be a whole number from 1 to 365.");
      return;
    }
    const inputs: Record<string, unknown> = { ...(existingSchedule?.inputs ?? {}) };
    inputs.restore_check_every_n = every;
    const setOrDelete = (key: string, value: string) => {
      if (value.trim()) inputs[key] = value.trim();
      else delete inputs[key];
    };
    setOrDelete("responsible_team", form.responsibleTeam);
    setOrDelete("backup_sources", form.backupSources);
    setOrDelete("responsible_user_id", form.responsibleUserId);
    setOrDelete("escalation_assignee_id", form.escalationAssigneeId);
    const name =
      existingSchedule?.name ??
      `Backup verification · ${history?.client_name ?? clientName ?? clientId}`;
    const common: Record<string, unknown> = {
      name,
      cadence: form.cadence,
      time_of_day: form.timeOfDay,
      day_of_week: form.cadence === "weekly" ? Number(form.dayOfWeek) : null,
      day_of_month: form.cadence === "monthly" ? Number(form.dayOfMonth) : null,
      timezone: form.timezone.trim(),
      enabled: form.enabled,
      inputs,
    };
    setSaving(true);
    setFormError(null);
    setSaved(null);
    try {
      if (existingSchedule) {
        const { data, error: apiError } = await client.PATCH(
          `/api/v1/workflows/schedules/${encodeURIComponent(existingSchedule.id)}`,
          { body: common },
        );
        if (apiError !== undefined || data === undefined) {
          throw new Error(messageOf(apiError, "Could not save the schedule."));
        }
      } else {
        const { data, error: apiError } = await client.POST("/api/v1/workflows/schedules", {
          body: {
            ...common,
            workflow_id: workflowId,
            scope_kind: "subject",
            subject_kind: "client",
            subject_id: clientId,
          },
        });
        if (apiError !== undefined || data === undefined) {
          throw new Error(messageOf(apiError, "Could not create the schedule."));
        }
      }
      setSaved("Schedule saved.");
      await load();
    } catch (e) {
      setFormError(e instanceof Error ? e.message : "Could not save the schedule.");
    } finally {
      setSaving(false);
    }
  };

  if (!clientId && !showQueue) return null;

  const lastVerification = history?.last_verification ?? null;
  const formId = `${uid}-schedule-form`;

  return (
    <section
      aria-label="Backup verification"
      className={className}
      data-testid="backup-verification-panel"
      style={{
        border: "1px solid var(--m-border)",
        borderRadius: 12,
        background: "var(--m-surface)",
        padding: 12,
        display: "grid",
        gap: 12,
        fontSize: 12,
      }}
    >
      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
        <strong style={{ fontSize: 14 }}>Backup verification</strong>
        <Badge tone="neutral">Deterministic</Badge>
        <span style={{ flex: 1 }} />
        {loading ? <span style={{ color: "var(--m-text-muted)" }}>Loading…</span> : null}
        <Link href="/automations/tasks" style={{ color: "var(--m-primary)" }}>
          Open verification tasks
        </Link>
      </div>

      {error ? (
        <span role="alert" style={{ color: "var(--m-danger)" }}>
          {error}
        </span>
      ) : null}

      {clientId ? (
        <>
          <div
            data-testid="backup-client-summary"
            style={{
              display: "grid",
              gridTemplateColumns: "repeat(auto-fit, minmax(160px, 1fr))",
              gap: 8,
            }}
          >
            <div style={sectionStyle}>
              <span style={{ color: "var(--m-text-muted)" }}>Last verification</span>
              {historyUnavailable ? (
                <span role="alert" style={{ color: "var(--m-danger)" }}>
                  Verification history unavailable.
                </span>
              ) : (
                <>
              <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                <Badge tone={resultTone(lastVerification?.verification_result)}>
                  {resultLabel(lastVerification?.verification_result)}
                </Badge>
                {lastVerification?.verified_at ? (
                  <LocalTime value={lastVerification.verified_at} />
                ) : null}
              </div>
              {lastVerification?.verification_notes ? (
                <span data-testid="backup-last-verification-notes">
                  {lastVerification.verification_notes}
                </span>
              ) : null}
              {lastVerification?.verification_evidence ? (
                <span style={{ color: "var(--m-text-muted)", wordBreak: "break-word" }}>
                  Evidence: {lastVerification.verification_evidence}
                </span>
              ) : null}
                </>
              )}
            </div>
            <div style={sectionStyle}>
              <span style={{ color: "var(--m-text-muted)" }}>Last restore</span>
              {historyUnavailable ? (
                <span role="alert" style={{ color: "var(--m-danger)" }}>
                  Restore history unavailable.
                </span>
              ) : (
                <>
              <div data-testid="backup-last-restore">
                {history?.last_restore_at ? (
                  <LocalTime value={history.last_restore_at} />
                ) : (
                  <span style={{ color: "var(--m-text-muted)" }}>No restore recorded</span>
                )}
              </div>
              {history?.periods.find((p) => p.restore_result) ? (
                <span style={{ color: "var(--m-text-muted)" }}>
                  Latest restore result:{" "}
                  {resultLabel(history.periods.find((p) => p.restore_result)?.restore_result)}
                </span>
              ) : null}
                </>
              )}
            </div>
            <div style={sectionStyle}>
              <span style={{ color: "var(--m-text-muted)" }}>Open follow-ups</span>
              {historyUnavailable ? (
                <span role="alert" style={{ color: "var(--m-danger)" }}>
                  Follow-up history unavailable.
                </span>
              ) : (
                <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                  <Badge tone={(history?.open_followups ?? 0) > 0 ? "danger" : "success"}>
                    {history?.open_followups ?? 0}
                  </Badge>
                  <span style={{ color: "var(--m-text-muted)" }}>
                    {history?.open_followups ? "Needs attention" : "None open"}
                  </span>
                </div>
              )}
            </div>
          </div>

          <div style={sectionStyle} data-testid="backup-schedule-panel">
            <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <strong style={{ fontSize: 13 }}>Schedule and configuration</strong>
              {existingSchedule ? (
                <Badge tone={existingSchedule.enabled ? "success" : "neutral"}>
                  {existingSchedule.enabled ? "Enabled" : "Disabled"}
                </Badge>
              ) : (
                <Badge tone="neutral">Not scheduled</Badge>
              )}
              {existingSchedule?.next_run_at ? (
                <span style={{ color: "var(--m-text-muted)" }}>
                  Next run <LocalTime value={existingSchedule.next_run_at} />
                </span>
              ) : null}
            </div>
            {eligibleSchedules.length > 1 ? (
              <label htmlFor={`${uid}-schedule-choice`} style={{ display: "grid", gap: 2 }}>
                Schedule to edit
                <select
                  id={`${uid}-schedule-choice`}
                  aria-label="Schedule to edit"
                  value={workflowId ?? ""}
                  onChange={(event) => {
                    selectedWorkflowRef.current = event.target.value || null;
                    setWorkflowId(event.target.value || null);
                    setSaved(null);
                    setFormError(null);
                  }}
                  style={inputStyle}
                >
                  {eligibleSchedules.map((schedule) => {
                    const document = workflowDocuments.find((item) => item.id === schedule.workflow_id);
                    return (
                      <option key={schedule.id} value={schedule.workflow_id}>
                        {(document?.name ? `${document.name} — ` : "") + schedule.name}
                      </option>
                    );
                  })}
                </select>
              </label>
            ) : null}
            {!workflowId && !loading ? (
              <span role="alert" style={{ color: "var(--m-danger)" }}>
                No backup verification workflow is installed in this workspace.
              </span>
            ) : null}
            <form
              id={formId}
              aria-label="Backup verification schedule"
              noValidate
              onSubmit={(event) => {
                event.preventDefault();
                void saveSchedule();
              }}
              style={{ display: "grid", gap: 8 }}
            >
              <div
                style={{
                  display: "grid",
                  gridTemplateColumns: "repeat(auto-fit, minmax(150px, 1fr))",
                  gap: 8,
                }}
              >
                <label htmlFor={`${uid}-cadence`} style={{ display: "grid", gap: 2 }}>
                  Cadence
                  <select
                    id={`${uid}-cadence`}
                    value={form.cadence}
                    onChange={(e) =>
                      setField(
                        "cadence",
                        e.target.value as ScheduleForm["cadence"],
                      )
                    }
                    style={inputStyle}
                  >
                    <option value="daily">Daily</option>
                    <option value="weekly">Weekly</option>
                    <option value="monthly">Monthly</option>
                  </select>
                </label>
                <label htmlFor={`${uid}-time`} style={{ display: "grid", gap: 2 }}>
                  Check time
                  <input
                    id={`${uid}-time`}
                    type="time"
                    value={form.timeOfDay}
                    onChange={(e) => setField("timeOfDay", e.target.value)}
                    style={inputStyle}
                  />
                </label>
                {form.cadence === "weekly" ? (
                  <label htmlFor={`${uid}-weekday`} style={{ display: "grid", gap: 2 }}>
                    Day of week
                    <select
                      id={`${uid}-weekday`}
                      value={form.dayOfWeek}
                      onChange={(e) => setField("dayOfWeek", e.target.value)}
                      style={inputStyle}
                    >
                      {WEEKDAYS.map(([value, label]) => (
                        <option key={value} value={value}>
                          {label}
                        </option>
                      ))}
                    </select>
                  </label>
                ) : null}
                {form.cadence === "monthly" ? (
                  <label htmlFor={`${uid}-monthday`} style={{ display: "grid", gap: 2 }}>
                    Day of month
                    <input
                      id={`${uid}-monthday`}
                      type="number"
                      min={0}
                      max={28}
                      value={form.dayOfMonth}
                      onChange={(e) => setField("dayOfMonth", e.target.value)}
                      style={inputStyle}
                    />
                  </label>
                ) : null}
                <label htmlFor={`${uid}-timezone`} style={{ display: "grid", gap: 2 }}>
                  Timezone
                  <input
                    id={`${uid}-timezone`}
                    type="text"
                    value={form.timezone}
                    onChange={(e) => setField("timezone", e.target.value)}
                    placeholder="America/New_York"
                    style={inputStyle}
                  />
                </label>
                <label htmlFor={`${uid}-team`} style={{ display: "grid", gap: 2 }}>
                  Responsible team
                  <input
                    id={`${uid}-team`}
                    type="text"
                    value={form.responsibleTeam}
                    onChange={(e) => setField("responsibleTeam", e.target.value)}
                    style={inputStyle}
                  />
                </label>
                <label htmlFor={`${uid}-user`} style={{ display: "grid", gap: 2 }}>
                  Responsible user ID
                  <input
                    id={`${uid}-user`}
                    type="text"
                    value={form.responsibleUserId}
                    onChange={(e) => setField("responsibleUserId", e.target.value)}
                    placeholder="Optional user UUID"
                    style={inputStyle}
                  />
                </label>
                <label htmlFor={`${uid}-sources`} style={{ display: "grid", gap: 2 }}>
                  Backup sources or labels
                  <input
                    id={`${uid}-sources`}
                    type="text"
                    value={form.backupSources}
                    onChange={(e) => setField("backupSources", e.target.value)}
                    style={inputStyle}
                  />
                </label>
                <label htmlFor={`${uid}-restore-every`} style={{ display: "grid", gap: 2 }}>
                  Restore check every N periods
                  <input
                    id={`${uid}-restore-every`}
                    type="number"
                    min={1}
                    max={365}
                    value={form.restoreEvery}
                    onChange={(e) => setField("restoreEvery", e.target.value)}
                    style={inputStyle}
                  />
                </label>
                <label htmlFor={`${uid}-escalation`} style={{ display: "grid", gap: 2 }}>
                  Escalation assignee user ID
                  <input
                    id={`${uid}-escalation`}
                    type="text"
                    value={form.escalationAssigneeId}
                    onChange={(e) => setField("escalationAssigneeId", e.target.value)}
                    placeholder="Optional user UUID"
                    style={inputStyle}
                  />
                </label>
              </div>
              <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <input
                  type="checkbox"
                  checked={form.enabled}
                  onChange={(e) => setField("enabled", e.target.checked)}
                />
                Schedule enabled
              </label>
              {formError ? (
                <span role="alert" style={{ color: "var(--m-danger)" }}>
                  {formError}
                </span>
              ) : null}
              {saved ? (
                <span role="status" style={{ color: "var(--m-text)" }}>
                  {saved}
                </span>
              ) : null}
              <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <Button
                  type="submit"
                  variant="primary"
                  size="sm"
                  disabled={saving || !canEdit || !workflowId}
                  data-testid="backup-schedule-save"
                >
                  {saving ? "Saving…" : existingSchedule ? "Save schedule" : "Create schedule"}
                </Button>
                {!canEdit ? (
                  <span style={{ color: "var(--m-text-muted)" }}>
                    Schedule changes need Admin edit permission.
                  </span>
                ) : null}
              </div>
            </form>
          </div>

          <div style={sectionStyle} data-testid="backup-history-panel">
            <strong style={{ fontSize: 13 }}>Verification history</strong>
            {historyUnavailable ? (
              <span role="alert" style={{ color: "var(--m-danger)" }}>
                Verification history is unavailable.
              </span>
            ) : history && history.periods.length > 0 ? (
              <div style={{ display: "grid", gap: 6 }}>
                {history.periods.map((period) => (
                  <div
                    key={period.id}
                    data-testid="backup-history-row"
                    style={{
                      border: "1px solid var(--m-border)",
                      borderRadius: 8,
                      padding: 8,
                      display: "grid",
                      gap: 4,
                      background: "var(--m-surface-2)",
                    }}
                  >
                    <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                      <strong>{period.period_key}</strong>
                      <Badge tone={resultTone(period.verification_result)}>
                        {resultLabel(period.verification_result)}
                      </Badge>
                      {period.restore_due ? (
                        <Badge tone={resultTone(period.restore_result)}>
                          Restore: {resultLabel(period.restore_result)}
                        </Badge>
                      ) : (
                        <span style={{ color: "var(--m-text-muted)" }}>
                          Restore not due this period
                        </span>
                      )}
                      <span style={{ color: "var(--m-text-muted)" }}>
                        Due <LocalTime value={period.due_at} />
                      </span>
                    </div>
                    {period.verification_notes ? (
                      <span>{period.verification_notes}</span>
                    ) : null}
                    {period.verification_evidence ? (
                      <span style={{ color: "var(--m-text-muted)", wordBreak: "break-word" }}>
                        Evidence: {period.verification_evidence}
                      </span>
                    ) : null}
                    {period.verified_at ? (
                      <span style={{ color: "var(--m-text-muted)" }}>
                        Checked <LocalTime value={period.verified_at} />
                        {period.verified_by ? ` by ${period.verified_by}` : ""}
                      </span>
                    ) : null}
                    {period.restore_result ? (
                      <span style={{ color: "var(--m-text-muted)", wordBreak: "break-word" }}>
                        Restore evidence: {period.restore_evidence ?? "—"}
                        {period.restore_verified_at ? (
                          <>
                            {" · "}
                            <LocalTime value={period.restore_verified_at} />
                          </>
                        ) : null}
                      </span>
                    ) : null}
                  </div>
                ))}
              </div>
            ) : (
              <span style={{ color: "var(--m-text-muted)" }}>
                No verification periods recorded yet.
              </span>
            )}
          </div>

          <div style={sectionStyle} data-testid="backup-followups-panel">
            <strong style={{ fontSize: 13 }}>Follow-ups</strong>
            {historyUnavailable ? (
              <span role="alert" style={{ color: "var(--m-danger)" }}>
                Follow-up history is unavailable.
              </span>
            ) : history && history.followups.length > 0 ? (
              <div style={{ display: "grid", gap: 6 }}>
                {history.followups.map((followup) => (
                  <div
                    key={followup.id}
                    data-testid="backup-followup-row"
                    style={{
                      border: "1px solid var(--m-border)",
                      borderRadius: 8,
                      padding: 8,
                      display: "grid",
                      gap: 2,
                      background: "var(--m-surface-2)",
                    }}
                  >
                    <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                      <strong>{followup.period_key}</strong>
                      <Badge tone={followup.status === "resolved" ? "success" : "danger"}>
                        {followup.status === "resolved" ? "Resolved" : "Open"}
                      </Badge>
                      <span>{followupLabel(followup.failure_kind)}</span>
                      {followup.ticket_id ? (
                        <a
                          href={`/tickets/${encodeURIComponent(followup.ticket_id)}`}
                          style={{ color: "var(--m-primary)" }}
                        >
                          Ticket
                        </a>
                      ) : null}
                    </div>
                    <span>{followup.summary}</span>
                    {followup.resolved_at ? (
                      <span style={{ color: "var(--m-text-muted)" }}>
                        Resolved <LocalTime value={followup.resolved_at} />
                      </span>
                    ) : null}
                  </div>
                ))}
              </div>
            ) : (
              <span style={{ color: "var(--m-text-muted)" }}>No follow-ups recorded.</span>
            )}
          </div>
        </>
      ) : null}

      {showQueue ? (
        <div style={sectionStyle} data-testid="backup-queue-panel">
          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            <strong style={{ fontSize: 13 }}>Clients needing attention</strong>
            <Badge
              tone={
                queueUnavailable ? "neutral" : (queue?.total ?? 0) > 0 ? "warning" : "success"
              }
            >
              {queueUnavailable ? "—" : (queue?.total ?? 0)}
            </Badge>
          </div>
          {queueUnavailable ? (
            <span role="alert" style={{ color: "var(--m-danger)" }}>
              Client attention queue is unavailable.
            </span>
          ) : queue && queue.rows.length > 0 ? (
            <div style={{ display: "grid", gap: 6 }}>
              {queue.rows.map((row) => (
                <div
                  key={row.period_id}
                  data-testid="backup-queue-row"
                  data-state={row.state}
                  style={{
                    border:
                      row.client_id === clientId
                        ? "1px solid var(--m-primary)"
                        : "1px solid var(--m-border)",
                    borderRadius: 8,
                    padding: 8,
                    display: "flex",
                    alignItems: "center",
                    gap: 8,
                    flexWrap: "wrap",
                    background: "var(--m-surface-2)",
                  }}
                >
                  <a
                    href={`/clients/${encodeURIComponent(row.client_id)}`}
                    style={{ color: "var(--m-text)", fontWeight: 500 }}
                  >
                    {row.client_name}
                  </a>
                  <Badge tone={queueTone(row.state)}>{queueLabel(row.state)}</Badge>
                  <span>Period {row.period_key}</span>
                  <span style={{ color: "var(--m-text-muted)" }}>
                    Due <LocalTime value={row.due_at} />
                  </span>
                  <span style={{ color: "var(--m-text-muted)" }}>
                    Verification: {resultLabel(row.verification_result)}
                    {row.restore_due
                      ? ` · Restore: ${resultLabel(row.restore_result)}`
                      : ""}
                  </span>
                </div>
              ))}
            </div>
          ) : (
            <span style={{ color: "var(--m-text-muted)" }}>
              No clients need attention right now.
            </span>
          )}
        </div>
      ) : null}
    </section>
  );
}
