"use client";

// New-device onboarding start form and status (issue #410).
//
// On a client record the panel starts the shipped `new-device-onboarding`
// workflow either for a new device (the server creates the asset through the
// normal asset path and refuses duplicate tags/serials as a typed conflict)
// or for an existing client asset (the server links it). On an asset record
// it shows that device's latest onboarding run status and a link to the run
// timeline. Nothing here deploys an agent, prints a label or copies secrets.

import { Badge, Button, Spinner } from "@marula-core/ui";
import Link from "next/link";
import { useCallback, useEffect, useId, useState } from "react";
import { api } from "../../lib/api";
import {
  listWorkflowDocuments,
  runWorkflowDocument,
  type WorkflowDocumentView,
} from "../../lib/workflow-canvas/api";

interface UntypedClient {
  GET(path: string, opts?: unknown): Promise<{ data?: unknown; error?: unknown }>;
}

const client = api.api as unknown as UntypedClient;

interface SiteRow {
  id: string;
  name: string;
}

interface AssetRow {
  id: string;
  tag: string;
  name: string;
  client_id?: string | null;
}

interface RunRow {
  id: string;
  rule_id?: string | null;
  status: string;
  subject_id?: string | null;
  created_at?: string;
}

function newKey(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) return crypto.randomUUID();
  return `device-onboarding-${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
}

function statusLabel(status: string): string {
  switch (status) {
    case "running":
      return "In progress";
    case "waiting":
      return "Waiting for a person";
    case "succeeded":
      return "Complete";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Stopped";
    default:
      return status;
  }
}

export function NewDeviceOnboardingPanel({
  clientId,
  assetId,
  className,
}: {
  clientId?: string;
  assetId?: string;
  className?: string;
}) {
  const uid = useId();
  const [workflows, setWorkflows] = useState<WorkflowDocumentView[] | null>(null);
  const [sites, setSites] = useState<SiteRow[]>([]);
  const [assets, setAssets] = useState<AssetRow[]>([]);
  const [runs, setRuns] = useState<RunRow[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [startedAssetId, setStartedAssetId] = useState<string | null>(null);
  const [startedMessage, setStartedMessage] = useState<string | null>(null);
  const [existingAssetId, setExistingAssetId] = useState("");
  const [siteId, setSiteId] = useState("");
  const [deviceName, setDeviceName] = useState("");
  const [deviceType, setDeviceType] = useState("device");
  const [deviceTag, setDeviceTag] = useState("");
  const [deviceSerial, setDeviceSerial] = useState("");
  const [monitoringProvider, setMonitoringProvider] = useState("");
  const [monitoringReference, setMonitoringReference] = useState("");
  const [assigneeId, setAssigneeId] = useState("");
  const [dueDate, setDueDate] = useState("");

  const load = useCallback(async () => {
    try {
      const docs = await listWorkflowDocuments();
      const matching = docs.filter(
        (doc) => doc.template_key === "new-device-onboarding" && doc.archived_at == null,
      );
      setWorkflows(matching);
      if (matching.length === 0) return;
      if (clientId) {
        const [sitesOut, assetsOut, runsOut] = await Promise.allSettled([
          client.GET("/api/v1/clients/{id}/sites", { params: { path: { id: clientId } } }),
          client.GET("/api/v1/assets", { params: { query: { client_id: clientId } } }),
          client.GET("/api/v1/workflows/runs", {
            params: { query: { subject_kind: "asset", limit: "100" } },
          }),
        ]);
        if (sitesOut.status === "fulfilled" && Array.isArray(sitesOut.value.data)) {
          setSites(sitesOut.value.data as SiteRow[]);
        }
        if (assetsOut.status === "fulfilled" && Array.isArray(assetsOut.value.data)) {
          setAssets(assetsOut.value.data as AssetRow[]);
        }
        if (runsOut.status === "fulfilled") {
          const data = runsOut.value.data as { runs?: RunRow[] } | undefined;
          setRuns(Array.isArray(data?.runs) ? data.runs : []);
        }
      }
      if (assetId) {
        const runsOut = await client.GET("/api/v1/workflows/runs", {
          params: {
            query: { subject_kind: "asset", subject_id: assetId, limit: "20" },
          },
        });
        const data = runsOut.data as { runs?: RunRow[] } | undefined;
        setRuns(Array.isArray(data?.runs) ? data.runs : []);
      }
    } catch (e) {
      setWorkflows([]);
      setError(e instanceof Error ? e.message : "Could not load device onboarding.");
    }
  }, [assetId, clientId]);

  useEffect(() => {
    void load();
  }, [load]);

  if (workflows === null) return null;
  if (workflows.length === 0) return null;

  const workflowIds = new Set(workflows.map((workflow) => workflow.id));
  const relevantRuns = runs.filter(
    (run) => run.rule_id == null || workflowIds.has(run.rule_id),
  );

  if (assetId) {
    const latest = relevantRuns[0] ?? null;
    const status = latest?.status ?? "not_started";
    return (
      <section
        aria-label="Device onboarding status"
        data-testid="device-onboarding-status"
        className={className}
        style={{
          border: "1px solid var(--m-border)",
          borderRadius: 12,
          background: "var(--m-surface)",
          padding: 12,
          fontSize: 12,
          display: "grid",
          gap: 6,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
          <strong style={{ fontSize: 13 }}>Onboarding status</strong>
          <Badge tone={status === "failed" ? "danger" : status === "succeeded" ? "success" : "neutral"}>
            {latest ? statusLabel(status) : "Not started"}
          </Badge>
          {latest ? (
            <Link href={`/automations/runs/${encodeURIComponent(latest.id)}`} style={{ color: "var(--m-primary)" }}>
              Open run timeline
            </Link>
          ) : null}
          <Link href="/automations/tasks" style={{ color: "var(--m-primary)" }}>
            My tasks
          </Link>
        </div>
      </section>
    );
  }

  if (!clientId) return null;
  const enabledWorkflow =
    workflows.find((workflow) => workflow.enabled && workflow.lifecycle_state !== "blocked") ??
    null;
  const clientAssetIds = new Set(assets.map((asset) => asset.id));
  if (startedAssetId) clientAssetIds.add(startedAssetId);
  const clientRuns = relevantRuns
    .filter((run) => run.subject_id != null && clientAssetIds.has(run.subject_id))
    .slice(0, 5);

  if (enabledWorkflow === null) {
    return (
      <section
        aria-label="New-device onboarding"
        data-testid="device-onboarding-panel"
        className={className}
        style={{
          border: "1px solid var(--m-border)",
          borderRadius: 12,
          background: "var(--m-surface)",
          padding: 12,
          fontSize: 12,
          display: "grid",
          gap: 6,
        }}
      >
        <strong style={{ fontSize: 13 }}>New-device onboarding</strong>
        <span style={{ color: "var(--m-text-secondary)" }}>
          The new-device onboarding workflow is installed but not enabled. Enable it in the
          workflow studio to start onboarding from this client.
        </span>
      </section>
    );
  }

  const submit = async () => {
    setError(null);
    setStartedMessage(null);
    const linked = existingAssetId.trim();
    if (linked === "" && (deviceName.trim() === "" || deviceTag.trim() === "")) {
      setError("Device name and asset tag are required when creating a new device.");
      return;
    }
    const inputs: Record<string, unknown> = { client_id: clientId };
    if (linked !== "") {
      inputs.existing_asset_id = linked;
    } else {
      inputs.device_name = deviceName.trim();
      inputs.device_type = deviceType.trim() === "" ? "device" : deviceType.trim();
      inputs.device_tag = deviceTag.trim();
      if (siteId !== "") inputs.site_id = siteId;
      if (deviceSerial.trim() !== "") inputs.device_serial = deviceSerial.trim();
    }
    if (monitoringProvider.trim() !== "") inputs.monitoring_provider = monitoringProvider.trim();
    if (monitoringReference.trim() !== "") inputs.monitoring_reference = monitoringReference.trim();
    if (assigneeId.trim() !== "") inputs.assignee_id = assigneeId.trim();
    if (dueDate.trim() !== "") inputs.follow_up_due_date = dueDate.trim();
    setBusy(true);
    try {
      const started = await runWorkflowDocument(enabledWorkflow.id, {
        subject_kind: "asset",
        ...(linked !== "" ? { subject_id: linked } : {}),
        inputs,
        idempotency_key: newKey(),
      });
      const asset = started.subject_id ?? (linked !== "" ? linked : null);
      setStartedAssetId(asset);
      setStartedMessage(
        linked !== ""
          ? "Onboarding started for the linked asset."
          : "Onboarding started and the device asset was registered.",
      );
      setDeviceName("");
      setDeviceTag("");
      setDeviceSerial("");
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not start device onboarding.");
    } finally {
      setBusy(false);
    }
  };

  const fieldStyle = {
    height: 32,
    border: "1px solid var(--m-input)",
    borderRadius: 6,
    background: "var(--m-surface)",
    color: "var(--m-text)",
    padding: "0 8px",
  } as const;

  return (
    <section
      aria-label="New-device onboarding"
      data-testid="device-onboarding-panel"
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
      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
        <strong style={{ fontSize: 13 }}>New-device onboarding</strong>
        <Badge tone={enabledWorkflow.definition.execution_mode === "ai_augmented" ? "warning" : "neutral"}>
          {enabledWorkflow.definition.execution_mode === "ai_augmented" ? "AI-assisted" : "Deterministic"}
        </Badge>
        <span style={{ color: "var(--m-text-muted)" }}>{enabledWorkflow.name}</span>
      </div>
      <p style={{ margin: 0, color: "var(--m-text-secondary)" }}>
        Register a new device or link an existing client asset, then track labelling, management,
        access references and follow-up tasks. A duplicate tag or serial is refused before a second
        asset is created.
      </p>
      {error !== null ? (
        <p role="alert" style={{ margin: 0, color: "var(--m-danger)" }}>
          {error}
        </p>
      ) : null}
      {startedMessage !== null ? (
        <p role="status" style={{ margin: 0, color: "var(--m-text-secondary)" }}>
          {startedMessage}{" "}
          {startedAssetId !== null ? (
            <Link href={`/assets/${encodeURIComponent(startedAssetId)}`} style={{ color: "var(--m-primary)" }}>
              Open asset
            </Link>
          ) : null}
        </p>
      ) : null}
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void submit();
        }}
        style={{ display: "grid", gap: 8 }}
      >
        <label htmlFor={`${uid}-existing`} style={{ display: "grid", gap: 2 }}>
          Existing asset (optional — link instead of creating)
          <select
            id={`${uid}-existing`}
            value={existingAssetId}
            onChange={(event) => setExistingAssetId(event.target.value)}
            style={fieldStyle}
          >
            <option value="">Create a new device asset</option>
            {assets.map((asset) => (
              <option key={asset.id} value={asset.id}>
                {asset.tag} — {asset.name}
              </option>
            ))}
          </select>
        </label>
        {existingAssetId === "" ? (
          <div style={{ display: "grid", gap: 8, gridTemplateColumns: "repeat(auto-fit, minmax(180px, 1fr))" }}>
            <label htmlFor={`${uid}-name`} style={{ display: "grid", gap: 2 }}>
              Device name *
              <input
                id={`${uid}-name`}
                value={deviceName}
                onChange={(event) => setDeviceName(event.target.value)}
                style={fieldStyle}
              />
            </label>
            <label htmlFor={`${uid}-tag`} style={{ display: "grid", gap: 2 }}>
              Asset tag *
              <input
                id={`${uid}-tag`}
                value={deviceTag}
                onChange={(event) => setDeviceTag(event.target.value)}
                style={fieldStyle}
              />
            </label>
            <label htmlFor={`${uid}-type`} style={{ display: "grid", gap: 2 }}>
              Device type
              <input
                id={`${uid}-type`}
                value={deviceType}
                onChange={(event) => setDeviceType(event.target.value)}
                style={fieldStyle}
              />
            </label>
            <label htmlFor={`${uid}-serial`} style={{ display: "grid", gap: 2 }}>
              Serial number
              <input
                id={`${uid}-serial`}
                value={deviceSerial}
                onChange={(event) => setDeviceSerial(event.target.value)}
                style={fieldStyle}
              />
            </label>
            <label htmlFor={`${uid}-site`} style={{ display: "grid", gap: 2 }}>
              Site
              <select
                id={`${uid}-site`}
                value={siteId}
                onChange={(event) => setSiteId(event.target.value)}
                style={fieldStyle}
              >
                <option value="">No site</option>
                {sites.map((site) => (
                  <option key={site.id} value={site.id}>
                    {site.name}
                  </option>
                ))}
              </select>
            </label>
          </div>
        ) : null}
        <div style={{ display: "grid", gap: 8, gridTemplateColumns: "repeat(auto-fit, minmax(180px, 1fr))" }}>
          <label htmlFor={`${uid}-provider`} style={{ display: "grid", gap: 2 }}>
            Monitoring or management tool
            <input
              id={`${uid}-provider`}
              value={monitoringProvider}
              onChange={(event) => setMonitoringProvider(event.target.value)}
              style={fieldStyle}
            />
          </label>
          <label htmlFor={`${uid}-reference`} style={{ display: "grid", gap: 2 }}>
            Management reference
            <input
              id={`${uid}-reference`}
              value={monitoringReference}
              onChange={(event) => setMonitoringReference(event.target.value)}
              style={fieldStyle}
            />
          </label>
          <label htmlFor={`${uid}-assignee`} style={{ display: "grid", gap: 2 }}>
            Follow-up assignee (user id)
            <input
              id={`${uid}-assignee`}
              value={assigneeId}
              onChange={(event) => setAssigneeId(event.target.value)}
              style={fieldStyle}
            />
          </label>
          <label htmlFor={`${uid}-due`} style={{ display: "grid", gap: 2 }}>
            Follow-up due date
            <input
              id={`${uid}-due`}
              type="date"
              value={dueDate}
              onChange={(event) => setDueDate(event.target.value)}
              style={fieldStyle}
            />
          </label>
        </div>
        <div>
          <Button
            type="submit"
            variant="primary"
            size="sm"
            disabled={busy}
            data-testid="device-onboarding-start"
          >
            {busy ? <Spinner /> : null} Start device onboarding
          </Button>
        </div>
      </form>
      {clientRuns.length > 0 ? (
        <div data-testid="device-onboarding-runs" style={{ display: "grid", gap: 4 }}>
          <strong style={{ fontSize: 12 }}>Recent onboarding runs</strong>
          {clientRuns.map((run) => (
            <div key={run.id} style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
              <Badge tone={run.status === "failed" ? "danger" : run.status === "succeeded" ? "success" : "neutral"}>
                {statusLabel(run.status)}
              </Badge>
              {run.subject_id ? (
                <Link href={`/assets/${encodeURIComponent(run.subject_id)}`} style={{ color: "var(--m-primary)" }}>
                  Open asset
                </Link>
              ) : null}
              <Link href={`/automations/runs/${encodeURIComponent(run.id)}`} style={{ color: "var(--m-primary)" }}>
                Open run timeline
              </Link>
            </div>
          ))}
        </div>
      ) : null}
    </section>
  );
}
