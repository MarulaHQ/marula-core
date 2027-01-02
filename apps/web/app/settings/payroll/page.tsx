// /settings/payroll — payroll export foundation (issue 526).
//
// Purpose: the operator surface for exporting APPROVED TIME to a payroll
// provider: connections (sealed write-only credentials), worker and pay-code
// mappings with health, a read-only period preview (included approved
// entries, excluded counts by status, totals, unmapped warnings), the export
// wizard (generate / submit / retry) and paged run history with authenticated
// artifact download.
//
// Boundary: Marula exports approved time only. It does not run payroll,
// calculate withholding or taxes, make direct deposits, or file payroll
// returns — the page says so where the operator starts.
//
// RBAC: `payroll:read` opens the surface; `payroll:manage` is required for
// connections, mappings, generating, submitting, retrying and downloading.
// A member without the read permission gets an honest not-available state and
// no fetches; no dead controls are rendered.
//
// Client boundary: the page owns interactive connection, mapping, preview and
// history state and talks to the payroll API through `lib/payroll.ts`.
//
// Non-purpose: no payroll calculation, no scheduled submission, no provider-
// specific field editors beyond the credential fields the API exposes.

"use client";

import {
  Badge,
  Button,
  Card,
  FieldHint,
  Input,
  Label,
  Spinner,
} from "@marula-core/ui";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { SelectHTMLAttributes } from "react";
import {
  NotAvailable,
  SettingsHeader,
} from "../../../components/settings/settings-shell";
import { useRequireAuth } from "../../../lib/api";
import {
  newPayrollKey,
  payrollApi,
  type MappingHealthView,
  type PayCodeMappingView,
  type PayrollConnectionView,
  type PayrollProviderView,
  type PayrollSettingFieldView,
  type PreviewResponse,
  type RunDetailView,
  type RunSummaryView,
  type WorkerView,
} from "../../../lib/payroll";

const READ = "payroll:read";
const MANAGE = "payroll:manage";
const PAGE_SIZE = 10;

type StatusTone = "neutral" | "success" | "warning" | "danger";

function statusTone(status: string): StatusTone {
  switch (status) {
    case "succeeded":
    case "ready":
      return "success";
    case "held":
      return "warning";
    case "failed":
      return "danger";
    default:
      return "neutral";
  }
}

function statusLabel(status: string): string {
  switch (status) {
    case "ready":
      return "Ready";
    case "succeeded":
      return "Succeeded";
    case "held":
      return "Held";
    case "failed":
      return "Failed";
    case "submitted":
      return "Submitted";
    case "draft":
      return "Draft";
    default:
      return status;
  }
}

function FieldSelect({
  className,
  ...props
}: SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <select
      {...props}
      className={
        className ??
        "h-[var(--m-density-control)] rounded-[var(--m-radius-control)] border px-2 text-[13px]"
      }
      style={{
        borderColor: "var(--m-border)",
        background: "var(--m-surface)",
        color: "var(--m-text)",
      }}
    />
  );
}

function minutesLabel(minutes: number): string {
  const hours = Math.floor(minutes / 60);
  const rem = minutes % 60;
  if (hours === 0) return `${rem}m`;
  return rem === 0 ? `${hours}h` : `${hours}h ${rem}m`;
}

function providerSettingsFields(
  provider: PayrollProviderView | null | undefined,
): PayrollSettingFieldView[] {
  return provider?.settings_fields ?? [];
}

function defaultSettingsFor(provider: PayrollProviderView | null): Record<string, string> {
  const out: Record<string, string> = {};
  for (const field of providerSettingsFields(provider)) {
    if (field.default !== null && field.default !== undefined) {
      out[field.key] = field.default;
    }
  }
  return out;
}

function settingsForConnection(
  conn: PayrollConnectionView,
  provider: PayrollProviderView | null | undefined,
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const field of providerSettingsFields(provider)) {
    const raw = conn.settings?.[field.key];
    if (typeof raw === "string") out[field.key] = raw;
    else if (typeof raw === "number" || typeof raw === "boolean") out[field.key] = String(raw);
    else if (field.default !== null && field.default !== undefined) out[field.key] = field.default;
  }
  return out;
}

