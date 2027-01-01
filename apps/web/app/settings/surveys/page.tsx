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

export default function SurveysSettingsPage() {
  const auth = useRequireAuth();
  const authed = auth.status === "authed";
  const isAdmin = (auth.me?.permissions ?? []).includes("special:manage_plugins") ||
    (auth.me?.permissions ?? []).includes("settings:manage");

  const [workflow, setWorkflow] = useState<WorkflowDocumentView | null>(null);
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
  const [dirty, setDirty] = useState(false);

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
      const doc =
        matches.find((d) => d.name === "CSAT survey on close") ?? matches[0] ?? null;
      setWorkflow(doc);
      if (doc) {
        setSend(doc.enabled);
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
      }
      const registryRows =
        (transportRes.data as { settings?: Array<{ key: string; default?: unknown }> } | undefined)
          ?.settings ?? [];
      const transportRow = registryRows.find((d) => d.key === "email.transport");
      setTransport(
        (values.find((v) => v.key === "email.transport")?.value as string) ??
          (typeof transportRow?.default === "string" ? transportRow.default : "none"),
      );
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
  }, [authed]);

  useEffect(() => {
    void load();
  }, [load]);

  async function save() {
    if (!workflow) return;
    setBusy(true);
    setNotice(null);
    try {
      const next: WorkflowDocumentView = {
        ...workflow,
        definition: {
          ...workflow.definition,
          inputs: Array.isArray(workflow.definition.inputs)
            ? [...workflow.definition.inputs]
            : [],
        },
      };
      setInputDefault(next, INPUT_KEYS.interval, Number(interval));
      setInputDefault(next, INPUT_KEYS.ttl, Number(ttl));
      setInputDefault(next, INPUT_KEYS.quietFrom, quietFrom);
      setInputDefault(next, INPUT_KEYS.quietUntil, quietUntil);
      setInputDefault(next, INPUT_KEYS.delay, delay);
      const saved = await updateWorkflowDocument(workflow.id, {
        definition: next.definition,
        enabled: send,
        expected_revision: workflow.revision,
      });
      setWorkflow(saved);
      setSend(saved.enabled);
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

  const noTransport = transport === "none";
  const quietSet = quietFrom !== "" && quietUntil !== "";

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
        ) : (
          <p role="status" className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
            The {TEMPLATE_KEY} default workflow is not installed for this
            workspace yet. Reload after the upgrade sync completes.
          </p>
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
                setDirty(true);
              }}
              disabled={!isAdmin || !send}
              data-testid="csat-min-interval"
            />
            <FieldHint>168 = at most one survey per client per week.</FieldHint>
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
                setDirty(true);
              }}
              disabled={!isAdmin || !send}
              data-testid="csat-token-ttl"
            />
            <FieldHint>Links work once, within this window.</FieldHint>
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
                setDirty(true);
              }}
              disabled={!isAdmin || !send}
              data-testid="csat-quiet-from"
            />
          </div>
          <div className="grid gap-1">
            <Label htmlFor="csat-quiet-until">Quiet hours end</Label>
            <Input
              id="csat-quiet-until"
              type="time"
              value={quietUntil}
              onChange={(e) => {
                setQuietUntil(e.target.value);
                setDirty(true);
              }}
              disabled={!isAdmin || !send}
              data-testid="csat-quiet-until"
            />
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
              setDirty(true);
            }}
            disabled={!isAdmin || !send}
            data-testid="csat-delay"
          />
          <FieldHint>
            Leave empty to send once quiet hours allow. A delay adds wait time
            before the survey becomes due.
          </FieldHint>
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
