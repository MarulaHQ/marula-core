"use client";
/**
 * Patch-window preparation panel (issue 416).
 *
 * Client-side because it reads the viewer's authenticated client window
 * history and schedules through the normal APIs. Purpose: show upcoming
 * patch windows with prep completion state, conflicts and notice state, the
 * last outcome, the per-client schedule and an ad-hoc manual start. The
 * panel never records outcomes itself — prep steps and outcomes come from
 * the workflow's human task paths.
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

interface PrepState {
  total: number;
  open: number;
  completed: number;
  waived: number;
  expired: number;
  cancelled: number;
  ready: boolean;
}

interface PatchNotificationView {
  id: string;
  contact_id: string | null;
  email: string;
  status: string;
  email_message_id: string | null;
  detail: string | null;
}

interface PatchWindowView {
  id: string;
  workflow_id: string | null;
  run_id: string | null;
  client_id: string;
  window_key: string;
  window_start: string;
  window_end: string;
  timezone: string;
  lead_time_hours: number;
  scope: string | null;
  responsible_user_id: string | null;
  responsible_team: string | null;
  maintenance_note: string | null;
  status: string;
  has_conflicts: boolean;
  schedule_confirmed_at: string | null;
  conflict_acknowledged: boolean;
  notice_state: string;
  notice_detail: string | null;
  notifications: PatchNotificationView[];
  work_project_id: string | null;
  work_lined_up_at: string | null;
  outcome: "went_ahead" | "blocked" | "cancelled" | null;
  outcome_notes: string | null;
  outcome_evidence: string | null;
  follow_up_needed: boolean;
  follow_up_task_id: string | null;
  outcome_recorded_at: string | null;
  prep_state: PrepState;
}

interface ClientPatchWindowView {
  client_id: string;
  client_name: string;
  upcoming: PatchWindowView[];
  history: PatchWindowView[];
  last_outcome: PatchWindowView | null;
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
  subject_kind: string | null;
  subject_id: string | null;
  inputs: Record<string, unknown>;
  enabled: boolean;
  next_run_at: string;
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
  leadTimeHours: string;
  durationHours: string;
  scope: string;
  responsibleTeam: string;
  responsibleUserId: string;
  notifyContactIds: string;
  notifyEmails: string;
  maintenanceNote: string;
  sendNotice: boolean;
  followUpOnIncomplete: boolean;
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
    cadence: "monthly",
    timeOfDay: "09:00",
    dayOfWeek: "1",
    dayOfMonth: "1",
    timezone: "UTC",
    enabled: true,
    leadTimeHours: "72",
    durationHours: "2",
    scope: "Client-wide patch window",
    responsibleTeam: "operations",
    responsibleUserId: "",
    notifyContactIds: "",
    notifyEmails: "",
    maintenanceNote: "",
    sendNotice: true,
    followUpOnIncomplete: true,
  };
}

function formFromSchedule(schedule: WorkflowScheduleView): ScheduleForm {
  const inputs = (schedule.inputs ?? {}) as Record<string, unknown>;
  const text = (key: string) =>
    typeof inputs[key] === "string" ? (inputs[key] as string) : "";
  const numberText = (key: string, fallback: string) =>
    typeof inputs[key] === "number" ? String(inputs[key]) : fallback;
  const bool = (key: string, fallback: boolean) =>
    typeof inputs[key] === "boolean" ? (inputs[key] as boolean) : fallback;
  const cadence =
    schedule.cadence === "weekly" || schedule.cadence === "monthly"
      ? schedule.cadence
      : "daily";
  return {
    cadence,
    timeOfDay: schedule.time_of_day.slice(0, 5),
    dayOfWeek: schedule.day_of_week == null ? "1" : String(schedule.day_of_week),
    dayOfMonth: schedule.day_of_month == null ? "1" : String(schedule.day_of_month),
    timezone: schedule.timezone,
    enabled: schedule.enabled,
    leadTimeHours: numberText("lead_time_hours", "72"),
    durationHours: numberText("duration_hours", "2"),
    scope: text("scope") || "Client-wide patch window",
    responsibleTeam: text("responsible_team"),
    responsibleUserId: text("responsible_user_id"),
    notifyContactIds: text("notify_contact_ids"),
    notifyEmails: text("notify_emails"),
    maintenanceNote: text("maintenance_note"),
    sendNotice: bool("send_notice", true),
    followUpOnIncomplete: bool("followup_on_incomplete", true),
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

function outcomeTone(outcome: string | null | undefined) {
  if (outcome === "went_ahead") return "success" as const;
  if (outcome === "blocked") return "danger" as const;
  if (outcome === "cancelled") return "warning" as const;
  return "neutral" as const;
}

function outcomeLabel(outcome: string | null | undefined) {
  if (outcome === "went_ahead") return "Went ahead";
  if (outcome === "blocked") return "Blocked";
  if (outcome === "cancelled") return "Cancelled";
  return "No outcome yet";
}

function noticeTone(state: string) {
  if (state === "queued") return "success" as const;
  if (state === "failed") return "danger" as const;
  if (state === "held") return "warning" as const;
  return "neutral" as const;
}

function noticeLabel(state: string) {
  if (state === "queued") return "Notice queued";
  if (state === "failed") return "Notice failed";
  if (state === "held") return "Notice held";
  return "Notice not sent";
}

function prepLabel(prep: PrepState) {
  if (!prep || prep.total === 0) return "Prep not started";
  if (prep.ready) {
    return prep.waived > 0
      ? `Prep complete (${prep.completed} done, ${prep.waived} waived)`
      : `Prep complete (${prep.completed} of ${prep.total})`;
  }
  if (prep.expired > 0 || prep.cancelled > 0) {
    return `Prep incomplete (${prep.open} open, ${prep.expired + prep.cancelled} stopped)`;
  }
  return `Prep ${prep.completed + prep.waived} of ${prep.total} complete`;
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

export interface PatchWindowPanelProps {
  clientId?: string;
  clientName?: string;
  className?: string;
}

export function PatchWindowPanel({ clientId, clientName, className }: PatchWindowPanelProps) {
  const uid = useId();
  const auth = useAuth();
  const canEdit = auth.me?.permissions.includes("admin:edit") ?? false;
  const [view, setView] = useState<ClientPatchWindowView | null>(null);
  const [viewUnavailable, setViewUnavailable] = useState(false);
  const [schedules, setSchedules] = useState<WorkflowScheduleView[] | null>(null);
  const [documents, setDocuments] = useState<WorkflowDocumentSummary[]>([]);
  const [workflowId, setWorkflowId] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<string | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [form, setForm] = useState<ScheduleForm>(defaultForm);
  const [adhocStart, setAdhocStart] = useState("");
  const [adhocEnd, setAdhocEnd] = useState("");
  const [adhocScope, setAdhocScope] = useState("");
  const [startError, setStartError] = useState<string | null>(null);
  const [started, setStarted] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  const requestSeq = useRef(0);
  const hydratedKey = useRef<string | null>(null);
  const selectedWorkflowRef = useRef<string | null>(null);

  const load = useCallback(async () => {
    const seq = ++requestSeq.current;
    setLoading(true);
    setError(null);
    if (!clientId) {
      setView(null);
      setViewUnavailable(false);
      setSchedules(null);
      setDocuments([]);
      setLoading(false);
      return;
    }
    const results = await Promise.allSettled([
      apiGet<ClientPatchWindowView>(
        `/api/v1/workflows/patch-window/clients/${encodeURIComponent(clientId)}`,
        "Could not load this client's patch windows.",
      ),
      apiGet<ScheduleListView>(
        `/api/v1/workflows/schedules?subject_kind=client&subject_id=${encodeURIComponent(clientId)}`,
        "Could not load this client's schedules.",
      ),
      apiGet<WorkflowDocumentListView>(
        "/api/v1/workflows/documents",
        "Could not load the workflow catalogue.",
      ),
    ]);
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
    setViewUnavailable(results[0]?.status === "rejected");
    setView(value<ClientPatchWindowView>(0));
    const scheduleList = value<ScheduleListView>(1)?.schedules ?? null;
    setSchedules(scheduleList);
    const docs = value<WorkflowDocumentListView>(2)?.documents ?? [];
    setDocuments(docs);
    const candidates = docs.filter(
      (d) =>
        d.template_key === "patch-window-prep" &&
        d.archived_at == null &&
        d.lifecycle_state !== "archived",
    );
    const scheduledCandidates = scheduleList
      ?.filter(
        (schedule) => schedule.subject_kind === "client" && schedule.subject_id === clientId,
      )
      .map((schedule) => candidates.find((d) => d.id === schedule.workflow_id))
      .filter((candidate): candidate is WorkflowDocumentSummary => Boolean(candidate));
    const workflow =
      scheduledCandidates?.find((candidate) => candidate.id === selectedWorkflowRef.current) ??
      scheduledCandidates?.[0] ??
      candidates.find((candidate) => candidate.id === selectedWorkflowRef.current) ??
      candidates.find((d) => d.enabled || d.lifecycle_state === "active") ??
      candidates[0] ??
      null;
    selectedWorkflowRef.current = workflow?.id ?? null;
    setWorkflowId(workflow?.id ?? null);
    setError(errors[0] ?? null);
    setLoading(false);
  }, [clientId]);

  useEffect(() => {
    requestSeq.current += 1;
    setView(null);
    setViewUnavailable(false);
    setSchedules(null);
    setDocuments([]);
    selectedWorkflowRef.current = null;
    setWorkflowId(null);
    setError(null);
    setSaved(null);
    setFormError(null);
    setStartError(null);
    setStarted(null);
    hydratedKey.current = null;
    setForm(defaultForm());
    void load();
  }, [load]);

  const eligibleSchedules = useMemo(() => {
    if (!clientId || !schedules) return [];
    const eligibleWorkflowIds = new Set(
      documents
        .filter(
          (document) =>
            document.template_key === "patch-window-prep" &&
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
  }, [clientId, schedules, documents]);

  const existingSchedule = useMemo(() => {
    if (!clientId || !schedules) return null;
    return eligibleSchedules.find((schedule) => schedule.workflow_id === workflowId) ?? null;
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

  const scheduleInputs = () => {
    const inputs: Record<string, unknown> = {};
    const lead = Number(form.leadTimeHours);
    const duration = Number(form.durationHours);
    inputs.lead_time_hours = Number.isFinite(lead) ? Math.trunc(lead) : 72;
    inputs.duration_hours = Number.isFinite(duration) ? Math.trunc(duration) : 2;
    inputs.send_notice = form.sendNotice;
    inputs.followup_on_incomplete = form.followUpOnIncomplete;
    const setOrDelete = (key: string, value: string) => {
      if (value.trim()) inputs[key] = value.trim();
    };
    setOrDelete("scope", form.scope);
    setOrDelete("responsible_team", form.responsibleTeam);
    setOrDelete("responsible_user_id", form.responsibleUserId);
    setOrDelete("notify_contact_ids", form.notifyContactIds);
    setOrDelete("notify_emails", form.notifyEmails);
    setOrDelete("maintenance_note", form.maintenanceNote);
    return inputs;
  };

  const saveSchedule = async () => {
    if (!clientId) return;
    if (!canEdit) {
      setFormError("Schedule changes need Admin edit permission.");
      return;
    }
    if (!workflowId) {
      setFormError("No patch-window prep workflow is installed in this workspace.");
      return;
    }
    if (!/^\d{2}:\d{2}$/.test(form.timeOfDay)) {
      setFormError("Window time must be HH:MM.");
      return;
    }
    if (!form.timezone.trim()) {
      setFormError("Timezone is required.");
      return;
    }
    const lead = Number(form.leadTimeHours);
    if (!Number.isInteger(lead) || lead < 0 || lead > 8760) {
      setFormError("Lead time must be a whole number of hours from 0 to 8760.");
      return;
    }
    const duration = Number(form.durationHours);
    if (!Number.isInteger(duration) || duration < 1 || duration > 168) {
      setFormError("Window duration must be a whole number of hours from 1 to 168.");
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
    const inputs = scheduleInputs();
    const name =
      existingSchedule?.name ??
      `Patch-window prep · ${view?.client_name ?? clientName ?? clientId}`;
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

  const startWindow = async () => {
    if (!clientId || !workflowId) return;
    if (!canEdit) {
      setStartError("Starting a window needs Admin edit permission.");
      return;
    }
    setStarting(true);
    setStartError(null);
    setStarted(null);
    const inputs = scheduleInputs();
    if (form.timezone.trim()) inputs.timezone = form.timezone.trim();
    if (adhocStart.trim()) inputs.window_start = adhocStart.trim();
    if (adhocEnd.trim()) inputs.window_end = adhocEnd.trim();
    if (adhocScope.trim()) inputs.scope = adhocScope.trim();
    try {
      const { data, error: apiError } = await client.POST(
        `/api/v1/workflows/documents/${encodeURIComponent(workflowId)}/run`,
        {
          body: {
            subject_kind: "client",
            subject_id: clientId,
            inputs,
          },
        },
      );
      if (apiError !== undefined || data === undefined) {
        throw new Error(messageOf(apiError, "Could not start the patch window."));
      }
      setStarted("Patch-window prep started.");
      await load();
    } catch (e) {
      setStartError(e instanceof Error ? e.message : "Could not start the patch window.");
    } finally {
      setStarting(false);
    }
  };

  if (!clientId) return null;
  const formId = `${uid}-schedule-form`;

  const renderWindow = (window: PatchWindowView, testId: string) => (
    <div
      key={window.id}
      data-testid={testId}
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
        <strong>{window.window_key}</strong>
        <Badge tone={window.outcome ? outcomeTone(window.outcome) : "neutral"}>
          {window.outcome ? outcomeLabel(window.outcome) : window.status}
        </Badge>
        {window.has_conflicts ? (
          <Badge tone="warning">Conflicts</Badge>
        ) : (
          <Badge tone="neutral">No conflicts</Badge>
        )}
        <Badge tone={noticeTone(window.notice_state)}>{noticeLabel(window.notice_state)}</Badge>
        <span style={{ color: "var(--m-text-muted)" }}>
          <LocalTime value={window.window_start} /> → <LocalTime value={window.window_end} />
        </span>
      </div>
      <span style={{ color: "var(--m-text-muted)" }}>
        {window.timezone} · {prepLabel(window.prep_state)}
        {window.scope ? ` · ${window.scope}` : ""}
        {window.responsible_team ? ` · ${window.responsible_team}` : ""}
      </span>
      {window.notifications.length > 0 ? (
        <span style={{ color: "var(--m-text-muted)" }}>
          Notice:{" "}
          {window.notifications
            .map((n) => `${n.email} (${n.status})`)
            .join(", ")}
        </span>
      ) : window.notice_detail ? (
        <span style={{ color: "var(--m-text-muted)" }}>Notice: {window.notice_detail}</span>
      ) : null}
      {window.outcome_notes ? <span>{window.outcome_notes}</span> : null}
      {window.outcome_evidence ? (
        <span style={{ color: "var(--m-text-muted)", wordBreak: "break-word" }}>
          Evidence: {window.outcome_evidence}
        </span>
      ) : null}
      {window.follow_up_task_id ? (
        <span style={{ color: "var(--m-text-muted)" }}>
          Follow-up task linked: {window.follow_up_task_id}
        </span>
      ) : null}
    </div>
  );

  return (
    <section
      aria-label="Patch window preparation"
      className={className}
      data-testid="patch-window-panel"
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
        <strong style={{ fontSize: 14 }}>Patch-window prep</strong>
        <Badge tone="neutral">Deterministic</Badge>
        <span style={{ flex: 1 }} />
        {loading ? <span style={{ color: "var(--m-text-muted)" }}>Loading…</span> : null}
        <Link href="/automations/tasks" style={{ color: "var(--m-primary)" }}>
          Open prep tasks
        </Link>
      </div>

      {error ? (
        <span role="alert" style={{ color: "var(--m-danger)" }}>
          {error}
        </span>
      ) : null}

      <div
        data-testid="patch-client-summary"
        style={{
          display: "grid",
          gridTemplateColumns: "repeat(auto-fit, minmax(180px, 1fr))",
          gap: 8,
        }}
      >
        <div style={sectionStyle}>
          <span style={{ color: "var(--m-text-muted)" }}>Last outcome</span>
          {viewUnavailable ? (
            <span role="alert" style={{ color: "var(--m-danger)" }}>
              Patch-window history unavailable.
            </span>
          ) : (
            <>
              <div data-testid="patch-last-outcome" style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                <Badge tone={outcomeTone(view?.last_outcome?.outcome)}>
                  {outcomeLabel(view?.last_outcome?.outcome)}
                </Badge>
                {view?.last_outcome?.outcome_recorded_at ? (
                  <LocalTime value={view.last_outcome.outcome_recorded_at} />
                ) : null}
              </div>
              {view?.last_outcome?.outcome_notes ? (
                <span>{view.last_outcome.outcome_notes}</span>
              ) : null}
            </>
          )}
        </div>
        <div style={sectionStyle}>
          <span style={{ color: "var(--m-text-muted)" }}>Upcoming windows</span>
          <Badge tone={(view?.upcoming.length ?? 0) > 0 ? "success" : "neutral"}>
            {view?.upcoming.length ?? 0}
          </Badge>
        </div>
        <div style={sectionStyle}>
          <span style={{ color: "var(--m-text-muted)" }}>Recorded windows</span>
          <Badge tone="neutral">{view?.history.length ?? 0}</Badge>
        </div>
      </div>

      <div style={sectionStyle} data-testid="patch-upcoming-panel">
        <strong style={{ fontSize: 13 }}>Upcoming windows and prep state</strong>
        {viewUnavailable ? (
          <span role="alert" style={{ color: "var(--m-danger)" }}>
            Upcoming patch windows are unavailable.
          </span>
        ) : view && view.upcoming.length > 0 ? (
          <div style={{ display: "grid", gap: 6 }}>
            {view.upcoming.map((window) => renderWindow(window, "patch-upcoming-row"))}
          </div>
        ) : (
          <span style={{ color: "var(--m-text-muted)" }}>No upcoming patch windows.</span>
        )}
      </div>

      <div style={sectionStyle} data-testid="patch-schedule-panel">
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
                const document = documents.find((item) => item.id === schedule.workflow_id);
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
            No patch-window prep workflow is installed in this workspace.
          </span>
        ) : null}
        <form
          id={formId}
          aria-label="Patch-window prep schedule"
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
                  setField("cadence", e.target.value as ScheduleForm["cadence"])
                }
                style={inputStyle}
              >
                <option value="daily">Daily</option>
                <option value="weekly">Weekly</option>
                <option value="monthly">Monthly</option>
              </select>
            </label>
            <label htmlFor={`${uid}-time`} style={{ display: "grid", gap: 2 }}>
              Prep time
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
            <label htmlFor={`${uid}-lead`} style={{ display: "grid", gap: 2 }}>
              Lead time before window (hours)
              <input
                id={`${uid}-lead`}
                type="number"
                min={0}
                max={8760}
                value={form.leadTimeHours}
                onChange={(e) => setField("leadTimeHours", e.target.value)}
                style={inputStyle}
              />
            </label>
            <label htmlFor={`${uid}-duration`} style={{ display: "grid", gap: 2 }}>
              Window duration (hours)
              <input
                id={`${uid}-duration`}
                type="number"
                min={1}
                max={168}
                value={form.durationHours}
                onChange={(e) => setField("durationHours", e.target.value)}
                style={inputStyle}
              />
            </label>
            <label htmlFor={`${uid}-scope`} style={{ display: "grid", gap: 2 }}>
              Sites or scope
              <input
                id={`${uid}-scope`}
                type="text"
                value={form.scope}
                onChange={(e) => setField("scope", e.target.value)}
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
            <label htmlFor={`${uid}-contact`} style={{ display: "grid", gap: 2 }}>
              Notify contact IDs
              <input
                id={`${uid}-contact`}
                type="text"
                value={form.notifyContactIds}
                onChange={(e) => setField("notifyContactIds", e.target.value)}
                placeholder="Optional comma-separated contact UUIDs"
                style={inputStyle}
              />
            </label>
            <label htmlFor={`${uid}-emails`} style={{ display: "grid", gap: 2 }}>
              Extra notice emails
              <input
                id={`${uid}-emails`}
                type="text"
                value={form.notifyEmails}
                onChange={(e) => setField("notifyEmails", e.target.value)}
                placeholder="Optional comma-separated emails"
                style={inputStyle}
              />
            </label>
          </div>
          <label htmlFor={`${uid}-note`} style={{ display: "grid", gap: 2 }}>
            Maintenance or blackout note
            <textarea
              id={`${uid}-note`}
              value={form.maintenanceNote}
              onChange={(e) => setField("maintenanceNote", e.target.value)}
              rows={2}
              style={{
                border: "1px solid var(--m-input)",
                borderRadius: 6,
                background: "var(--m-surface)",
                color: "var(--m-text)",
                padding: 6,
                fontSize: 12,
                width: "100%",
                boxSizing: "border-box",
              }}
            />
          </label>
          <div style={{ display: "flex", gap: 12, flexWrap: "wrap" }}>
            <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <input
                type="checkbox"
                checked={form.sendNotice}
                onChange={(e) => setField("sendNotice", e.target.checked)}
              />
              Send client notice
            </label>
            <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <input
                type="checkbox"
                checked={form.followUpOnIncomplete}
                onChange={(e) => setField("followUpOnIncomplete", e.target.checked)}
              />
              Create follow-up work for an incomplete window
            </label>
            <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(e) => setField("enabled", e.target.checked)}
              />
              Schedule enabled
            </label>
          </div>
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
              data-testid="patch-schedule-save"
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

      <div style={sectionStyle} data-testid="patch-start-panel">
        <strong style={{ fontSize: 13 }}>Start an ad-hoc window</strong>
        <div
          style={{
            display: "grid",
            gridTemplateColumns: "repeat(auto-fit, minmax(170px, 1fr))",
            gap: 8,
          }}
        >
          <label htmlFor={`${uid}-adhoc-start`} style={{ display: "grid", gap: 2 }}>
            Window start
            <input
              id={`${uid}-adhoc-start`}
              type="datetime-local"
              value={adhocStart}
              onChange={(e) => setAdhocStart(e.target.value)}
              style={inputStyle}
            />
          </label>
          <label htmlFor={`${uid}-adhoc-end`} style={{ display: "grid", gap: 2 }}>
            Window end
            <input
              id={`${uid}-adhoc-end`}
              type="datetime-local"
              value={adhocEnd}
              onChange={(e) => setAdhocEnd(e.target.value)}
              style={inputStyle}
            />
          </label>
          <label htmlFor={`${uid}-adhoc-scope`} style={{ display: "grid", gap: 2 }}>
            Ad-hoc scope
            <input
              id={`${uid}-adhoc-scope`}
              type="text"
              value={adhocScope}
              onChange={(e) => setAdhocScope(e.target.value)}
              placeholder={form.scope || "Client-wide patch window"}
              style={inputStyle}
            />
          </label>
        </div>
        {startError ? (
          <span role="alert" style={{ color: "var(--m-danger)" }}>
            {startError}
          </span>
        ) : null}
        {started ? (
          <span role="status" style={{ color: "var(--m-text)" }}>
            {started}
          </span>
        ) : null}
        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
          <Button
            type="button"
            variant="primary"
            size="sm"
            disabled={starting || !canEdit || !workflowId}
            onClick={() => void startWindow()}
            data-testid="patch-start-button"
          >
            {starting ? "Starting…" : "Start ad-hoc window"}
          </Button>
          {!workflowId ? (
            <span style={{ color: "var(--m-text-muted)" }}>
              Install the patch-window prep template first.
            </span>
          ) : null}
        </div>
      </div>

      <div style={sectionStyle} data-testid="patch-history-panel">
        <strong style={{ fontSize: 13 }}>Patch-window history</strong>
        {viewUnavailable ? (
          <span role="alert" style={{ color: "var(--m-danger)" }}>
            Patch-window history is unavailable.
          </span>
        ) : view && view.history.length > 0 ? (
          <div style={{ display: "grid", gap: 6 }}>
            {view.history.map((window) => renderWindow(window, "patch-history-row"))}
          </div>
        ) : (
          <span style={{ color: "var(--m-text-muted)" }}>
            No patch windows recorded yet.
          </span>
        )}
      </div>
    </section>
  );
}