export default function PayrollSettingsPage() {
  const auth = useRequireAuth();
  const permissions = auth.me?.permissions ?? [];
  const canRead = permissions.includes(READ) || permissions.includes(MANAGE);
  const canManage = permissions.includes(MANAGE);

  const [providers, setProviders] = useState<PayrollProviderView[] | null>(null);
  const [providersError, setProvidersError] = useState<string | null>(null);
  const [connections, setConnections] = useState<PayrollConnectionView[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);

  // Connection creation and credential-replacement forms.
  const [newProviderKey, setNewProviderKey] = useState("");
  const [newLabel, setNewLabel] = useState("");
  const [newBaseUrl, setNewBaseUrl] = useState("");
  const [newSettings, setNewSettings] = useState<Record<string, string>>({});
  const [newSecrets, setNewSecrets] = useState<Record<string, string>>({});
  const [creating, setCreating] = useState(false);
  const [testingId, setTestingId] = useState<string | null>(null);
  const [editingConnectionId, setEditingConnectionId] = useState<string | null>(null);
  const [editSecrets, setEditSecrets] = useState<Record<string, string>>({});
  const [savingConnection, setSavingConnection] = useState(false);
  const [editConnectionError, setEditConnectionError] = useState<string | null>(null);
  const [editingSettingsConnectionId, setEditingSettingsConnectionId] = useState<string | null>(
    null,
  );
  const [editSettings, setEditSettings] = useState<Record<string, string>>({});
  const [savingSettings, setSavingSettings] = useState(false);
  const [editSettingsError, setEditSettingsError] = useState<string | null>(null);

  // Mappings surface.
  const [mappingConnectionId, setMappingConnectionId] = useState("");
  const [health, setHealth] = useState<MappingHealthView | null>(null);
  const [workerMappings, setWorkerMappings] = useState<WorkerView[]>([]);
  const [payCodeMappings, setPayCodeMappings] = useState<PayCodeMappingView[]>([]);
  const [workerSearch, setWorkerSearch] = useState("");
  const [workerDrafts, setWorkerDrafts] = useState<Record<string, string>>({});
  const [payCodeDrafts, setPayCodeDrafts] = useState<Record<string, string>>({});
  const [savingWorker, setSavingWorker] = useState<string | null>(null);
  const [savedWorker, setSavedWorker] = useState<string | null>(null);
  const [savingPayCode, setSavingPayCode] = useState<string | null>(null);
  const [savedPayCode, setSavedPayCode] = useState<string | null>(null);
  const [mappingError, setMappingError] = useState<string | null>(null);

  // Export wizard.
  const [exportConnectionId, setExportConnectionId] = useState("");
  const [periodFrom, setPeriodFrom] = useState("");
  const [periodTo, setPeriodTo] = useState("");
  const [timezone, setTimezone] = useState("");
  const [preview, setPreview] = useState<PreviewResponse | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [generating, setGenerating] = useState(false);
  const [runResult, setRunResult] = useState<RunDetailView | null>(null);
  const [runError, setRunError] = useState<string | null>(null);
  const [runBusy, setRunBusy] = useState(false);

  // History.
  const [historyStatus, setHistoryStatus] = useState("");
  const [historyOffset, setHistoryOffset] = useState(0);
  const [history, setHistory] = useState<RunSummaryView[] | null>(null);
  const [historyTotal, setHistoryTotal] = useState(0);
  const [historyError, setHistoryError] = useState<string | null>(null);
  const mappingRequestRef = useRef(0);
  const historyRequestRef = useRef(0);
  const previewRequestRef = useRef(0);
  const runRequestRef = useRef(0);
  const mappingConnectionIdRef = useRef(mappingConnectionId);
  const historyStatusRef = useRef(historyStatus);
  const historyOffsetRef = useRef(historyOffset);
  const workerDraftsRef = useRef(workerDrafts);
  const payCodeDraftsRef = useRef(payCodeDrafts);
  const createKeyRef = useRef<{ signature: string; key: string } | null>(null);
  const retryKeyRef = useRef<Record<string, string>>({});

  useEffect(() => {
    mappingConnectionIdRef.current = mappingConnectionId;
  }, [mappingConnectionId]);
  useEffect(() => {
    historyStatusRef.current = historyStatus;
  }, [historyStatus]);
  useEffect(() => {
    historyOffsetRef.current = historyOffset;
  }, [historyOffset]);
  useEffect(() => {
    workerDraftsRef.current = workerDrafts;
  }, [workerDrafts]);
  useEffect(() => {
    payCodeDraftsRef.current = payCodeDrafts;
  }, [payCodeDrafts]);

  const loadConnections = useCallback(async () => {
    const result = await payrollApi.connections();
    if (!result.ok) {
      if (result.forbidden) {
        setConnections(null);
        setLoadError("Payroll is limited to roles granted payroll:read.");
      } else {
        setConnections(null);
        setLoadError(result.message);
      }
      return;
    }
    setConnections(result.data);
    setLoadError(null);
    setEditingConnectionId((prev) =>
      prev !== null && result.data.some((conn) => conn.id === prev) ? prev : null,
    );
    setMappingConnectionId((prev) =>
      prev !== "" && result.data.some((conn) => conn.id === prev)
        ? prev
        : result.data[0]?.id || "",
    );
    setExportConnectionId((prev) =>
      prev !== "" && result.data.some((conn) => conn.id === prev)
        ? prev
        : result.data[0]?.id || "",
    );
  }, []);

  const loadHistory = useCallback(async () => {
    const requestId = ++historyRequestRef.current;
    const status = historyStatusRef.current;
    const offset = historyOffsetRef.current;
    const result = await payrollApi.listRuns({
      status: status === "" ? undefined : status,
      limit: PAGE_SIZE,
      offset,
    });
    if (historyRequestRef.current !== requestId) return;
    if (!result.ok) {
      setHistoryError(result.message);
      return;
    }
    // A shrinking result set can leave the current page empty (for example
    // after submitting the only run on page 2): clamp to the last valid page.
    const maxOffset =
      result.data.total === 0
        ? 0
        : Math.floor((result.data.total - 1) / PAGE_SIZE) * PAGE_SIZE;
    if (offset > maxOffset) {
      historyOffsetRef.current = maxOffset;
      setHistoryOffset(maxOffset);
      return;
    }
    setHistory(result.data.runs);
    setHistoryTotal(result.data.total);
    setHistoryError(null);
  }, []);

  useEffect(() => {
    if (auth.status !== "authed" || !canRead) return;
    let active = true;
    void (async () => {
      const providerResult = await payrollApi.providers();
      if (!active) return;
      if (providerResult.ok) {
        setProviders(providerResult.data.providers);
        setProvidersError(null);
        setNewProviderKey(
          (prev) => prev || providerResult.data.providers[0]?.key || "",
        );
      } else if (providerResult.forbidden) {
        setProvidersError("Payroll is limited to roles granted payroll:read.");
      } else {
        setProvidersError(providerResult.message);
      }
      await loadConnections();
    })();
    return () => {
      active = false;
    };
  }, [auth.status, canRead, loadConnections]);

  useEffect(() => {
    if (auth.status !== "authed" || !canRead) return;
    void loadHistory();
  }, [auth.status, canRead, historyStatus, historyOffset, loadHistory]);

  // Load mapping data whenever the selected mapping connection changes. Clear
  // the previous connection's rows immediately and ignore a superseded
  // response so the new selection never renders the old connection's data.
  useEffect(() => {
    if (auth.status !== "authed" || !canRead) return;
    const requestId = ++mappingRequestRef.current;
    setHealth(null);
    setWorkerMappings([]);
    setPayCodeMappings([]);
    workerDraftsRef.current = {};
    setWorkerDrafts({});
    payCodeDraftsRef.current = {};
    setPayCodeDrafts({});
    setMappingError(null);
    setSavingWorker(null);
    setSavedWorker(null);
    setSavingPayCode(null);
    setSavedPayCode(null);
    setWorkerSearch("");
    if (mappingConnectionId === "") return;
    void (async () => {
      const [healthResult, workersResult, codesResult] = await Promise.all([
        payrollApi.mappingHealth(mappingConnectionId),
        payrollApi.workerMappings(mappingConnectionId, ""),
        payrollApi.payCodeMappings(mappingConnectionId),
      ]);
      if (mappingRequestRef.current !== requestId) return;
      if (!healthResult.ok) {
        setMappingError(healthResult.message);
        return;
      }
      if (!workersResult.ok) {
        setMappingError(workersResult.message);
        return;
      }
      if (!codesResult.ok) {
        setMappingError(codesResult.message);
        return;
      }
      setHealth(healthResult.data);
      setWorkerMappings(workersResult.data.mappings);
      setPayCodeMappings(codesResult.data.mappings);
      const drafts: Record<string, string> = {};
      for (const mapping of workersResult.data.mappings) {
        drafts[mapping.user_id] = mapping.provider_worker_id;
      }
      workerDraftsRef.current = drafts;
      setWorkerDrafts(drafts);
      const codeDrafts: Record<string, string> = {};
      for (const mapping of codesResult.data.mappings) {
        codeDrafts[mapping.source_key] = mapping.provider_pay_code;
      }
      payCodeDraftsRef.current = codeDrafts;
      setPayCodeDrafts(codeDrafts);
      setMappingError(null);
    })();
  }, [auth.status, canRead, mappingConnectionId]);

  // Editing the period/connection/timezone invalidates the old preview and
  // cancels any preview request still in flight.
  useEffect(() => {
    previewRequestRef.current += 1;
    setPreview(null);
    setPreviewError(null);
    setPreviewing(false);
  }, [exportConnectionId, periodFrom, periodTo, timezone]);

  const selectedProvider = useMemo(
    () => (providers ?? []).find((p) => p.key === newProviderKey) ?? null,
    [providers, newProviderKey],
  );

  const selectedConnection = useMemo(
    () => (connections ?? []).find((c) => c.id === exportConnectionId) ?? null,
    [connections, exportConnectionId],
  );

  const mappingConnection = useMemo(
    () => (connections ?? []).find((c) => c.id === mappingConnectionId) ?? null,
    [connections, mappingConnectionId],
  );



  async function createConnection() {
    if (newProviderKey === "" || newLabel.trim() === "") {
      setActionError("Choose a provider and give the connection a label.");
      return;
    }
    setCreating(true);
    setActionError(null);
    setActionNotice(null);
    const settings: Record<string, string> = {};
    for (const field of providerSettingsFields(selectedProvider)) {
      const value = (newSettings[field.key] ?? "").trim();
      if (value !== "") settings[field.key] = value;
    }
    const secrets: Record<string, string> = {};
    for (const [key, value] of Object.entries(newSecrets)) {
      if (value.trim() !== "") secrets[key] = value;
    }
    const result = await payrollApi.createConnection({
      provider_key: newProviderKey,
      label: newLabel.trim(),
      ...(newBaseUrl.trim() === "" ? {} : { base_url: newBaseUrl.trim() }),
      ...(Object.keys(settings).length === 0 ? {} : { settings }),
      ...(Object.keys(secrets).length === 0 ? {} : { secrets }),
    });
    setCreating(false);
    if (!result.ok) {
      setActionError(result.message);
      return;
    }
    setNewLabel("");
    setNewBaseUrl("");
    setNewSettings(defaultSettingsFor(selectedProvider));
    setNewSecrets({});
    setActionNotice(`Created connection “${result.data.label}”.`);
    await loadConnections();
  }

  async function testConnection(id: string) {
    setTestingId(id);
    setActionError(null);
    setActionNotice(null);
    const result = await payrollApi.testConnection(id);
    setTestingId(null);
    if (!result.ok) {
      setActionError(result.message);
      await loadConnections();
      return;
    }
    setActionNotice(
      result.data.ok
        ? `${result.data.detail}`
        : `Connection test failed: ${result.data.detail}`,
    );
    await loadConnections();
  }

  async function deleteConnection(id: string) {
    setActionError(null);
    setActionNotice(null);
    const result = await payrollApi.deleteConnection(id);
    if (!result.ok) {
      setActionError(result.message);
      return;
    }
    setActionNotice("Connection removed.");
    if (editingConnectionId === id) {
      setEditingConnectionId(null);
      setEditSecrets({});
      setEditConnectionError(null);
    }
    if (mappingConnectionId === id) setMappingConnectionId("");
    if (exportConnectionId === id) setExportConnectionId("");
    await loadConnections();
  }

  function startReplaceCredentials(id: string) {
    setEditingConnectionId(id);
    setEditSecrets({});
    setEditConnectionError(null);
    setActionError(null);
    setActionNotice(null);
  }

  function cancelReplaceCredentials() {
    setEditingConnectionId(null);
    setEditSecrets({});
    setEditConnectionError(null);
  }

  async function saveConnectionCredentials(id: string, providerKey: string) {
    const fields =
      (providers ?? []).find((provider) => provider.key === providerKey)?.secret_fields ??
      [];
    const secrets: Record<string, string> = {};
    for (const field of fields) {
      const value = editSecrets[field];
      if (value !== undefined && value.trim() !== "") secrets[field] = value;
    }
    if (Object.keys(secrets).length === 0) {
      setEditConnectionError("Enter at least one credential value to replace.");
      return;
    }
    setSavingConnection(true);
    setEditConnectionError(null);
    const result = await payrollApi.updateConnection(id, { secrets });
    setSavingConnection(false);
    if (!result.ok) {
      setEditConnectionError(result.message);
      return;
    }
    setEditingConnectionId(null);
    setEditSecrets({});
    setActionNotice(`Updated credentials for “${result.data.label}”.`);
    await loadConnections();
  }

  async function clearConnectionCredentials(id: string) {
    setSavingConnection(true);
    setEditConnectionError(null);
    const result = await payrollApi.updateConnection(id, { clear_secrets: true });
    setSavingConnection(false);
    if (!result.ok) {
      setEditConnectionError(result.message);
      return;
    }
    setEditingConnectionId(null);
    setEditSecrets({});
    setActionNotice(`Removed stored credentials for “${result.data.label}”.`);
    await loadConnections();
  }

  function startEditSettings(conn: PayrollConnectionView) {
    if (savingSettings) return;
    const provider = (providers ?? []).find((p) => p.key === conn.provider_key) ?? null;
    setEditingSettingsConnectionId(conn.id);
    setEditSettings(settingsForConnection(conn, provider));
    setEditSettingsError(null);
    setActionError(null);
    setActionNotice(null);
  }

  function cancelEditSettings() {
    setEditingSettingsConnectionId(null);
    setEditSettings({});
    setEditSettingsError(null);
  }

  async function saveConnectionSettings(
    conn: PayrollConnectionView,
    provider: PayrollProviderView | null,
  ) {
    const settings: Record<string, string> = {};
    for (const field of providerSettingsFields(provider)) {
      settings[field.key] = (editSettings[field.key] ?? "").trim();
    }
    setSavingSettings(true);
    setEditSettingsError(null);
    const result = await payrollApi.updateConnection(conn.id, { settings });
    setSavingSettings(false);
    if (!result.ok) {
      setEditSettingsError(result.message);
      return;
    }
    setEditingSettingsConnectionId(null);
    setEditSettings({});
    setActionNotice(`Updated settings for “${result.data.label}”.`);
    await loadConnections();
  }

  const allWorkers = useMemo(() => {
    const mapped = new Map<string, WorkerView>();
    for (const mapping of workerMappings) mapped.set(mapping.user_id, mapping);
    const rows: {
      user_id: string;
      display_name: string;
      email: string;
      provider_worker_id: string;
    }[] = [];
    const seen = new Set<string>();
    for (const mapping of workerMappings) {
      rows.push({
        user_id: mapping.user_id,
        display_name: mapping.display_name,
        email: mapping.email,
        provider_worker_id: mapping.provider_worker_id,
      });
      seen.add(mapping.user_id);
    }
    for (const staff of health?.unmapped_workers ?? []) {
      if (seen.has(staff.user_id)) continue;
      seen.add(staff.user_id);
      rows.push({
        user_id: staff.user_id,
        display_name: staff.display_name,
        email: staff.email,
        provider_worker_id: "",
      });
    }
    return rows.sort((a, b) => a.display_name.localeCompare(b.display_name));
  }, [workerMappings, health]);

  const filteredWorkers = useMemo(() => {
    const q = workerSearch.trim().toLowerCase();
    if (q === "") return allWorkers;
    return allWorkers.filter(
      (row) =>
        row.display_name.toLowerCase().includes(q) ||
        row.email.toLowerCase().includes(q) ||
        (workerDrafts[row.user_id] ?? row.provider_worker_id).toLowerCase().includes(q),
    );
  }, [allWorkers, workerSearch, workerDrafts]);

  function updateWorkerDraft(userId: string, value: string) {
    setSavedWorker(null);
    setWorkerDrafts((prev) => {
      const next = { ...prev, [userId]: value };
      workerDraftsRef.current = next;
      return next;
    });
  }

  function updatePayCodeDraft(sourceKey: string, value: string) {
    setSavedPayCode(null);
    setPayCodeDrafts((prev) => {
      const next = { ...prev, [sourceKey]: value };
      payCodeDraftsRef.current = next;
      return next;
    });
  }

  async function saveWorkerMapping(userId: string) {
    const connectionId = mappingConnectionId;
    const value = (workerDrafts[userId] ?? "").trim();
    if (value === "") {
      setMappingError("Enter the provider worker id for this person.");
      return;
    }
    setSavingWorker(userId);
    setSavedWorker(null);
    setMappingError(null);
    const result = await payrollApi.putWorkerMapping(connectionId, userId, {
      provider_worker_id: value,
    });
    if (mappingConnectionIdRef.current !== connectionId) return;
    setSavingWorker(null);
    if (!result.ok) {
      setMappingError(result.message);
      return;
    }
    // Only acknowledge the saved row when the draft still matches what was
    // submitted; edits made while the request was pending stay untouched, and
    // other rows' unsaved drafts are never overwritten by the refresh.
    const current = workerDraftsRef.current[userId];
    if (current !== undefined && current.trim() === value) {
      setSavedWorker(userId);
      const next = {
        ...workerDraftsRef.current,
        [userId]: result.data.mapping.provider_worker_id,
      };
      workerDraftsRef.current = next;
      setWorkerDrafts(next);
    }
    const [healthResult, workersResult] = await Promise.all([
      payrollApi.mappingHealth(connectionId),
      payrollApi.workerMappings(connectionId, ""),
    ]);
    if (mappingConnectionIdRef.current !== connectionId) return;
    if (healthResult.ok) setHealth(healthResult.data);
    if (workersResult.ok) setWorkerMappings(workersResult.data.mappings);
  }

  async function savePayCodeMapping(sourceKey: string) {
    const connectionId = mappingConnectionId;
    const value = (payCodeDrafts[sourceKey] ?? "").trim();
    if (value === "") {
      setMappingError(`Enter the provider pay code for ${sourceKey}.`);
      return;
    }
    setSavingPayCode(sourceKey);
    setSavedPayCode(null);
    setMappingError(null);
    const result = await payrollApi.putPayCodeMapping(connectionId, sourceKey, {
      provider_pay_code: value,
    });
    if (mappingConnectionIdRef.current !== connectionId) return;
    setSavingPayCode(null);
    if (!result.ok) {
      setMappingError(result.message);
      return;
    }
    const current = payCodeDraftsRef.current[sourceKey];
    if (current !== undefined && current.trim() === value) {
      setSavedPayCode(sourceKey);
      const next = {
        ...payCodeDraftsRef.current,
        [sourceKey]: result.data.mapping.provider_pay_code,
      };
      payCodeDraftsRef.current = next;
      setPayCodeDrafts(next);
    }
    const [healthResult, codesResult] = await Promise.all([
      payrollApi.mappingHealth(connectionId),
      payrollApi.payCodeMappings(connectionId),
    ]);
    if (mappingConnectionIdRef.current !== connectionId) return;
    if (healthResult.ok) setHealth(healthResult.data);
    if (codesResult.ok) setPayCodeMappings(codesResult.data.mappings);
  }

  async function runPreview() {
    if (exportConnectionId === "" || periodFrom === "" || periodTo === "") {
      setPreviewError("Choose a connection and both period dates to preview.");
      return;
    }
    const requestId = ++previewRequestRef.current;
    setPreviewing(true);
    setPreviewError(null);
    setPreview(null);
    const result = await payrollApi.preview(
      exportConnectionId,
      periodFrom,
      periodTo,
      timezone,
    );
    if (previewRequestRef.current !== requestId) return;
    setPreviewing(false);
    if (!result.ok) {
      setPreviewError(result.message);
      return;
    }
    setPreview(result.data);
  }

  async function generateRun() {
    if (exportConnectionId === "" || periodFrom === "" || periodTo === "") {
      setRunError("Choose a connection and both period dates to generate an export.");
      return;
    }
    const requestId = ++runRequestRef.current;
    setGenerating(true);
    setRunError(null);
    const signature = JSON.stringify({
      kind: "create",
      exportConnectionId,
      periodFrom,
      periodTo,
      timezone: timezone.trim(),
    });
    if (createKeyRef.current?.signature !== signature) {
      createKeyRef.current = { signature, key: newPayrollKey() };
    }
    const result = await payrollApi.createRun({
      connection_id: exportConnectionId,
      period_from: periodFrom,
      period_to: periodTo,
      ...(timezone.trim() === "" ? {} : { timezone: timezone.trim() }),
      idempotency_key: createKeyRef.current.key,
    });
    setGenerating(false);
    if (!result.ok) {
      // Keep the operation key after an ambiguous failure so a committed
      // create replays instead of creating a second immutable run.
      const ambiguous = result.status === 0 || result.status >= 500;
      if (!ambiguous) createKeyRef.current = null;
      if (runRequestRef.current === requestId) setRunError(result.message);
      return;
    }
    createKeyRef.current = null;
    if (runRequestRef.current === requestId) setRunResult(result.data);
    if (historyOffsetRef.current === 0) {
      await loadHistory();
    } else {
      // The offset change triggers the history effect with the new page 0.
      historyOffsetRef.current = 0;
      setHistoryOffset(0);
    }
  }

  async function submitRun(id: string) {
    const requestId = ++runRequestRef.current;
    setRunBusy(true);
    setRunError(null);
    const result = await payrollApi.submitRun(id, newPayrollKey());
    setRunBusy(false);
    if (!result.ok) {
      const message = result.message;
      // An uncertain submission (503) has already committed `submitted` and
      // its error on the run; refresh the run and history so the card does not
      // keep showing Ready while preserving the error message and resend path.
      if (result.status === 503) {
        const [freshRun] = await Promise.all([payrollApi.getRun(id), loadHistory()]);
        if (runRequestRef.current !== requestId) return;
        if (freshRun.ok) setRunResult(freshRun.data);
        setRunError(message);
        return;
      }
      if (runRequestRef.current === requestId) setRunError(message);
      return;
    }
    if (runRequestRef.current === requestId) setRunResult(result.data);
    await loadHistory();
  }

  async function retryRun(id: string) {
    const requestId = ++runRequestRef.current;
    setRunBusy(true);
    setRunError(null);
    const requestKey = retryKeyRef.current[id] ?? newPayrollKey();
    retryKeyRef.current[id] = requestKey;
    const result = await payrollApi.retryRun(id, requestKey);
    setRunBusy(false);
    if (!result.ok) {
      const ambiguous = result.status === 0 || result.status >= 500;
      if (!ambiguous) delete retryKeyRef.current[id];
      if (runRequestRef.current === requestId) setRunError(result.message);
      return;
    }
    delete retryKeyRef.current[id];
    if (runRequestRef.current === requestId) setRunResult(result.data);
    await loadHistory();
  }

  async function downloadRun(id: string) {
    setRunError(null);
    const result = await payrollApi.downloadArtifact(id);
    if (!result.ok) {
      setRunError(result.message);
    }
  }

  async function viewRun(id: string) {
    const requestId = ++runRequestRef.current;
    setRunError(null);
    const result = await payrollApi.getRun(id);
    if (runRequestRef.current !== requestId) return;
    if (!result.ok) {
      setRunError(result.message);
      return;
    }
    setRunResult(result.data);
  }

  function reviewMappingsFor(run: RunDetailView) {
    setMappingConnectionId(run.connection_id);
    if (typeof document !== "undefined") {
      document.getElementById("payroll-mappings")?.scrollIntoView?.();
    }
  }

  if (auth.status === "authed" && !canRead) {
    return (
      <div className="grid gap-6 max-w-5xl" data-testid="payroll-settings-page">
        <SettingsHeader
          title="Payroll"
          description="Export approved time to your payroll provider. Marula does not run payroll, calculate taxes or file returns."
        />
        <Card className="p-4" data-testid="payroll-boundary-note">
          <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
            Marula exports approved time only. It does not run payroll, calculate
            withholding or taxes, make direct deposits, or file payroll returns.
          </p>
        </Card>
        <NotAvailable
          what="Payroll exports"
          hint="payroll export is limited to roles granted the payroll:read permission — ask an administrator to grant it to a custom role"
        />
      </div>
    );
  }

  if (auth.status === "authed" && loadError !== null && connections === null) {
    return (
      <div className="grid gap-6 max-w-5xl" data-testid="payroll-settings-page">
        <SettingsHeader
          title="Payroll"
          description="Export approved time to your payroll provider. Marula does not run payroll, calculate taxes or file returns."
        />
        <Card className="p-4" data-testid="payroll-boundary-note">
          <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
            Marula exports approved time only. It does not run payroll, calculate
            withholding or taxes, make direct deposits, or file payroll returns.
          </p>
        </Card>
        <NotAvailable what="Payroll exports" hint={loadError} />
      </div>
    );
  }

  return (
    <div className="grid gap-6 max-w-5xl" data-testid="payroll-settings-page">
      <SettingsHeader
        title="Payroll"
        description="Export approved time to a payroll provider. Marula exports approved time only — it does not run payroll, calculate withholding or taxes, make direct deposits, or file payroll returns."
      />

      <Card className="p-4" data-testid="payroll-boundary-note">
        <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
          Marula exports approved time only. It does not run payroll, calculate
          withholding or taxes, make direct deposits, or file payroll returns.
          Draft, submitted and rejected entries are excluded and counted in the
          preview so you can see why the export is smaller than the raw time
          log.
        </p>
      </Card>

      {/* --- Connections ------------------------------------------------ */}
      <Card className="p-5 grid gap-4" data-testid="payroll-connections">
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="text-sm font-semibold">Connections</h2>
          {!canManage && (
            <span className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
              Read-only: payroll:manage is required to edit connections and exports.
            </span>
          )}
        </div>

        {actionError !== null && (
          <p
            role="alert"
            data-testid="payroll-action-error"
            className="text-[12px]"
            style={{ color: "var(--m-status-danger-fg)" }}
          >
            {actionError}
          </p>
        )}
        {actionNotice !== null && (
          <p
            role="status"
            data-testid="payroll-action-notice"
            className="text-[12px]"
            style={{ color: "var(--m-status-success-fg)" }}
          >
            {actionNotice}
          </p>
        )}
        {providersError !== null && (
          <p
            role="alert"
            data-testid="payroll-providers-error"
            className="text-[12px]"
            style={{ color: "var(--m-status-danger-fg)" }}
          >
            {providersError}
          </p>
        )}

        {connections === null ? (
          <Spinner />
        ) : connections.length === 0 ? (
          <p
            className="text-[13px]"
            data-testid="payroll-connections-empty"
            style={{ color: "var(--m-text-secondary)" }}
          >
            No payroll provider connections yet. Create one below to define
            mappings and export approved time.
          </p>
        ) : (
          <ul className="grid gap-2" data-testid="payroll-connection-list">
            {connections.map((conn) => {
              const connectionProvider =
                (providers ?? []).find((provider) => provider.key === conn.provider_key) ?? null;
              const secretFields = connectionProvider?.secret_fields ?? [];
              const settingFields = providerSettingsFields(connectionProvider);
              return (
                <li
                  key={conn.id}
                  data-testid={`payroll-connection-${conn.id}`}
                  className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] border px-3 py-2 text-[13px]"
                  style={{ borderColor: "var(--m-border)" }}
                >
                  <div className="grid gap-0.5">
                    <span className="font-medium" style={{ color: "var(--m-text)" }}>
                      {conn.label}
                    </span>
                    <span className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                      {conn.provider_name} ({conn.provider_key})
                      {conn.base_url ? ` · ${conn.base_url}` : ""}
                    </span>
                    <span className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                      Worker mappings {conn.worker_mapping_count} · Pay-code mappings{" "}
                      {conn.pay_code_mapping_count} · Runs {conn.run_count} · Mapping
                      version {conn.mapping_version}
                    </span>
                    {settingFields.length > 0 && (
                      <span
                        className="text-[12px]"
                        data-testid={`payroll-connection-settings-summary-${conn.id}`}
                        style={{ color: "var(--m-text-muted)" }}
                      >
                        {settingFields
                          .map((field) => {
                            const raw = conn.settings?.[field.key];
                            const value =
                              typeof raw === "string" || typeof raw === "number"
                                ? String(raw)
                                : "default";
                            return `${field.label}: ${value}`;
                          })
                          .join(" · ")}
                      </span>
                    )}
                  </div>
                  <Badge tone={statusTone(conn.status)}>{conn.status}</Badge>
                  {conn.secrets_set.length > 0 ? (
                    <Badge tone="neutral">credentials set: {conn.secrets_set.join(", ")}</Badge>
                  ) : conn.secrets_unreadable ? (
                    <Badge tone="danger">credential unreadable — re-enter</Badge>
                  ) : (
                    <Badge tone="neutral">no credentials</Badge>
                  )}
                  {conn.status_detail !== null && (
                    <span
                      className="w-full text-[12px]"
                      style={{ color: "var(--m-text-secondary)" }}
                    >
                      {conn.status_detail}
                    </span>
                  )}
                  {canManage && (
                    <span className="ml-auto flex items-center gap-2">
                      {settingFields.length > 0 && (
                        <Button
                          variant="secondary"
                          data-testid={`payroll-connection-settings-edit-${conn.id}`}
                          disabled={savingSettings}
                          onClick={() => startEditSettings(conn)}
                        >
                          Edit settings
                        </Button>
                      )}
                      {secretFields.length > 0 && (
                        <Button
                          variant="secondary"
                          data-testid={`payroll-connection-replace-${conn.id}`}
                          onClick={() => startReplaceCredentials(conn.id)}
                        >
                          Replace credentials
                        </Button>
                      )}
                      <Button
                        variant="secondary"
                        data-testid={`payroll-connection-test-${conn.id}`}
                        disabled={testingId === conn.id}
                        onClick={() => void testConnection(conn.id)}
                      >
                        {testingId === conn.id ? "Testing…" : "Test connection"}
                      </Button>
                      <Button
                        variant="secondary"
                        data-testid={`payroll-connection-delete-${conn.id}`}
                        disabled={conn.run_count > 0}
                        title={
                          conn.run_count > 0
                            ? "Connections with export history cannot be deleted"
                            : "Delete this connection"
                        }
                        onClick={() => void deleteConnection(conn.id)}
                      >
                        Delete
                      </Button>
                    </span>
                  )}
                  {editingSettingsConnectionId === conn.id && (
                    <div
                      className="grid w-full gap-2 border-t pt-3"
                      style={{ borderColor: "var(--m-border)" }}
                      data-testid={`payroll-connection-settings-${conn.id}`}
                    >
                      <p className="text-[12px] font-semibold">Edit settings</p>
                      {editSettingsError !== null && (
                        <p
                          role="alert"
                          data-testid={`payroll-edit-settings-error-${conn.id}`}
                          className="text-[12px]"
                          style={{ color: "var(--m-status-danger-fg)" }}
                        >
                          {editSettingsError}
                        </p>
                      )}
                      <div className="grid gap-3 sm:grid-cols-2">
                        {settingFields.map((field) => (
                          <div key={field.key} className="grid gap-1">
                            <Label htmlFor={`payroll-edit-setting-${conn.id}-${field.key}`}>
                              {field.label}
                              {field.required ? " *" : ""}
                            </Label>
                            <Input
                              id={`payroll-edit-setting-${conn.id}-${field.key}`}
                              data-testid={`payroll-edit-setting-${conn.id}-${field.key}`}
                              value={editSettings[field.key] ?? ""}
                              inputMode={
                                field.format === "digits"
                                  ? "numeric"
                                  : field.format === "alphanumeric"
                                    ? "text"
                                    : undefined
                              }
                              disabled={savingSettings}
                              onChange={(event) => {
                                setEditSettingsError(null);
                                setEditSettings((prev) => ({
                                  ...prev,
                                  [field.key]: event.target.value,
                                }));
                              }}
                            />
                            {field.hint && <FieldHint>{field.hint}</FieldHint>}
                          </div>
                        ))}
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <Button
                          variant="primary"
                          data-testid={`payroll-edit-settings-save-${conn.id}`}
                          disabled={savingSettings}
                          onClick={() =>
                            void saveConnectionSettings(conn, connectionProvider)
                          }
                        >
                          {savingSettings ? "Saving…" : "Save settings"}
                        </Button>
                        <Button
                          variant="secondary"
                          data-testid={`payroll-edit-settings-cancel-${conn.id}`}
                          disabled={savingSettings}
                          onClick={cancelEditSettings}
                        >
                          Cancel
                        </Button>
                      </div>
                    </div>
                  )}
                  {editingConnectionId === conn.id && (
                    <div
                      className="grid w-full gap-2 border-t pt-3"
                      style={{ borderColor: "var(--m-border)" }}
                      data-testid={`payroll-connection-edit-${conn.id}`}
                    >
                      <p className="text-[12px] font-semibold">Replace credentials</p>
                      {editConnectionError !== null && (
                        <p
                          role="alert"
                          data-testid="payroll-connection-edit-error"
                          className="text-[12px]"
                          style={{ color: "var(--m-status-danger-fg)" }}
                        >
                          {editConnectionError}
                        </p>
                      )}
                      {secretFields.map((field) => (
                        <div key={field} className="grid gap-1">
                          <Label htmlFor={`payroll-edit-secret-${conn.id}-${field}`}>
                            {field.replace(/_/g, " ")}
                          </Label>
                          <Input
                            id={`payroll-edit-secret-${conn.id}-${field}`}
                            data-testid={`payroll-edit-secret-${conn.id}-${field}`}
                            type="password"
                            autoComplete="off"
                            value={editSecrets[field] ?? ""}
                            onChange={(event) =>
                              setEditSecrets((prev) => ({
                                ...prev,
                                [field]: event.target.value,
                              }))
                            }
                            placeholder="Write-only: never shown again"
                          />
                        </div>
                      ))}
                      <div className="flex flex-wrap items-center gap-2">
                        <Button
                          variant="primary"
                          data-testid={`payroll-edit-save-${conn.id}`}
                          disabled={savingConnection}
                          onClick={() =>
                            void saveConnectionCredentials(conn.id, conn.provider_key)
                          }
                        >
                          {savingConnection ? "Saving…" : "Save credentials"}
                        </Button>
                        <Button
                          variant="secondary"
                          data-testid={`payroll-edit-cancel-${conn.id}`}
                          disabled={savingConnection}
                          onClick={cancelReplaceCredentials}
                        >
                          Cancel
                        </Button>
                        {(conn.secrets_set.length > 0 || conn.secrets_unreadable) && (
                          <Button
                            variant="secondary"
                            data-testid={`payroll-connection-clear-${conn.id}`}
                            disabled={savingConnection}
                            onClick={() => void clearConnectionCredentials(conn.id)}
                          >
                            Clear stored credentials
                          </Button>
                        )}
                      </div>
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}

        {canManage && (
          <div className="grid gap-3 border-t pt-4" style={{ borderColor: "var(--m-border)" }}>
            <h3 className="text-[13px] font-semibold">Add a connection</h3>
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="grid gap-1">
                <Label htmlFor="payroll-new-provider">Provider</Label>
                <FieldSelect
                  id="payroll-new-provider"
                  data-testid="payroll-new-provider"
                  value={newProviderKey}
                  disabled={creating}
                  onChange={(event) => {
                    const nextKey = event.target.value;
                    const nextProvider =
                      (providers ?? []).find((p) => p.key === nextKey) ?? null;
                    setNewProviderKey(nextKey);
                    setNewSecrets({});
                    setNewSettings(defaultSettingsFor(nextProvider));
                  }}
                >
                  {(providers ?? []).map((provider) => (
                    <option key={provider.key} value={provider.key}>
                      {provider.display_name} ({provider.handoff_mode === "file_artifact" ? "file" : "API"})
                    </option>
                  ))}
                </FieldSelect>
              </div>
              <div className="grid gap-1">
                <Label htmlFor="payroll-new-label">Label</Label>
                <Input
                  id="payroll-new-label"
                  data-testid="payroll-new-label"
                  value={newLabel}
                  disabled={creating}
                  onChange={(event) => setNewLabel(event.target.value)}
                  placeholder="Payroll — Acme"
                />
              </div>
              <div className="grid gap-1 sm:col-span-2">
                <Label htmlFor="payroll-new-base-url">API base URL (optional)</Label>
                <Input
                  id="payroll-new-base-url"
                  data-testid="payroll-new-base-url"
                  value={newBaseUrl}
                  disabled={creating}
                  onChange={(event) => setNewBaseUrl(event.target.value)}
                  placeholder="https://sandbox.provider.example"
                />
                <FieldHint>
                  Optional sandbox or testing endpoint. Must be an http(s) URL.
                </FieldHint>
              </div>
              {selectedProvider !== null && (
                <div
                  className="grid gap-1 rounded-[var(--m-radius-control)] border p-3 text-[12px] sm:col-span-2"
                  style={{
                    borderColor: "var(--m-border)",
                    color: "var(--m-text-secondary)",
                  }}
                  data-testid="payroll-provider-guidance"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-semibold" style={{ color: "var(--m-text)" }}>
                      {selectedProvider.display_name}
                    </span>
                    {selectedProvider.bundled && <Badge tone="neutral">bundled in Core</Badge>}
                    {selectedProvider.secret_fields.length === 0 && (
                      <Badge tone="neutral">no credentials</Badge>
                    )}
                  </div>
                  {selectedProvider.description && <p>{selectedProvider.description}</p>}
                  {selectedProvider.setup_guidance && (
                    <p data-testid="payroll-provider-setup-guidance">
                      {selectedProvider.setup_guidance}
                    </p>
                  )}
                </div>
              )}
              {providerSettingsFields(selectedProvider).map((field) => (
                <div key={field.key} className="grid gap-1 sm:col-span-2">
                  <Label htmlFor={`payroll-new-setting-${field.key}`}>
                    {field.label}
                    {field.required ? " *" : ""}
                  </Label>
                  <Input
                    id={`payroll-new-setting-${field.key}`}
                    data-testid={`payroll-new-setting-${field.key}`}
                    aria-required={field.required || undefined}
                    disabled={creating}
                    value={newSettings[field.key] ?? field.default ?? ""}
                    inputMode={
                      field.format === "digits"
                        ? "numeric"
                        : field.format === "alphanumeric"
                          ? "text"
                          : undefined
                    }
                    onChange={(event) =>
                      setNewSettings((prev) => ({
                        ...prev,
                        [field.key]: event.target.value,
                      }))
                    }
                  />
                  {field.hint && <FieldHint>{field.hint}</FieldHint>}
                </div>
              ))}
              {(selectedProvider?.secret_fields ?? []).map((field) => (
                <div key={field} className="grid gap-1 sm:col-span-2">
                  <Label htmlFor={`payroll-secret-${field}`}>
                    {field.replace(/_/g, " ")}
                  </Label>
                  <Input
                    id={`payroll-secret-${field}`}
                    data-testid={`payroll-new-secret-${field}`}
                    type="password"
                    autoComplete="off"
                    disabled={creating}
                    value={newSecrets[field] ?? ""}
                    onChange={(event) =>
                      setNewSecrets((prev) => ({ ...prev, [field]: event.target.value }))
                    }
                    placeholder="Write-only: never shown again"
                  />
                  <FieldHint>
                    Stored sealed and write-only. You will only see that the field is
                    set, never its value.
                  </FieldHint>
                </div>
              ))}
            </div>
            <div>
              <Button
                variant="primary"
                data-testid="payroll-connection-create"
                disabled={creating}
                onClick={() => void createConnection()}
              >
                {creating ? "Creating…" : "Create connection"}
              </Button>
            </div>
          </div>
        )}
      </Card>

      {/* --- Mappings --------------------------------------------------- */}
      <Card
        id="payroll-mappings"
        className="p-5 grid gap-4"
        data-testid="payroll-mappings"
      >
        <h2 className="text-sm font-semibold">Mappings</h2>
        {connections !== null && connections.length === 0 ? (
          <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
            Create a connection first; mappings belong to one connection per provider.
          </p>
        ) : (
          <>
            <div className="grid gap-1 max-w-sm">
              <Label htmlFor="payroll-mapping-connection">Connection</Label>
              <FieldSelect
                id="payroll-mapping-connection"
                data-testid="payroll-mapping-connection"
                value={mappingConnectionId}
                onChange={(event) => setMappingConnectionId(event.target.value)}
              >
                {(connections ?? []).map((conn) => (
                  <option key={conn.id} value={conn.id}>
                    {conn.label} ({conn.provider_key})
                  </option>
                ))}
              </FieldSelect>
            </div>
            {mappingError !== null && (
              <p
                role="alert"
                data-testid="payroll-mapping-error"
                className="text-[12px]"
                style={{ color: "var(--m-status-danger-fg)" }}
              >
                {mappingError}
              </p>
            )}
            {health === null ? (
              <Spinner />
            ) : (
              <>
                <p
                  className="text-[12px]"
                  data-testid="payroll-mapping-health"
                  style={{ color: "var(--m-text-secondary)" }}
                >
                  Mapping version {health.mapping_version} ·{" "}
                  {health.unmapped_workers.length} unmapped worker(s) ·{" "}
                  {health.unmapped_pay_codes.length} unmapped pay code(s)
                  {mappingConnection?.secrets_unreadable
                    ? " · stored credential unreadable — re-enter it before exporting"
                    : ""}
                </p>

                {(health.worker_identifier_hint ||
                  health.worker_identifier_label ||
                  health.pay_code_hint) && (
                  <div
                    className="grid gap-1 rounded-[var(--m-radius-control)] border p-3 text-[12px]"
                    style={{
                      borderColor: "var(--m-border)",
                      color: "var(--m-text-secondary)",
                    }}
                    data-testid="payroll-mapping-guidance"
                  >
                    {health.worker_identifier_hint && (
                      <p>
                        <span className="font-semibold" style={{ color: "var(--m-text)" }}>
                          {health.provider_name || "Provider"} worker ids:
                        </span>{" "}
                        {health.worker_identifier_hint}
                      </p>
                    )}
                    {health.pay_code_hint && (
                      <p>
                        <span className="font-semibold" style={{ color: "var(--m-text)" }}>
                          Pay codes:
                        </span>{" "}
                        {health.pay_code_hint}
                      </p>
                    )}
                  </div>
                )}
                <div className="grid gap-2">
                  <div className="flex flex-wrap items-end gap-2">
                    <h3 className="text-[13px] font-semibold">Workers</h3>
                    <div className="ml-auto grid gap-1 min-w-[220px]">
                      <Label htmlFor="payroll-worker-search">Search workers</Label>
                      <Input
                        id="payroll-worker-search"
                        data-testid="payroll-worker-search"
                        value={workerSearch}
                        onChange={(event) => setWorkerSearch(event.target.value)}
                        placeholder="Name, email or provider id"
                      />
                    </div>
                  </div>
                  {filteredWorkers.length === 0 ? (
                    <p
                      className="text-[13px]"
                      data-testid="payroll-workers-empty"
                      style={{ color: "var(--m-text-secondary)" }}
                    >
                      No workers match this filter.
                    </p>
                  ) : (
                    <ul className="grid gap-2" data-testid="payroll-worker-list">
                      {filteredWorkers.map((row) => {
                        const mapped = workerMappings.some(
                          (m) => m.user_id === row.user_id,
                        );
                        return (
                          <li
                            key={row.user_id}
                            data-testid={`payroll-worker-row-${row.user_id}`}
                            className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] border px-3 py-2 text-[13px]"
                            style={{ borderColor: "var(--m-border)" }}
                          >
                            <div className="grid gap-0.5 min-w-[200px]">
                              <span style={{ color: "var(--m-text)" }}>
                                {row.display_name}
                              </span>
                              <span
                                className="text-[12px]"
                                style={{ color: "var(--m-text-muted)" }}
                              >
                                {row.email}
                              </span>
                            </div>
                            <Badge tone={mapped ? "success" : "warning"}>
                              {mapped ? "mapped" : "unmapped"}
                            </Badge>
                            <Input
                              className="ml-auto max-w-[220px]"
                              data-testid={`payroll-worker-input-${row.user_id}`}
                              placeholder={
                                health.worker_identifier_label || "Provider worker id"
                              }
                              inputMode={
                                health.worker_identifier_format === "digits"
                                  ? "numeric"
                                  : undefined
                              }
                              disabled={!canManage}
                              value={workerDrafts[row.user_id] ?? row.provider_worker_id}
                              onChange={(event) =>
                                updateWorkerDraft(row.user_id, event.target.value)
                              }
                            />
                            {canManage && (
                              <Button
                                variant="secondary"
                                data-testid={`payroll-worker-save-${row.user_id}`}
                                disabled={savingWorker === row.user_id}
                                onClick={() => void saveWorkerMapping(row.user_id)}
                              >
                                {savingWorker === row.user_id ? "Saving…" : "Save"}
                              </Button>
                            )}
                            {savedWorker === row.user_id && (
                              <span
                                role="status"
                                data-testid={`payroll-worker-saved-${row.user_id}`}
                                className="text-[12px]"
                                style={{ color: "var(--m-status-success-fg)" }}
                              >
                                Saved.
                              </span>
                            )}
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </div>

                <div className="grid gap-2">
                  <h3 className="text-[13px] font-semibold">Pay codes</h3>
                  <ul className="grid gap-2" data-testid="payroll-paycode-list">
                    {health.pay_code_options.map((option) => {
                      const mapped = payCodeMappings.some(
                        (m) => m.source_key === option.key,
                      );
                      return (
                        <li
                          key={option.key}
                          data-testid={`payroll-paycode-row-${option.key}`}
                          className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] border px-3 py-2 text-[13px]"
                          style={{ borderColor: "var(--m-border)" }}
                        >
                          <div className="grid gap-0.5 min-w-[200px]">
                            <span style={{ color: "var(--m-text)" }}>
                              {option.label}
                            </span>
                            <span
                              className="text-[12px]"
                              style={{ color: "var(--m-text-muted)" }}
                            >
                              {option.key}
                              {option.standard ? " · standard" : ""}
                            </span>
                          </div>
                          <Badge tone={mapped ? "success" : "warning"}>
                            {mapped ? "mapped" : "unmapped"}
                          </Badge>
                          {(health.pay_types ?? []).length > 0 ? (
                            <FieldSelect
                              className="ml-auto max-w-[240px]"
                              aria-label={`Provider pay code for ${option.label}`}
                              data-testid={`payroll-paycode-input-${option.key}`}
                              disabled={!canManage}
                              value={payCodeDrafts[option.key] ?? ""}
                              onChange={(event) =>
                                updatePayCodeDraft(option.key, event.target.value)
                              }
                            >
                              <option value="">Select provider hours column</option>
                              {(health.pay_types ?? []).map((payType) => (
                                <option key={payType.code} value={payType.code}>
                                  {payType.label} ({payType.column})
                                </option>
                              ))}
                            </FieldSelect>
                          ) : (
                            <Input
                              className="ml-auto max-w-[220px]"
                              data-testid={`payroll-paycode-input-${option.key}`}
                              placeholder="Provider pay code"
                              disabled={!canManage}
                              value={payCodeDrafts[option.key] ?? ""}
                              onChange={(event) =>
                                updatePayCodeDraft(option.key, event.target.value)
                              }
                            />
                          )}
                          {canManage && (
                            <Button
                              variant="secondary"
                              data-testid={`payroll-paycode-save-${option.key}`}
                              disabled={savingPayCode === option.key}
                              onClick={() => void savePayCodeMapping(option.key)}
                            >
                              {savingPayCode === option.key ? "Saving…" : "Save"}
                            </Button>
                          )}
                          {savedPayCode === option.key && (
                            <span
                              role="status"
                              data-testid={`payroll-paycode-saved-${option.key}`}
                              className="text-[12px]"
                              style={{ color: "var(--m-status-success-fg)" }}
                            >
                              Saved.
                            </span>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                </div>
              </>
            )}
          </>
        )}
      </Card>

      {/* --- Export wizard ---------------------------------------------- */}
      <Card className="p-5 grid gap-4" data-testid="payroll-export-wizard">
        <h2 className="text-sm font-semibold">Export wizard</h2>
        {connections !== null && connections.length === 0 ? (
          <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
            Add a provider connection to start an export.
          </p>
        ) : (
          <>
            <div className="grid gap-3 sm:grid-cols-4">
              <div className="grid gap-1">
                <Label htmlFor="payroll-export-connection">Connection</Label>
                <FieldSelect
                  id="payroll-export-connection"
                  data-testid="payroll-export-connection"
                  value={exportConnectionId}
                  onChange={(event) => {
                    setExportConnectionId(event.target.value);
                    setPreview(null);
                  }}
                >
                  {(connections ?? []).map((conn) => (
                    <option key={conn.id} value={conn.id}>
                      {conn.label} ({conn.provider_key})
                    </option>
                  ))}
                </FieldSelect>
              </div>
              <div className="grid gap-1">
                <Label htmlFor="payroll-period-from">From</Label>
                <Input
                  id="payroll-period-from"
                  data-testid="payroll-period-from"
                  type="date"
                  value={periodFrom}
                  onChange={(event) => setPeriodFrom(event.target.value)}
                />
              </div>
              <div className="grid gap-1">
                <Label htmlFor="payroll-period-to">To</Label>
                <Input
                  id="payroll-period-to"
                  data-testid="payroll-period-to"
                  type="date"
                  value={periodTo}
                  onChange={(event) => setPeriodTo(event.target.value)}
                />
              </div>
              <div className="grid gap-1">
                <Label htmlFor="payroll-timezone">Timezone (optional)</Label>
                <Input
                  id="payroll-timezone"
                  data-testid="payroll-timezone"
                  value={timezone}
                  onChange={(event) => setTimezone(event.target.value)}
                  placeholder="Org default"
                />
              </div>
            </div>
            <FieldHint>
              Period boundaries are half-open local midnights in the timezone
              (00:00 on From inclusive, 00:00 the day after To exclusive). An
              entry whose start falls in the period is included whole.
            </FieldHint>
            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="secondary"
                data-testid="payroll-preview-button"
                disabled={previewing}
                onClick={() => void runPreview()}
              >
                {previewing ? "Previewing…" : "Preview period"}
              </Button>
              <Button
                variant="primary"
                data-testid="payroll-generate-button"
                disabled={generating || !canManage}
                title={
                  !canManage
                    ? "payroll:manage is required to generate exports"
                    : undefined
                }
                onClick={() => void generateRun()}
              >
                {generating ? "Generating…" : "Generate export run"}
              </Button>
            </div>
            {previewError !== null && (
              <p
                role="alert"
                data-testid="payroll-preview-error"
                className="text-[12px]"
                style={{ color: "var(--m-status-danger-fg)" }}
              >
                {previewError}
              </p>
            )}

            {preview !== null && (
              <div
                className="grid gap-3 rounded-[var(--m-radius-control)] border p-4"
                style={{ borderColor: "var(--m-border)" }}
                data-testid="payroll-preview"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <h3 className="text-[13px] font-semibold">
                    Preview {preview.dataset.period_from} → {preview.dataset.period_to}
                  </h3>
                  <Badge tone="neutral">{preview.dataset.timezone}</Badge>
                  <Badge tone="neutral">
                    mapping v{preview.mapping_version}
                  </Badge>
                </div>
                <p
                  className="text-[13px]"
                  data-testid="payroll-preview-totals"
                  style={{ color: "var(--m-text)" }}
                >
                  {preview.dataset.total_entries} approved entry(ies) ·{" "}
                  {minutesLabel(preview.dataset.total_minutes)} ({preview.dataset.total_minutes} minutes)
                </p>
                <div
                  className="flex flex-wrap gap-2 text-[12px]"
                  data-testid="payroll-preview-excluded"
                  style={{ color: "var(--m-text-secondary)" }}
                >
                  <span>Draft excluded: {preview.dataset.excluded_counts.draft.entries} ({preview.dataset.excluded_counts.draft.minutes}m)</span>
                  <span>Submitted excluded: {preview.dataset.excluded_counts.submitted.entries} ({preview.dataset.excluded_counts.submitted.minutes}m)</span>
                  <span>Rejected excluded: {preview.dataset.excluded_counts.rejected.entries} ({preview.dataset.excluded_counts.rejected.minutes}m)</span>
                </div>
                {(preview.unmapped.unmapped_workers.length > 0 ||
                  preview.unmapped.unmapped_pay_codes.length > 0) && (
                  <div
                    role="alert"
                    data-testid="payroll-preview-unmapped"
                    className="rounded-[var(--m-radius-control)] border p-3 text-[12px]"
                    style={{
                      borderColor: "var(--m-status-warning-fg)",
                      color: "var(--m-text)",
                    }}
                  >
                    <p className="font-semibold">
                      This export will be held until mappings are complete:
                    </p>
                    <ul className="list-disc pl-4">
                      {preview.unmapped.unmapped_workers.map((w) => (
                        <li key={w.user_id}>
                          Unmapped worker: {w.display_name} &lt;{w.email}&gt; —{" "}
                          {w.entry_ids.length} entry(ies), {w.minutes}m
                        </li>
                      ))}
                      {preview.unmapped.unmapped_pay_codes.map((c) => (
                        <li key={c.source_key}>
                          Unmapped pay code: {c.source_key} — {c.entry_ids.length}{" "}
                          entry(ies), {c.minutes}m
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
                <div className="grid gap-1">
                  <h4 className="text-[12px] font-semibold">Included approved entries</h4>
                  {preview.dataset.entries.length === 0 ? (
                    <p className="text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                      No approved entries fall inside this period.
                    </p>
                  ) : (
                    <ul
                      className="grid gap-1 text-[12px]"
                      data-testid="payroll-preview-entries"
                    >
                      {preview.dataset.entries.map((entry) => (
                        <li key={entry.entry_id} className="flex flex-wrap gap-2">
                          <span style={{ color: "var(--m-text)" }}>
                            {entry.display_name}
                          </span>
                          <span style={{ color: "var(--m-text-muted)" }}>
                            {entry.work_date} · {entry.minutes}m ·{" "}
                            {entry.billable ? "billable" : "non-billable"} ·{" "}
                            {entry.pay_code_key}
                            {entry.category_label ? ` (${entry.category_label})` : ""}
                          </span>
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
                <div className="grid gap-1 text-[12px]">
                  <h4 className="font-semibold">Totals by worker</h4>
                  <ul data-testid="payroll-preview-worker-totals">
                    {preview.dataset.worker_totals.map((worker) => (
                      <li key={worker.user_id}>
                        {worker.display_name}: {minutesLabel(worker.minutes)} ({worker.minutes}m)
                        across {worker.entries} entry(ies)
                      </li>
                    ))}
                  </ul>
                </div>
                <div className="grid gap-1 text-[12px]">
                  <h4 className="font-semibold">Totals by pay code</h4>
                  <ul data-testid="payroll-preview-paycode-totals">
                    {(preview.dataset.pay_code_totals ?? []).map((total) => (
                      <li key={total.pay_code_key}>
                        {total.pay_code_key}: {minutesLabel(total.minutes)} (
                        {total.minutes}m) across {total.entries} entry(ies)
                      </li>
                    ))}
                  </ul>
                </div>
              </div>
            )}

            {runError !== null && (
              <p
                role="alert"
                data-testid="payroll-run-error"
                className="text-[12px]"
                style={{ color: "var(--m-status-danger-fg)" }}
              >
                {runError}
              </p>
            )}

            {runResult !== null && (
              <RunResultCard
                run={runResult}
                selectedConnection={selectedConnection}
                provider={
                  (providers ?? []).find((p) => p.key === runResult.provider_key) ?? null
                }
                canManage={canManage}
                busy={runBusy}
                onSubmit={() => void submitRun(runResult.id)}
                onRetry={() => void retryRun(runResult.id)}
                onDownload={() => void downloadRun(runResult.id)}
                onReviewMappings={() => reviewMappingsFor(runResult)}
              />
            )}
          </>
        )}
      </Card>

      {/* --- History ---------------------------------------------------- */}
      <Card className="p-5 grid gap-4" data-testid="payroll-history">
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="text-sm font-semibold">Run history</h2>
          <div className="ml-auto grid gap-1 min-w-[180px]">
            <Label htmlFor="payroll-history-status">Filter status</Label>
            <FieldSelect
              id="payroll-history-status"
              data-testid="payroll-history-status"
              value={historyStatus}
              onChange={(event) => {
                historyStatusRef.current = event.target.value;
                historyOffsetRef.current = 0;
                setHistoryStatus(event.target.value);
                setHistoryOffset(0);
              }}
            >
              <option value="">All statuses</option>
              <option value="ready">Ready</option>
              <option value="held">Held</option>
              <option value="failed">Failed</option>
              <option value="succeeded">Succeeded</option>
              <option value="submitted">Submitted</option>
            </FieldSelect>
          </div>
        </div>
        {historyError !== null ? (
          <div className="grid gap-2">
            <p
              role="alert"
              data-testid="payroll-history-error"
              className="text-[12px]"
              style={{ color: "var(--m-status-danger-fg)" }}
            >
              {historyError}
            </p>
            <div>
              <Button variant="secondary" onClick={() => void loadHistory()}>
                Try again
              </Button>
            </div>
          </div>
        ) : history === null ? (
          <Spinner />
        ) : history.length === 0 ? (
          <p
            className="text-[13px]"
            data-testid="payroll-history-empty"
            style={{ color: "var(--m-text-secondary)" }}
          >
            No payroll exports match this filter yet.
          </p>
        ) : (
          <>
            <ul className="grid gap-2" data-testid="payroll-history-list">
              {history.map((run) => (
                <li
                  key={run.id}
                  data-testid={`payroll-history-run-${run.id}`}
                  className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] border px-3 py-2 text-[13px]"
                  style={{ borderColor: "var(--m-border)" }}
                >
                  <Badge tone={statusTone(run.status)}>{statusLabel(run.status)}</Badge>
                  <span style={{ color: "var(--m-text)" }}>
                    {run.connection_label}
                  </span>
                  <span className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                    v{run.run_version} · {run.period_from} → {run.period_to} ·{" "}
                    {minutesLabel(run.total_minutes)} · {run.total_entries} entry(ies)
                  </span>
                  {run.error_code !== null && (
                    <span
                      className="text-[12px]"
                      data-testid={`payroll-history-errorcode-${run.id}`}
                      style={{ color: "var(--m-status-danger-fg)" }}
                    >
                      {run.error_code}
                    </span>
                  )}
                  <span className="ml-auto flex items-center gap-2">
                    <Button
                      variant="secondary"
                      data-testid={`payroll-history-view-${run.id}`}
                      onClick={() => void viewRun(run.id)}
                    >
                      View
                    </Button>
                    {canManage && run.content_hash !== null && (
                      <Button
                        variant="secondary"
                        data-testid={`payroll-history-download-${run.id}`}
                        onClick={() => void downloadRun(run.id)}
                      >
                        Download
                      </Button>
                    )}
                    {canManage && (run.status === "held" || run.status === "failed") && (
                      <Button
                        variant="primary"
                        data-testid={`payroll-history-retry-${run.id}`}
                        disabled={runBusy}
                        onClick={() => void retryRun(run.id)}
                      >
                        {run.status === "held" ? "Re-check" : "Retry"}
                      </Button>
                    )}
                  </span>
                </li>
              ))}
            </ul>
            <div className="flex items-center gap-2 text-[12px]">
              <Button
                variant="secondary"
                data-testid="payroll-history-prev"
                disabled={historyOffset === 0}
                onClick={() => {
                  const next = Math.max(0, historyOffsetRef.current - PAGE_SIZE);
                  historyOffsetRef.current = next;
                  setHistoryOffset(next);
                }}
              >
                Previous
              </Button>
              <Button
                variant="secondary"
                data-testid="payroll-history-next"
                disabled={historyOffset + PAGE_SIZE >= historyTotal}
                onClick={() => {
                  const next = historyOffsetRef.current + PAGE_SIZE;
                  historyOffsetRef.current = next;
                  setHistoryOffset(next);
                }}
              >
                Next
              </Button>
              <span data-testid="payroll-history-range" style={{ color: "var(--m-text-muted)" }}>
                {historyOffset + 1}–{Math.min(historyOffset + history.length, historyTotal)} of{" "}
                {historyTotal}
              </span>
            </div>
          </>
        )}
      </Card>
    </div>
  );
}

function RunResultCard({
  run,
  selectedConnection,
  provider,
  canManage,
  busy,
  onSubmit,
  onRetry,
  onDownload,
  onReviewMappings,
}: {
  run: RunDetailView;
  selectedConnection: PayrollConnectionView | null;
  provider: PayrollProviderView | null;
  canManage: boolean;
  busy: boolean;
  onSubmit: () => void;
  onRetry: () => void;
  onDownload: () => void;
  onReviewMappings: () => void;
}) {
  const handoff =
    provider?.display_name ??
    (selectedConnection?.provider_key === run.provider_key
      ? selectedConnection.provider_name
      : run.provider_key);
  const handoffMode = provider?.handoff_mode ?? null;
  const isFileProvider = handoffMode === "file_artifact";
  const isApiProvider = handoffMode === "api_submission";
  const canSubmit =
    canManage &&
    (run.status === "ready" || run.status === "submitted") &&
    isApiProvider;
  const canRetry =
    canManage && (run.status === "held" || run.status === "failed");
  const canDownload = canManage && run.has_artifact;
  return (
    <div
      className="grid gap-3 rounded-[var(--m-radius-control)] border p-4"
      style={{ borderColor: "var(--m-border)" }}
      data-testid="payroll-run-result"
    >
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-[13px] font-semibold">Export run</h3>
        <Badge tone={statusTone(run.status)} data-testid="payroll-run-status">
          {statusLabel(run.status)}
        </Badge>
        <span
          className="text-[12px]"
          data-testid="payroll-run-version"
          style={{ color: "var(--m-text-muted)" }}
        >
          v{run.run_version} · {run.connection_label} ({handoff}) ·{" "}
          {run.period_from} → {run.period_to} ({run.timezone}) ·{" "}
          {minutesLabel(run.total_minutes)} · {run.total_entries} entry(ies)
        </span>
        {run.previous_run_id !== null && (
          <Badge tone="neutral">re-export of v{run.run_version - 1}</Badge>
        )}
      </div>

      {run.error_code !== null && (
        <p
          role="alert"
          data-testid="payroll-run-error-code"
          className="text-[12px]"
          style={{ color: "var(--m-status-danger-fg)" }}
        >
          {run.error_code}
          {run.error_detail ? ` — ${run.error_detail}` : ""}
        </p>
      )}
      {run.content_hash !== null && (
        <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
          SHA-256:{" "}
          <span
            data-testid="payroll-run-hash"
            title={run.content_hash}
            className="font-mono"
          >
            {run.content_hash}
          </span>
        </p>
      )}
      {run.provider_reference !== null && (
        <p
          className="text-[12px]"
          data-testid="payroll-run-provider-reference"
          style={{ color: "var(--m-text-secondary)" }}
        >
          Provider reference: {run.provider_reference}
        </p>
      )}

      {run.status === "held" && run.refusal !== null && (
        <div
          data-testid="payroll-run-refusal"
          className="grid gap-1 text-[12px]"
          style={{ color: "var(--m-text)" }}
        >
          <p className="font-semibold">
            Held — nothing was sent. Complete these mappings and re-check:
          </p>
          <ul className="list-disc pl-4">
            {run.refusal.unmapped_workers.map((w) => (
              <li key={w.user_id}>
                {w.display_name} &lt;{w.email}&gt; — {w.entry_ids.length} entry(ies),{" "}
                {w.minutes}m
              </li>
            ))}
            {run.refusal.unmapped_pay_codes.map((c) => (
              <li key={c.source_key}>
                {c.source_key} — {c.entry_ids.length} entry(ies), {c.minutes}m
              </li>
            ))}
          </ul>
        </div>
      )}

      {run.diff !== null && (
        <p
          className="text-[12px]"
          data-testid="payroll-run-diff"
          style={{ color: "var(--m-text-secondary)" }}
        >
          Changes from the previous run: +{run.diff.added_entries} added, −
          {run.diff.removed_entries} removed, {run.diff.changed_entries} changed,
          minutes {run.diff.minutes_delta >= 0 ? "+" : ""}
          {run.diff.minutes_delta}.
        </p>
      )}

      <details className="text-[12px]" data-testid="payroll-run-dataset">
        <summary className="cursor-pointer" style={{ color: "var(--m-text-secondary)" }}>
          Dataset · {run.dataset.total_entries} approved entry(ies) ·{" "}
          {minutesLabel(run.dataset.total_minutes)}
        </summary>
        <div className="mt-2 grid gap-2">
          <p data-testid="payroll-run-dataset-excluded" style={{ color: "var(--m-text-muted)" }}>
            Draft excluded: {run.dataset.excluded_counts.draft.entries} (
            {run.dataset.excluded_counts.draft.minutes}m) · Submitted excluded:{" "}
            {run.dataset.excluded_counts.submitted.entries} (
            {run.dataset.excluded_counts.submitted.minutes}m) · Rejected excluded:{" "}
            {run.dataset.excluded_counts.rejected.entries} (
            {run.dataset.excluded_counts.rejected.minutes}m)
          </p>
          {run.dataset.entries.length === 0 ? (
            <p style={{ color: "var(--m-text-secondary)" }}>
              No approved entries fall inside this run.
            </p>
          ) : (
            <ul className="grid gap-1" data-testid="payroll-run-dataset-entries">
              {run.dataset.entries.map((entry) => (
                <li key={entry.entry_id} className="flex flex-wrap gap-2">
                  <span style={{ color: "var(--m-text)" }}>{entry.display_name}</span>
                  <span style={{ color: "var(--m-text-muted)" }}>
                    {entry.work_date} · {entry.minutes}m ·{" "}
                    {entry.billable ? "billable" : "non-billable"} · {entry.pay_code_key}
                  </span>
                </li>
              ))}
            </ul>
          )}
        </div>
      </details>

      <details className="text-[12px]" data-testid="payroll-run-mappings">
        <summary className="cursor-pointer" style={{ color: "var(--m-text-secondary)" }}>
          Mapping snapshot · v{run.mappings.mapping_version} ·{" "}
          {run.mappings.workers.length} worker(s) · {run.mappings.pay_codes.length} pay
          code(s)
        </summary>
        <div className="mt-2 grid gap-2">
          <div>
            <p className="font-semibold">Workers</p>
            {run.mappings.workers.length === 0 ? (
              <p style={{ color: "var(--m-text-secondary)" }}>
                No worker mappings in this snapshot.
              </p>
            ) : (
              <ul data-testid="payroll-run-mapping-workers">
                {run.mappings.workers.map((worker) => (
                  <li key={worker.user_id}>
                    {worker.display_name} &lt;{worker.email}&gt; → {worker.provider_worker_id}
                  </li>
                ))}
              </ul>
            )}
          </div>
          <div>
            <p className="font-semibold">Pay codes</p>
            {run.mappings.pay_codes.length === 0 ? (
              <p style={{ color: "var(--m-text-secondary)" }}>
                No pay-code mappings in this snapshot.
              </p>
            ) : (
              <ul data-testid="payroll-run-mapping-pay-codes">
                {run.mappings.pay_codes.map((code) => (
                  <li key={code.source_key}>
                    {code.source_key} → {code.provider_pay_code}
                  </li>
                ))}
              </ul>
            )}
          </div>
        </div>
      </details>

      <div className="flex flex-wrap items-center gap-2">
        {run.status === "held" && (
          <>
            <Button
              variant="secondary"
              data-testid="payroll-run-review-mappings"
              onClick={onReviewMappings}
            >
              Review mappings
            </Button>
            {canRetry && (
              <Button
                variant="primary"
                data-testid="payroll-run-retry"
                disabled={busy}
                onClick={onRetry}
              >
                Re-check mappings
              </Button>
            )}
          </>
        )}
        {run.status === "failed" && canRetry && (
          <Button
            variant="primary"
            data-testid="payroll-run-retry"
            disabled={busy}
            onClick={onRetry}
          >
            Create a new run (retry)
          </Button>
        )}
        {canSubmit && (
          <Button
            variant="primary"
            data-testid="payroll-run-submit"
            disabled={busy}
            onClick={onSubmit}
          >
            {busy ? "Submitting…" : "Submit to provider"}
          </Button>
        )}
        {canDownload && (
          <Button
            variant={run.status === "ready" && !isApiProvider ? "primary" : "secondary"}
            data-testid="payroll-run-download"
            onClick={onDownload}
          >
            {run.artifact_filename ? `Download ${run.artifact_filename}` : "Download file"}
          </Button>
        )}
        {run.status === "ready" && isApiProvider && (
          <FieldHint>
            Nothing leaves the building until you press Submit to provider.
          </FieldHint>
        )}
        {run.status === "ready" && isFileProvider && (
          <FieldHint>
            File artifact generated locally — download it to hand off to payroll.
          </FieldHint>
        )}
        {run.status === "ready" && !isFileProvider && !isApiProvider && (
          <FieldHint>
            Provider handoff details are unavailable, so submission is disabled.
            Download the generated file if the run has one.
          </FieldHint>
        )}
      </div>
    </div>
  );
}
