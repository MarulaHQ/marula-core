"use client";
/**
 * /settings/surveys — CSAT survey configuration.
 *
 * The survey policy lives in the seeded `ticket-closed-csat` default workflow:
 * its enabled state is the send-on-resolve switch and its
 * inputs are the interval, link validity, quiet hours and delay. This page is
 * a focused editor for those workflow inputs; advanced edits stay in Workflow
 * Studio. Honest states: when the mail transport is `none` the page says
 * plainly that no surveys will be sent.
 *
 * Non-purpose: response data and rollups (Scorecards page owns those) and
 * the transport selection itself (Email page owns that).
 */
import { useCallback, useEffect, useState } from "react";
import { Button, Card, FieldHint, Input, Label } from "@marula-core/ui";
import { api, useRequireAuth } from "../../../lib/api";
import { SettingsHeader } from "../../../components/settings/settings-shell";
import {
  listWorkflowDocuments,
  updateWorkflowDocument,
  type WorkflowDocumentView,
} from "../../../lib/workflow-canvas/api";

const TEMPLATE_KEY = "ticket-closed-csat";

const INPUT_KEYS = {
  interval: "min_interval_hours",
  ttl: "token_ttl_days",
  quietFrom: "quiet_from",
  quietUntil: "quiet_until",
  delay: "delay",
} as const;

type OrgValue = { key: string; value: unknown };

function inputDefault(doc: WorkflowDocumentView, key: string): unknown {
  const inputs = doc.definition.inputs;
  if (!Array.isArray(inputs)) return undefined;
  const row = inputs.find(
    (input): input is { key?: unknown; default?: unknown } =>
      typeof input === "object" && input !== null && (input as { key?: unknown }).key === key,
  );
  return row?.default;
}

function setInputDefault(doc: WorkflowDocumentView, key: string, value: unknown) {
  const inputs = Array.isArray(doc.definition.inputs) ? doc.definition.inputs : [];
  doc.definition.inputs = inputs.map((input) => {
    if (
      typeof input !== "object" ||
      input === null ||
      (input as { key?: unknown }).key !== key
    ) {
      return input;
    }
    return { ...(input as Record<string, unknown>), default: value };
  });
}

const POLICY_BINDINGS = [
  { input: INPUT_KEYS.interval, param: "minIntervalHours" },
  { input: INPUT_KEYS.ttl, param: "tokenTtlDays" },
  { input: INPUT_KEYS.quietFrom, param: "quietFrom" },
  { input: INPUT_KEYS.quietUntil, param: "quietUntil" },
  { input: INPUT_KEYS.delay, param: "delay" },
] as const;

function inputRefTarget(value: unknown): string | null {
  if (typeof value !== "object" || value === null) return null;
  const ref = (value as { $ref?: unknown }).$ref;
  if (typeof ref !== "object" || ref === null) return null;
  const { from, path } = ref as { from?: unknown; path?: unknown };
  if (from !== "inputs" || typeof path !== "string") return null;
  return path.split(".")[0] ?? null;
}

// This editor writes the seeded input defaults and assumes the csat.request
// node reads every policy field from those inputs. A customization that
// removes an input definition or replaces a parameter reference with a
// literal no longer honors those writes; keep the fields read-only and point
// the administrator at Workflow Studio instead of saving a no-op.
function workflowSupportsPolicyEditor(doc: WorkflowDocumentView): boolean {
  const inputs = doc.definition.inputs;
  if (!Array.isArray(inputs)) return false;
  const inputKeys = new Set(
    inputs
      .map((input) =>
        typeof input === "object" && input !== null
          ? (input as { key?: unknown }).key
          : undefined,
      )
      .filter((key): key is string => typeof key === "string"),
  );
  if (!POLICY_BINDINGS.every(({ input }) => inputKeys.has(input))) return false;
  const nodes = doc.definition.nodes;
  if (!Array.isArray(nodes)) return false;
  const csatNodes = nodes.filter((node) => node.node_type === "csat.request");
  if (csatNodes.length === 0) return false;
  return csatNodes.every((node) => {
    const params =
      typeof node.params === "object" && node.params !== null
        ? (node.params as Record<string, unknown>)
        : {};
    return POLICY_BINDINGS.every(
      ({ input, param }) => inputRefTarget(params[param]) === input,
    );
  });
}

type FieldErrors = Partial<
  Record<"interval" | "ttl" | "quietFrom" | "quietUntil" | "delay", string>
>;

const MAX_DELAY_SECONDS = 365 * 86_400;

function delayError(raw: string): string | null {
  const value = raw.trim();
  if (value === "") return null;
  if (/^\d+$/.test(value)) {
    return Number(value) <= MAX_DELAY_SECONDS
      ? null
      : "Delay may be at most 365 days.";
  }
  const match = /^(\d+)([smhd])$/.exec(value);
  if (!match) return "Use a delay such as 30m, 24h or 7d.";
  const multipliers: Record<string, number> = { s: 1, m: 60, h: 3_600, d: 86_400 };
  const amount = Number(match[1]);
  const unit = match[2] ?? "";
  const seconds = amount * (multipliers[unit] ?? 0);
  return Number.isSafeInteger(seconds) && seconds <= MAX_DELAY_SECONDS
    ? null
    : "Delay may be at most 365 days.";
}

function timeError(raw: string): string | null {
  if (raw === "") return null;
  return /^([01]\d|2[0-3]):[0-5]\d$/.test(raw)
    ? null
    : "Use a time in HH:MM format.";
}

export default function SurveysSettingsPage() {
  const auth = useRequireAuth();
  const authed = auth.status === "authed";
  // Saving edits the ticket-closed-csat workflow document, whose route
  // requires admin:edit. Loading uses admin:view; other admin grants stay
  // read-only here instead of surfacing a save the API would reject.
  const isAdmin = (auth.me?.permissions ?? []).includes("admin:edit");

  const [workflow, setWorkflow] = useState<WorkflowDocumentView | null>(null);
  const [choices, setChoices] = useState<WorkflowDocumentView[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [send, setSend] = useState(false);
  const [interval, setInterval] = useState("168");
  const [ttl, setTtl] = useState("14");
  const [quietFrom, setQuietFrom] = useState("");
  const [quietUntil, setQuietUntil] = useState("");
  const [delay, setDelay] = useState("");
  const [transport, setTransport] = useState("none");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [errors, setErrors] = useState<FieldErrors>({});
  const [dirty, setDirty] = useState(false);

  const fillFromDocument = useCallback((doc: WorkflowDocumentView) => {
    const defInterval = inputDefault(doc, INPUT_KEYS.interval);
    const defTtl = inputDefault(doc, INPUT_KEYS.ttl);
    const defQuietFrom = inputDefault(doc, INPUT_KEYS.quietFrom);
    const defQuietUntil = inputDefault(doc, INPUT_KEYS.quietUntil);
    const defDelay = inputDefault(doc, INPUT_KEYS.delay);
    setInterval(String(defInterval ?? 168));
    setTtl(String(defTtl ?? 14));
    setQuietFrom(typeof defQuietFrom === "string" ? defQuietFrom : "");
    setQuietUntil(typeof defQuietUntil === "string" ? defQuietUntil : "");
    setDelay(typeof defDelay === "string" ? defDelay : "");
  }, []);

  const load = useCallback(async () => {
    if (!authed) return;
    setLoading(true);
    setLoadError(null);
    try {
      const [orgRes, transportRes, docs] = await Promise.all([
        api.api.GET("/api/v1/settings/org"),
        api.api.GET("/api/v1/settings/registry"),
        listWorkflowDocuments(),
      ]);
      const values = (orgRes.data ?? []) as OrgValue[];
      const matches = docs.filter(
        (d) => d.template_key === TEMPLATE_KEY && d.lifecycle_state !== "archived",
      );
      setChoices(matches);
      // Names are editable and multiple installs can share the template key,
      // so only a single match identifies the seeded workflow on its own.
      // More than one requires an explicit choice below.
      const doc = matches.length === 1 ? (matches[0] ?? null) : null;
      setWorkflow(doc);
      if (doc) {
        setSend(doc.enabled);
        fillFromDocument(doc);
      } else {
        setSend(false);
      }
      const registryRows =
        (transportRes.data as { settings?: Array<{ key: string; default?: unknown }> } | undefined)
          ?.settings ?? [];
      const transportRow = registryRows.find((d) => d.key === "email.transport");
      setTransport(
        (values.find((v) => v.key === "email.transport")?.value as string) ??
          (typeof transportRow?.default === "string" ? transportRow.default : "none"),
      );
      setErrors({});
      setDirty(false);
      setNotice(null);
    } catch (error) {
      setWorkflow(null);
      setLoadError(
        (error as { message?: string }).message ?? "Could not load the survey workflow.",
      );
    } finally {
      setLoading(false);
    }
  }, [authed, fillFromDocument]);

  useEffect(() => {
    void load();
  }, [load]);

  function chooseWorkflow(id: string) {
    const doc = choices.find((choice) => choice.id === id) ?? null;
    setWorkflow(doc);
    if (doc) {
      setSend(doc.enabled);
      fillFromDocument(doc);
    }
    setErrors({});
    setDirty(false);
    setNotice(null);
  }

  async function save() {
    if (!workflow) return;
    // Turning sending off (or editing a workflow that no longer binds its
    // policy to the seeded inputs) must not validate or replace the stored
    // definition: disabling has to work even when the draft is invalid or the
    // workflow was customized in Workflow Studio.
    const definitionUnchanged = !send || !workflowSupportsPolicyEditor(workflow);
    const enabledChanged = send !== workflow.enabled;
    if (definitionUnchanged && !enabledChanged) {
      setErrors({});
      setNotice(null);
      setDirty(false);
      return;
    }
    let intervalNumber = Number(interval.trim());
    let ttlNumber = Number(ttl.trim());
    if (!definitionUnchanged) {
      const nextErrors: FieldErrors = {};
      const intervalText = interval.trim();
      intervalNumber = Number(intervalText);
      if (
        intervalText === "" ||
        !Number.isInteger(intervalNumber) ||
        intervalNumber < 0 ||
        intervalNumber > 8_760
      ) {
        nextErrors.interval = "Enter a whole number of hours from 0 to 8760.";
      }
      const ttlText = ttl.trim();
      ttlNumber = Number(ttlText);
      if (
        ttlText === "" ||
        !Number.isInteger(ttlNumber) ||
        ttlNumber < 1 ||
        ttlNumber > 90
      ) {
        nextErrors.ttl = "Enter a whole number of days from 1 to 90.";
      }
      const fromError = timeError(quietFrom);
      const untilError = timeError(quietUntil);
      if (fromError) nextErrors.quietFrom = fromError;
      if (untilError) nextErrors.quietUntil = untilError;
      if (!fromError && !untilError && (quietFrom === "") !== (quietUntil === "")) {
        if (quietFrom === "") {
          nextErrors.quietFrom = "Set both quiet-hour bounds or leave both empty.";
        } else {
          nextErrors.quietUntil = "Set both quiet-hour bounds or leave both empty.";
        }
      }
      const delayProblem = delayError(delay);
      if (delayProblem) nextErrors.delay = delayProblem;
      if (Object.keys(nextErrors).length > 0) {
        setErrors(nextErrors);
        setNotice(null);
        return;
      }
    }
    setErrors({});
    setBusy(true);
    setNotice(null);
    try {
      let saved: WorkflowDocumentView;
      if (definitionUnchanged) {
        saved = await updateWorkflowDocument(workflow.id, {
          ...(enabledChanged ? { enabled: send } : {}),
          expected_revision: workflow.revision,
        });
      } else {
        const next: WorkflowDocumentView = {
          ...workflow,
          definition: {
            ...workflow.definition,
            inputs: Array.isArray(workflow.definition.inputs)
              ? [...workflow.definition.inputs]
              : [],
          },
        };
        setInputDefault(next, INPUT_KEYS.interval, intervalNumber);
        setInputDefault(next, INPUT_KEYS.ttl, ttlNumber);
        setInputDefault(next, INPUT_KEYS.quietFrom, quietFrom);
        setInputDefault(next, INPUT_KEYS.quietUntil, quietUntil);
        setInputDefault(next, INPUT_KEYS.delay, delay);
        saved = await updateWorkflowDocument(workflow.id, {
          definition: next.definition,
          ...(enabledChanged ? { enabled: send } : {}),
          expected_revision: workflow.revision,
        });
      }
      setWorkflow(saved);
      setSend(saved.enabled);
      fillFromDocument(saved);
      setNotice("Saved");
      setDirty(false);
    } catch (error) {
      const detail =
        (error as { message?: string }).message ?? "Save failed — try again";
      setNotice(detail);
    } finally {
      setBusy(false);
    }
  }

  const clearError = (field: keyof FieldErrors) => {
    setErrors((current) => {
      if (!(field in current)) return current;
      const next = { ...current };
      delete next[field];
      return next;
    });
  };

  const noTransport = transport === "none";
  const quietSet = quietFrom !== "" && quietUntil !== "";
  const policyEditable = workflow !== null && workflowSupportsPolicyEditor(workflow);
  const policyReadOnly = workflow !== null && !policyEditable;

  return (
    <div className="grid gap-6 max-w-2xl">
      <SettingsHeader
        title="Surveys"
        description="Send a satisfaction survey by email whenever a ticket resolves. Responses land on the scorecards for the client and the tech."
      />

      <Card className="p-5 grid gap-4">
        <div className="grid gap-1">
          <h2 className="text-sm font-semibold">Send on resolve</h2>
          <FieldHint>
            Runs the <strong>{TEMPLATE_KEY}</strong> default workflow on ticket
            close. Turning it off stops new survey requests. Surveys already
            scheduled for later still send when due.
          </FieldHint>
        </div>
        {workflow ? (
          <a
            href={`/automations/canvas?rule=${workflow.id}`}
            className="text-[13px] underline underline-offset-2"
            style={{ color: "var(--m-accent-text)" }}
          >
            Open in Workflow Studio
          </a>
        ) : loading ? (
          <p role="status" className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
            Loading the survey workflow…
          </p>
        ) : loadError ? (
          <div role="alert" className="grid gap-2 text-[13px]" style={{ color: "var(--m-danger)" }}>
            <p>{loadError}</p>
            <div>
              <Button variant="secondary" size="sm" onClick={() => void load()} data-testid="csat-retry">
                Retry
              </Button>
            </div>
          </div>
        ) : choices.length <= 1 ? (
          <p role="status" className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
            The {TEMPLATE_KEY} default workflow is not installed for this
            workspace yet. Reload after the upgrade sync completes.
          </p>
        ) : null}
        {!loading && !loadError && choices.length > 1 && (
          <div
            role="status"
            data-testid="csat-workflow-choose"
            className="grid gap-2 rounded-[var(--m-radius-control)] border p-3 text-[13px]"
            style={{ borderColor: "var(--m-border)", color: "var(--m-text-muted)" }}
          >
            <p>
              More than one {TEMPLATE_KEY} workflow is installed. Choose the
              one this page edits.
            </p>
            <select
              aria-label="Survey workflow to edit"
              data-testid="csat-workflow-select"
              value={workflow?.id ?? ""}
              onChange={(e) => chooseWorkflow(e.target.value)}
              style={{
                border: "1px solid var(--m-border)",
                background: "var(--m-surface)",
                color: "var(--m-text)",
              }}
              className="rounded-[var(--m-radius-control)] px-2 py-1.5 text-[13px]"
            >
              <option value="">Choose a workflow…</option>
              {choices.map((choice) => (
                <option key={choice.id} value={choice.id}>
                  {choice.name} — {choice.enabled ? "sending on" : "sending off"}
                  {choice.lifecycle_state ? ` (${choice.lifecycle_state})` : ""}
                </option>
              ))}
            </select>
          </div>
        )}
        {policyReadOnly && (
          <div
            role="status"
            data-testid="csat-customized"
            className="rounded-[var(--m-radius-control)] border p-3 text-[13px]"
            style={{ borderColor: "var(--m-border)", color: "var(--m-text-muted)" }}
          >
            This workflow has been customized beyond the seeded survey inputs.
            Edit its survey policy in Workflow Studio; this page can only turn
            sending on or off.
          </div>
        )}
        <label className="flex items-center gap-2 text-[13px]">
          <input
            type="checkbox"
            checked={send}
            onChange={(e) => {
              setSend(e.target.checked);
              setDirty(true);
            }}
            disabled={!isAdmin || !workflow}
            data-testid="csat-send-on-resolve"
          />
          Send a satisfaction survey when a ticket resolves
        </label>

        {send && noTransport && (
          <div
            role="status"
            data-testid="csat-not-configured"
            className="rounded-[var(--m-radius-control)] border p-3 text-[13px]"
            style={{ borderColor: "var(--m-border)", color: "var(--m-text-muted)" }}
          >
            Mail transport is set to <strong>none</strong> (Email settings), so
            no surveys are sent and scorecards stay empty. Configure a
            transport to turn this on — nothing is queued in the meantime.
          </div>
        )}

        <div className="grid gap-4 sm:grid-cols-2">
          <div className="grid gap-1">
            <Label htmlFor="csat-interval">Minimum interval per client (hours)</Label>
            <Input
              id="csat-interval"
              type="number"
              min={0}
              max={8760}
              value={interval}
              onChange={(e) => {
                setInterval(e.target.value);
                clearError("interval");
                setDirty(true);
              }}
              disabled={!isAdmin || !send || !policyEditable}
              aria-invalid={Boolean(errors.interval)}
              data-testid="csat-min-interval"
            />
            {errors.interval ? (
              <p role="alert" className="text-[13px]" style={{ color: "var(--m-danger)" }}>
                {errors.interval}
              </p>
            ) : (
              <FieldHint>168 = at most one survey per client per week.</FieldHint>
            )}
          </div>
          <div className="grid gap-1">
            <Label htmlFor="csat-ttl">Response link validity (days)</Label>
            <Input
              id="csat-ttl"
              type="number"
              min={1}
              max={90}
              value={ttl}
              onChange={(e) => {
                setTtl(e.target.value);
                clearError("ttl");
                setDirty(true);
              }}
              disabled={!isAdmin || !send || !policyEditable}
              aria-invalid={Boolean(errors.ttl)}
              data-testid="csat-token-ttl"
            />
            {errors.ttl ? (
              <p role="alert" className="text-[13px]" style={{ color: "var(--m-danger)" }}>
                {errors.ttl}
              </p>
            ) : (
              <FieldHint>Links work once, within this window.</FieldHint>
            )}
          </div>
        </div>

        <div className="grid gap-4 sm:grid-cols-2">
          <div className="grid gap-1">
            <Label htmlFor="csat-quiet-from">Quiet hours start</Label>
            <Input
              id="csat-quiet-from"
              type="time"
              value={quietFrom}
              onChange={(e) => {
                setQuietFrom(e.target.value);
                clearError("quietFrom");
                clearError("quietUntil");
                setDirty(true);
              }}
              disabled={!isAdmin || !send || !policyEditable}
              aria-invalid={Boolean(errors.quietFrom)}
              data-testid="csat-quiet-from"
            />
            {errors.quietFrom ? (
              <p role="alert" className="text-[13px]" style={{ color: "var(--m-danger)" }}>
                {errors.quietFrom}
              </p>
            ) : null}
          </div>
          <div className="grid gap-1">
            <Label htmlFor="csat-quiet-until">Quiet hours end</Label>
            <Input
              id="csat-quiet-until"
              type="time"
              value={quietUntil}
              onChange={(e) => {
                setQuietUntil(e.target.value);
                clearError("quietFrom");
                clearError("quietUntil");
                setDirty(true);
              }}
              disabled={!isAdmin || !send || !policyEditable}
              aria-invalid={Boolean(errors.quietUntil)}
              data-testid="csat-quiet-until"
            />
            {errors.quietUntil ? (
              <p role="alert" className="text-[13px]" style={{ color: "var(--m-danger)" }}>
                {errors.quietUntil}
              </p>
            ) : null}
          </div>
        </div>
        <FieldHint>
          {quietSet
            ? `Surveys arriving inside the window wait until ${quietUntil} (org timezone), then send.`
            : "No quiet window set — surveys send as soon as they are queued."}
        </FieldHint>

        <div className="grid gap-1">
          <Label htmlFor="csat-delay">Delay before sending</Label>
          <Input
            id="csat-delay"
            type="text"
            placeholder="e.g. 24h, 30m"
            value={delay}
            onChange={(e) => {
              setDelay(e.target.value);
              clearError("delay");
              setDirty(true);
            }}
            disabled={!isAdmin || !send || !policyEditable}
            aria-invalid={Boolean(errors.delay)}
            data-testid="csat-delay"
          />
          {errors.delay ? (
            <p role="alert" className="text-[13px]" style={{ color: "var(--m-danger)" }}>
              {errors.delay}
            </p>
          ) : (
            <FieldHint>
              Leave empty to send once quiet hours allow. A delay adds wait time
              before the survey becomes due.
            </FieldHint>
          )}
        </div>

        {notice && (
          <p role="status" className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
            {notice}
          </p>
        )}
        {isAdmin && (
          <div className="flex items-center gap-3">
            <Button onClick={save} disabled={busy || !dirty || !workflow} data-testid="csat-save">
              {busy ? "Saving…" : "Save changes"}
            </Button>
          </div>
        )}
      </Card>
    </div>
  );
}
