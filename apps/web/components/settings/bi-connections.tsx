// BI export connector settings (issue 424).
//
// Purpose: administer pull-based BI targets (Metabase, Superset, Power BI,
// generic HTTP/CSV) on top of /api/v1/bi-connections, surface newly minted
// raw keys exactly once, and document the curated analytics dataset feed with
// copyable connection recipes. Request and response shapes live locally in
// `bi-connections-model.ts`.
//
// Non-purpose: no vendor secret storage, no push APIs, no raw key persistence
// in list state — the one-time key only lives in the issued-credential panel
// and is cleared on refresh/dismiss.
"use client";

import {
  Badge,
  Button,
  Card,
  Dialog,
  DialogActions,
  DialogContent,
  EmptyState,
  FieldHint,
  Input,
  Label,
  Spinner,
  Table,
  Td,
  Th,
  Textarea,
  Tr,
} from "@marula-core/ui";
import { useCallback, useEffect, useRef, useState } from "react";
import { apiBaseUrl, authHeaders, refreshAccessTokens, useRequireAuth } from "../../lib/api";
import { friendlyMutationText } from "../../lib/error-copy";
import { LocalTime } from "../local-time";
import {
  CONFIG_FIELDS,
  EMPTY_CONFIG_DRAFT,
  FINANCIAL_SCOPE_NOTE,
  TARGET_KINDS,
  buildConfig,
  buildDatasetRecipes,
  draftFromConfig,
  draftsEqual,
  gateDisplay,
  metricRefLabel,
  parseTestChecks,
  targetKindLabel,
  validateConfigDraft,
  withoutRawKey,
  type BiConnectionIssued,
  type BiConnectionList,
  type BiConnectionView,
  type BiTargetKind,
  type BiTestResult,
  type ConfigDraft,
  type DatasetDefinition,
  type DatasetManifest,
} from "./bi-connections-model";
import { ConfirmDestructive, SaveBar, SettingsHeader } from "./settings-shell";

const CONNECTIONS_PATH = "/api/v1/bi-connections";
const DATASETS_PATH = "/api/v1/analytics/datasets";

class ApiRequestError extends Error {
  body: unknown;

  constructor(message: string, body: unknown) {
    super(message);
    this.name = "ApiRequestError";
    this.body = body;
  }
}

async function requestJson<T>(path: string, init: RequestInit = {}): Promise<T> {
  const send = () => {
    const headers = new Headers(authHeaders());
    headers.set("accept", "application/json");
    if (init.body !== undefined) headers.set("content-type", "application/json");
    return fetch(`${apiBaseUrl()}${path}`, {
      ...init,
      headers,
      cache: "no-store",
    });
  };
  let response = await send();
  if (response.status === 401) {
    let refreshed = false;
    try {
      await refreshAccessTokens();
      refreshed = true;
    } catch {
      // Leave `refreshed` false: the caller reports the original 401.
    }
    if (refreshed) response = await send();
  }
  if (response.status === 204) return undefined as T;
  const body = (await response.json().catch(() => null)) as unknown;
  if (!response.ok) {
    throw new ApiRequestError(`Request failed (${response.status})`, body);
  }
  return body as T;
}

type PendingAction = "test" | "toggle" | "update" | "rotate" | "delete";

interface PendingState {
  id: string;
  action: PendingAction;
}

interface IssuedCredential {
  label: string;
  rawKey: string;
  kind: "created" | "rotated";
}

function ConfigFields({
  idPrefix,
  draft,
  onChange,
}: {
  idPrefix: string;
  draft: ConfigDraft;
  onChange: (key: keyof ConfigDraft, value: string) => void;
}): React.JSX.Element {
  return (
    <>
      {CONFIG_FIELDS.map((field) => {
        const id = `${idPrefix}-${field.key}`;
        const describedBy = field.hint !== undefined ? `${id}-hint` : undefined;
        return (
          <div key={field.key} className="grid gap-1">
            <Label htmlFor={id}>{field.label}</Label>
            {field.multiline === true ? (
              <Textarea
                id={id}
                value={draft[field.key]}
                rows={2}
                maxLength={1000}
                placeholder={field.placeholder}
                aria-describedby={describedBy}
                onChange={(event) => onChange(field.key, event.target.value)}
              />
            ) : (
              <Input
                id={id}
                value={draft[field.key]}
                maxLength={1000}
                placeholder={field.placeholder}
                aria-describedby={describedBy}
                onChange={(event) => onChange(field.key, event.target.value)}
              />
            )}
            {field.hint !== undefined ? (
              <FieldHint id={describedBy}>{field.hint}</FieldHint>
            ) : null}
          </div>
        );
      })}
    </>
  );
}

function IssuedCredentialPanel({
  issued,
  copied,
  onCopy,
  onDismiss,
}: {
  issued: IssuedCredential;
  copied: boolean;
  onCopy: () => void;
  onDismiss: () => void;
}): React.JSX.Element {
  return (
    <Card>
      <div className="p-4 grid gap-2" role="region" aria-label={`New credential for ${issued.label}`}>
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="m-0 text-[15px] font-semibold">
            New credential for “{issued.label}”
          </h2>
          <Badge tone="warning">shown once</Badge>
          <Badge tone="neutral">
            {issued.kind === "created" ? "connection created" : "credential rotated"}
          </Badge>
        </div>
        <code
          className="block text-[12px] break-all rounded-[var(--m-radius-control)] px-2.5 py-2"
          style={{
            background: "var(--m-surface)",
            border: "1px solid var(--m-border)",
            color: "var(--m-text)",
            fontFamily: "var(--m-font-mono)",
          }}
          data-testid="bi-raw-key"
        >
          {issued.rawKey}
        </code>
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm" variant="secondary" onClick={onCopy}>
            {copied ? "Copied" : "Copy key"}
          </Button>
          <Button size="sm" variant="ghost" onClick={onDismiss}>
            Dismiss
          </Button>
          <span
            role="status"
            aria-live="polite"
            className="text-[12px]"
            style={{ color: "var(--m-status-success-fg)" }}
          >
            {copied ? "Copied to clipboard." : ""}
          </span>
        </div>
        <p
          className="m-0 rounded-[var(--m-radius-control)] px-2.5 py-1.5 text-[12px]"
          role="note"
          style={{
            background: "var(--m-status-warning-bg)",
            color: "var(--m-status-warning-fg)",
          }}
        >
          Copy this key now. It is shown once and will not be displayed again after you refresh,
          leave this page, or reload the connection list.
        </p>
      </div>
    </Card>
  );
}

interface ConnectionCardProps {
  connection: BiConnectionView;
  pendingAction: PendingAction | null;
  anyPending: boolean;
  testResult: BiTestResult | null;
  editing: boolean;
  editDraft: ConfigDraft;
  editDirty: boolean;
  editError: string | null;
  onEditDraftChange: (key: keyof ConfigDraft, value: string) => void;
  onStartEdit: () => void;
  onCancelEdit: () => void;
  onRevertEdit: () => void;
  onSaveEdit: () => void;
  onTest: () => void;
  onToggleEnabled: () => void;
  onRotate: () => void;
  onDelete: () => void;
}

function ConnectionCard({
  connection,
  pendingAction,
  anyPending,
  testResult,
  editing,
  editDraft,
  editDirty,
  editError,
  onEditDraftChange,
  onStartEdit,
  onCancelEdit,
  onRevertEdit,
  onSaveEdit,
  onTest,
  onToggleEnabled,
  onRotate,
  onDelete,
}: ConnectionCardProps): React.JSX.Element {
  const checks = testResult?.checks ?? parseTestChecks(connection.last_test_detail);
  const testedAt = testResult?.tested_at ?? connection.last_tested_at;
  const testOk = testResult?.ok ?? connection.last_test_ok;
  return (
    <Card>
      <div className="p-4 grid gap-3" data-testid={`bi-connection-${connection.id}`}>
        <div className="flex flex-wrap items-start gap-3">
          <div className="grid gap-1 flex-1 min-w-0">
            <div className="flex flex-wrap items-center gap-1.5">
              <h3 className="m-0 text-[14px] font-semibold" style={{ color: "var(--m-text)" }}>
                {connection.label}
              </h3>
              <Badge tone="neutral">{targetKindLabel(connection.target_kind)}</Badge>
              <Badge tone={connection.enabled ? "success" : "neutral"}>
                {connection.enabled ? "enabled" : "disabled"}
              </Badge>
              <Badge tone={connection.credential_active ? "success" : "danger"}>
                {connection.credential_active ? "credential active" : "credential inactive"}
              </Badge>
            </div>
            <div
              className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px]"
              style={{ color: "var(--m-text-secondary)" }}
            >
              <span>
                Key prefix{" "}
                <code style={{ fontFamily: "var(--m-font-mono)" }}>
                  {connection.credential_prefix ?? "—"}
                </code>
              </span>
              <span>
                Scopes:{" "}
                {connection.credential_scopes.length > 0
                  ? connection.credential_scopes.join(", ")
                  : "none"}
              </span>
            </div>
            <div
              className="flex flex-wrap items-center gap-1.5 text-[12px]"
              style={{ color: "var(--m-text-secondary)" }}
            >
              <span>Last test:</span>
              {connection.last_tested_at === null ? (
                <span>not tested yet</span>
              ) : (
                <>
                  <Badge
                    tone={
                      connection.last_test_ok === true
                        ? "success"
                        : connection.last_test_ok === false
                          ? "danger"
                          : "neutral"
                    }
                  >
                    {connection.last_test_ok === true
                      ? "passed"
                      : connection.last_test_ok === false
                        ? "failed"
                        : "recorded"}
                  </Badge>
                  <LocalTime value={connection.last_tested_at} kind="datetime" />
                </>
              )}
            </div>
          </div>
          <div className="flex flex-wrap gap-1.5">
            <Button
              size="sm"
              variant="secondary"
              onClick={onTest}
              disabled={anyPending}
            >
              {pendingAction === "test" ? "Testing…" : "Test"}
            </Button>
            <Button
              size="sm"
              variant="secondary"
              onClick={onToggleEnabled}
              disabled={anyPending}
            >
              {pendingAction === "toggle"
                ? "Saving…"
                : connection.enabled
                  ? "Disable"
                  : "Enable"}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              onClick={onStartEdit}
              disabled={anyPending || editing}
            >
              Edit
            </Button>
            <Button
              size="sm"
              variant="secondary"
              onClick={onRotate}
              disabled={anyPending}
            >
              Rotate credential
            </Button>
            <Button
              size="sm"
              variant="destructive"
              onClick={onDelete}
              disabled={anyPending}
            >
              Delete
            </Button>
          </div>
        </div>

        {testedAt !== null || checks.length > 0 ? (
          <div
            className="grid gap-1 rounded-[var(--m-radius-control)] p-2.5"
            style={{
              background: "var(--m-surface-2)",
              border: "1px solid var(--m-border)",
            }}
          >
            <div className="flex flex-wrap items-center gap-2 text-[12px]">
              <span className="font-medium">Checks</span>
              {testOk === true ? <Badge tone="success">passed</Badge> : null}
              {testOk === false ? <Badge tone="danger">failed</Badge> : null}
              {testedAt !== null ? (
                <span style={{ color: "var(--m-text-secondary)" }}>
                  at <LocalTime value={testedAt} kind="datetime" />
                </span>
              ) : null}
            </div>
            {checks.length > 0 ? (
              <ul className="m-0 p-0 grid gap-1" style={{ listStyle: "none" }}>
                {checks.map((check) => (
                  <li
                    key={check.name}
                    className="flex flex-wrap items-baseline gap-2 text-[12px]"
                  >
                    <Badge tone={check.passed ? "success" : "danger"}>
                      {check.passed ? "pass" : "fail"}
                    </Badge>
                    <code style={{ fontFamily: "var(--m-font-mono)" }}>{check.name}</code>
                    {check.detail !== null ? (
                      <span style={{ color: "var(--m-text-secondary)" }}>{check.detail}</span>
                    ) : null}
                  </li>
                ))}
              </ul>
            ) : null}
          </div>
        ) : null}

        {editing ? (
          <div
            className="grid gap-3 rounded-[var(--m-radius-control)] p-3"
            style={{
              background: "var(--m-surface-2)",
              border: "1px solid var(--m-border)",
            }}
          >
            <p className="m-0 text-[13px] font-medium">Edit connection</p>
            <div
              className="grid gap-3"
              style={{ gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))" }}
            >
              <div className="grid gap-1">
                <Label htmlFor={`bi-edit-label-${connection.id}`}>Label</Label>
                <Input
                  id={`bi-edit-label-${connection.id}`}
                  value={editDraft.label}
                  maxLength={240}
                  onChange={(event) => onEditDraftChange("label", event.target.value)}
                />
              </div>
              <ConfigFields
                idPrefix={`bi-edit-${connection.id}`}
                draft={editDraft}
                onChange={onEditDraftChange}
              />
            </div>
            <p className="m-0 text-[11px]" style={{ color: "var(--m-text-muted)" }}>
              The target kind cannot be changed. To switch targets, create a new connection.
              Financial scope changes when you rotate the credential.
            </p>
            <div className="flex flex-wrap items-start gap-2">
              <SaveBar
                dirty={editDirty}
                saving={pendingAction === "update"}
                error={editError}
                onSave={onSaveEdit}
                onRevert={onRevertEdit}
                saveTestId={`bi-edit-save-${connection.id}`}
                saveLabel="Save connection"
              />
              <Button
                size="sm"
                variant="ghost"
                onClick={onCancelEdit}
                disabled={pendingAction === "update"}
              >
                Cancel
              </Button>
            </div>
          </div>
        ) : null}
      </div>
    </Card>
  );
}

function DatasetCard({
  dataset,
  manifest,
  apiOrigin,
}: {
  dataset: DatasetDefinition;
  manifest: DatasetManifest;
  apiOrigin: string;
}): React.JSX.Element {
  const [copiedRecipe, setCopiedRecipe] = useState<string | null>(null);
  const gate = gateDisplay(dataset.gate);
  const exportAvailable = dataset.primary_key.length > 0;
  const recipes = exportAvailable ? buildDatasetRecipes(dataset, apiOrigin) : [];
  const copyRecipe = async (id: string, text: string): Promise<void> => {
    try {
      if (typeof navigator === "undefined" || typeof navigator.clipboard?.writeText !== "function") {
        return;
      }
      await navigator.clipboard.writeText(text);
      setCopiedRecipe(id);
      window.setTimeout(() => {
        setCopiedRecipe((current) => (current === id ? null : current));
      }, 1500);
    } catch {
      setCopiedRecipe(null);
    }
  };
  return (
    <Card>
      <div className="p-4 grid gap-3" data-testid={`analytics-dataset-${dataset.slug}`}>
        <div className="grid gap-1">
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="m-0 text-[14px] font-semibold" style={{ color: "var(--m-text)" }}>
              {dataset.slug}
            </h3>
            <code
              className="text-[11px]"
              style={{
                color: "var(--m-text-secondary)",
                fontFamily: "var(--m-font-mono)",
              }}
            >
              {dataset.qualified_name}
            </code>
            <span title={gate.description}>
              <Badge tone={gate.tone}>{gate.label}</Badge>
            </span>
          </div>
          <p className="m-0 text-[13px]" style={{ color: "var(--m-text)" }}>
            {dataset.description}
          </p>
          <p className="m-0 text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
            Grain: {dataset.grain}
          </p>
        </div>

        <div
          className="flex flex-wrap items-center gap-1.5 text-[12px]"
          style={{ color: "var(--m-text-secondary)" }}
        >
          <span>Permissions:</span>
          {dataset.permissions.length === 0 ? (
            <span>none</span>
          ) : (
            dataset.permissions.map((permission) => (
              <Badge key={permission} tone="neutral">
                {permission}
              </Badge>
            ))
          )}
        </div>

        <div className="grid gap-1">
          <span className="text-[12px] font-medium" style={{ color: "var(--m-text)" }}>
            Metric refs
          </span>
          {dataset.metric_refs.length === 0 ? (
            <p className="m-0 text-[12px]" style={{ color: "var(--m-text-muted)" }}>
              No metric refs.
            </p>
          ) : (
            <ul className="m-0 p-0 flex flex-wrap gap-1" style={{ listStyle: "none" }}>
              {dataset.metric_refs.map((ref) => (
                <li key={ref}>
                  <Badge tone="neutral">{metricRefLabel(manifest, ref)}</Badge>
                </li>
              ))}
            </ul>
          )}
        </div>

        <details>
          <summary
            className="cursor-pointer text-[12px] font-medium"
            style={{ color: "var(--m-text)" }}
          >
            Columns ({dataset.columns.length})
          </summary>
          <div className="mt-2 overflow-x-auto">
            <Table>
              <thead>
                <tr>
                  <Th>Column</Th>
                  <Th>Type</Th>
                  <Th>Description</Th>
                </tr>
              </thead>
              <tbody>
                {dataset.columns.map((column) => (
                  <Tr key={column.name}>
                    <Td>
                      <code style={{ fontFamily: "var(--m-font-mono)" }}>{column.name}</code>
                    </Td>
                    <Td>
                      <code style={{ fontFamily: "var(--m-font-mono)" }}>{column.value_type}</code>
                    </Td>
                    <Td>
                      {column.description}
                      {column.filterable ? " · filterable" : ""}
                      {column.additive ? " · additive" : ""}
                    </Td>
                  </Tr>
                ))}
              </tbody>
            </Table>
          </div>
        </details>

        <details>
          <summary
            className="cursor-pointer text-[12px] font-medium"
            style={{ color: "var(--m-text)" }}
          >
            Connection recipes (Metabase, Superset, Power BI)
          </summary>
          <div className="mt-2 grid gap-2">
            {!exportAvailable ? (
              <p className="m-0 text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                Export is unavailable for this dataset because it has no stable primary key for
                pagination. Query it through the reports instead.
              </p>
            ) : (
              <>
                {dataset.gate === "financial" ? (
                  <p
                    className="m-0 rounded-[var(--m-radius-control)] px-2.5 py-1.5 text-[12px]"
                    role="note"
                    style={{
                      background: "var(--m-status-warning-bg)",
                      color: "var(--m-status-warning-fg)",
                    }}
                  >
                    Financial dataset: its credential must include{" "}
                    <code>analytics:financial:read</code>. A credential holding only{" "}
                    <code>analytics:read</code> receives a 403.
                  </p>
                ) : null}
                {recipes.map((recipe) => (
                  <div key={recipe.id} className="grid gap-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-[12px] font-medium">{recipe.title}</span>
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => void copyRecipe(recipe.id, recipe.body)}
                      >
                        {copiedRecipe === recipe.id ? "Copied" : "Copy"}
                      </Button>
                      {copiedRecipe === recipe.id ? (
                        <span
                          role="status"
                          className="text-[11px]"
                          style={{ color: "var(--m-status-success-fg)" }}
                        >
                          Copied to clipboard.
                        </span>
                      ) : null}
                    </div>
                    <pre
                      className="m-0 overflow-x-auto rounded-[var(--m-radius-control)] px-2.5 py-1.5 text-[11px]"
                      style={{
                        background: "var(--m-surface)",
                        border: "1px solid var(--m-border)",
                        color: "var(--m-text)",
                        fontFamily: "var(--m-font-mono)",
                      }}
                    >
                      <code>{recipe.body}</code>
                    </pre>
                  </div>
                ))}
                <p className="m-0 text-[11px]" style={{ color: "var(--m-text-muted)" }}>
                  Replace <code>&lt;BI_CONNECTION_KEY&gt;</code> with the raw key shown when you
                  created or rotated the connection. Page with <code>limit</code> (1–500) and the
                  response&apos;s <code>next_cursor</code> as <code>cursor</code>; switch
                  <code> format=json</code> to <code>format=csv</code> or{" "}
                  <code>format=ndjson</code> for other export shapes.
                </p>
              </>
            )}
          </div>
        </details>
      </div>
    </Card>
  );
}

export function BiConnectionsSettings(): React.JSX.Element | null {
  const auth = useRequireAuth();

  const [connections, setConnections] = useState<BiConnectionView[] | null>(null);
  const [connectionsLoading, setConnectionsLoading] = useState(true);
  const [connectionsError, setConnectionsError] = useState<string | null>(null);

  const [manifest, setManifest] = useState<DatasetManifest | null>(null);
  const [datasetsLoading, setDatasetsLoading] = useState(true);
  const [datasetsError, setDatasetsError] = useState<string | null>(null);

  const [draft, setDraft] = useState<ConfigDraft>({ ...EMPTY_CONFIG_DRAFT });
  const [targetKind, setTargetKind] = useState<BiTargetKind>("metabase");
  const [enabled, setEnabled] = useState(true);
  const [includeFinancial, setIncludeFinancial] = useState(false);
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  const [issuedCredential, setIssuedCredential] = useState<IssuedCredential | null>(null);
  const [copiedKey, setCopiedKey] = useState(false);
  const issuedRef = useRef<HTMLDivElement | null>(null);

  const [pending, setPending] = useState<PendingState | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [testResults, setTestResults] = useState<Record<string, BiTestResult>>({});

  const [editingId, setEditingId] = useState<string | null>(null);
  const [editDraft, setEditDraft] = useState<ConfigDraft>({ ...EMPTY_CONFIG_DRAFT });
  const [editError, setEditError] = useState<string | null>(null);

  const [rotateTarget, setRotateTarget] = useState<BiConnectionView | null>(null);
  const [rotateIncludeFinancial, setRotateIncludeFinancial] = useState(false);
  const [rotateError, setRotateError] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<BiConnectionView | null>(null);

  const [apiOrigin, setApiOrigin] = useState("");

  // A reload that started before a completed mutation must not overwrite the
  // newer connection list when its response arrives late.
  const loadSequence = useRef(0);
  const mutationVersion = useRef(0);
  const anyPending = pending !== null || creating || connectionsLoading;

  useEffect(() => {
    setApiOrigin(apiBaseUrl());
  }, []);

  useEffect(() => {
    if (issuedCredential !== null) {
      issuedRef.current?.scrollIntoView({ block: "nearest" });
    }
  }, [issuedCredential]);

  const loadConnections = useCallback(async () => {
    const sequence = ++loadSequence.current;
    const mutationAtStart = mutationVersion.current;
    setConnectionsLoading(true);
    setConnectionsError(null);
    // A list load never carries a raw key; drop any one-time panel still open.
    setIssuedCredential(null);
    setCopiedKey(false);
    try {
      const data = await requestJson<BiConnectionList>(CONNECTIONS_PATH);
      if (sequence !== loadSequence.current || mutationAtStart !== mutationVersion.current) {
        return;
      }
      if (data === null || typeof data !== "object" || !Array.isArray(data.connections)) {
        throw new Error("invalid BI connections response");
      }
      setConnections(data.connections);
    } catch (error) {
      if (sequence !== loadSequence.current || mutationAtStart !== mutationVersion.current) {
        return;
      }
      setConnectionsError(friendlyMutationText(error, "Failed to load BI connections."));
    } finally {
      if (sequence === loadSequence.current) {
        setConnectionsLoading(false);
      }
    }
  }, []);

  const loadDatasets = useCallback(async () => {
    setDatasetsLoading(true);
    setDatasetsError(null);
    try {
      const data = await requestJson<DatasetManifest>(DATASETS_PATH);
      if (data === null || typeof data !== "object" || !Array.isArray(data.datasets)) {
        throw new Error("invalid dataset manifest response");
      }
      setManifest({
        manifest_version: typeof data.manifest_version === "string" ? data.manifest_version : "",
        datasets: data.datasets,
        metric_definitions: Array.isArray(data.metric_definitions) ? data.metric_definitions : [],
      });
    } catch (error) {
      setDatasetsError(
        friendlyMutationText(error, "Failed to load the analytics dataset catalogue."),
      );
    } finally {
      setDatasetsLoading(false);
    }
  }, []);

  useEffect(() => {
    if (auth.status !== "authed") return;
    void loadConnections();
    void loadDatasets();
  }, [auth.status, loadConnections, loadDatasets]);

  const replaceConnection = useCallback((updated: BiConnectionView) => {
    setConnections((current) =>
      current === null
        ? [updated]
        : current.map((connection) => (connection.id === updated.id ? updated : connection)),
    );
  }, []);

  const updateDraft = (key: keyof ConfigDraft, value: string) => {
    setDraft((current) => ({ ...current, [key]: value }));
    setCreateError(null);
  };

  const createConnection = async (): Promise<void> => {
    if (anyPending) return;
    const validation = validateConfigDraft(draft);
    if (validation !== null) {
      setCreateError(validation);
      return;
    }
    setCreating(true);
    setCreateError(null);
    setActionError(null);
    try {
      const issued = await requestJson<BiConnectionIssued>(CONNECTIONS_PATH, {
        method: "POST",
        body: JSON.stringify({
          label: draft.label.trim(),
          target_kind: targetKind,
          config: buildConfig(draft),
          enabled,
          include_financial: includeFinancial,
        }),
      });
      const connection = withoutRawKey(issued);
      mutationVersion.current += 1;
      setConnections((current) => [connection, ...(current ?? [])]);
      setIssuedCredential({ label: connection.label, rawKey: issued.raw_key, kind: "created" });
      setCopiedKey(false);
      setDraft({ ...EMPTY_CONFIG_DRAFT });
      setTargetKind("metabase");
      setEnabled(true);
      setIncludeFinancial(false);
    } catch (error) {
      setCreateError(friendlyMutationText(error, "Failed to create the BI connection."));
    } finally {
      setCreating(false);
    }
  };

  const testConnection = async (connection: BiConnectionView): Promise<void> => {
    if (anyPending) return;
    setPending({ id: connection.id, action: "test" });
    setActionError(null);
    try {
      const result = await requestJson<BiTestResult>(
        `${CONNECTIONS_PATH}/${encodeURIComponent(connection.id)}/test`,
        { method: "POST" },
      );
      mutationVersion.current += 1;
      setTestResults((current) => ({ ...current, [connection.id]: result }));
      replaceConnection({
        ...connection,
        last_tested_at: result.tested_at,
        last_test_ok: result.ok,
        last_test_detail: result.checks,
      });
    } catch (error) {
      setActionError(friendlyMutationText(error, "The connection test failed."));
    } finally {
      setPending(null);
    }
  };

  const toggleEnabled = async (connection: BiConnectionView): Promise<void> => {
    if (anyPending) return;
    setPending({ id: connection.id, action: "toggle" });
    setActionError(null);
    try {
      const updated = await requestJson<BiConnectionView>(
        `${CONNECTIONS_PATH}/${encodeURIComponent(connection.id)}`,
        {
          method: "PATCH",
          body: JSON.stringify({ enabled: !connection.enabled }),
        },
      );
      mutationVersion.current += 1;
      replaceConnection(updated);
    } catch (error) {
      setActionError(friendlyMutationText(error, "Could not update the connection."));
    } finally {
      setPending(null);
    }
  };

  const editingConnection =
    editingId === null
      ? null
      : (connections ?? []).find((connection) => connection.id === editingId) ?? null;
  const originalEditDraft =
    editingConnection === null
      ? null
      : draftFromConfig(editingConnection.label, editingConnection.config);
  const editDirty = originalEditDraft !== null && !draftsEqual(editDraft, originalEditDraft);

  const startEdit = (connection: BiConnectionView): void => {
    setEditingId(connection.id);
    setEditDraft(draftFromConfig(connection.label, connection.config));
    setEditError(null);
    setActionError(null);
  };

  const cancelEdit = (): void => {
    setEditingId(null);
    setEditError(null);
  };

  const revertEdit = (): void => {
    if (originalEditDraft === null) return;
    setEditDraft(originalEditDraft);
    setEditError(null);
  };

  const updateEditDraft = (key: keyof ConfigDraft, value: string): void => {
    setEditDraft((current) => ({ ...current, [key]: value }));
    setEditError(null);
  };

  const saveEdit = async (): Promise<void> => {
    const connection = editingConnection;
    if (connection === null || anyPending) return;
    const validation = validateConfigDraft(editDraft);
    if (validation !== null) {
      setEditError(validation);
      return;
    }
    setPending({ id: connection.id, action: "update" });
    setEditError(null);
    setActionError(null);
    try {
      const updated = await requestJson<BiConnectionView>(
        `${CONNECTIONS_PATH}/${encodeURIComponent(connection.id)}`,
        {
          method: "PATCH",
          body: JSON.stringify({
            label: editDraft.label.trim(),
            config: buildConfig(editDraft),
          }),
        },
      );
      mutationVersion.current += 1;
      replaceConnection(updated);
      setEditingId(null);
    } catch (error) {
      setEditError(friendlyMutationText(error, "Could not save the connection."));
    } finally {
      setPending(null);
    }
  };

  const startRotate = (connection: BiConnectionView): void => {
    setRotateTarget(connection);
    setRotateIncludeFinancial(
      connection.credential_scopes.includes("analytics:financial:read"),
    );
    setRotateError(null);
    setActionError(null);
  };

  const rotateCredential = async (): Promise<void> => {
    const target = rotateTarget;
    if (target === null || anyPending) return;
    setPending({ id: target.id, action: "rotate" });
    setRotateError(null);
    setActionError(null);
    try {
      const issued = await requestJson<BiConnectionIssued>(
        `${CONNECTIONS_PATH}/${encodeURIComponent(target.id)}/credential`,
        {
          method: "POST",
          body: JSON.stringify({ include_financial: rotateIncludeFinancial }),
        },
      );
      const updated = withoutRawKey(issued);
      mutationVersion.current += 1;
      replaceConnection(updated);
      setIssuedCredential({ label: updated.label, rawKey: issued.raw_key, kind: "rotated" });
      setCopiedKey(false);
      setTestResults((current) => {
        const next = { ...current };
        delete next[target.id];
        return next;
      });
      setRotateTarget(null);
    } catch (error) {
      setRotateError(friendlyMutationText(error, "Could not rotate the credential."));
    } finally {
      setPending(null);
    }
  };

  const deleteConnection = async (): Promise<void> => {
    const target = deleteTarget;
    if (target === null || anyPending) return;
    setPending({ id: target.id, action: "delete" });
    setActionError(null);
    try {
      await requestJson<void>(`${CONNECTIONS_PATH}/${encodeURIComponent(target.id)}`, {
        method: "DELETE",
      });
      mutationVersion.current += 1;
      setConnections((current) =>
        (current ?? []).filter((connection) => connection.id !== target.id),
      );
      setTestResults((current) => {
        const next = { ...current };
        delete next[target.id];
        return next;
      });
      if (editingId === target.id) setEditingId(null);
      setDeleteTarget(null);
    } catch (error) {
      setDeleteTarget(null);
      setActionError(friendlyMutationText(error, "Could not delete the connection."));
    } finally {
      setPending(null);
    }
  };

  const copyRawKey = async (): Promise<void> => {
    if (issuedCredential === null) return;
    try {
      if (typeof navigator === "undefined" || typeof navigator.clipboard?.writeText !== "function") {
        return;
      }
      await navigator.clipboard.writeText(issuedCredential.rawKey);
      setCopiedKey(true);
      window.setTimeout(() => setCopiedKey(false), 1500);
    } catch {
      setCopiedKey(false);
    }
  };

  if (auth.status !== "authed") return null;

  const canCreate = draft.label.trim().length > 0 && !anyPending;

  return (
    <div className="grid gap-6 max-w-3xl">
      <SettingsHeader
        title="Reporting"
        description="BI export connections and the curated analytics dataset feed. Connection keys are shown once when minted; the dataset API accepts them in an x-api-key header."
      />

      {issuedCredential !== null ? (
        <div ref={issuedRef}>
          <IssuedCredentialPanel
            issued={issuedCredential}
            copied={copiedKey}
            onCopy={() => void copyRawKey()}
            onDismiss={() => {
              setIssuedCredential(null);
              setCopiedKey(false);
            }}
          />
        </div>
      ) : null}

      <Card>
        <form
          className="p-4 grid gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            void createConnection();
          }}
        >
          <div>
            <h2 className="m-0 text-[15px] font-semibold">Add a BI connection</h2>
            <p
              className="m-0 mt-1 text-[12px]"
              style={{ color: "var(--m-text-secondary)" }}
            >
              Creates a pull target and mints a read-only API key for the analytics dataset feed.
              The raw key is shown once after creation.
            </p>
          </div>
          <div
            className="grid gap-3"
            style={{ gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))" }}
          >
            <div className="grid gap-1">
              <Label htmlFor="bi-create-label">Label</Label>
              <Input
                id="bi-create-label"
                value={draft.label}
                maxLength={240}
                placeholder="e.g. Finance dashboard"
                onChange={(event) => updateDraft("label", event.target.value)}
                required
              />
            </div>
            <div className="grid gap-1">
              <Label htmlFor="bi-create-kind">Target kind</Label>
              <select
                id="bi-create-kind"
                className="m-input"
                value={targetKind}
                onChange={(event) => {
                  setTargetKind(event.target.value as BiTargetKind);
                  setCreateError(null);
                }}
              >
                {TARGET_KINDS.map((kind) => (
                  <option key={kind.value} value={kind.value}>
                    {kind.label}
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div
            className="grid gap-3"
            style={{ gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))" }}
          >
            <ConfigFields idPrefix="bi-create" draft={draft} onChange={updateDraft} />
          </div>
          <FieldHint>
            These fields are non-secret and visible to other admins. Never put an API key or
            password here.
          </FieldHint>

          <div className="grid gap-2">
            <label className="inline-flex items-center gap-2 text-[12px]">
              <input
                type="checkbox"
                checked={enabled}
                onChange={(event) => setEnabled(event.target.checked)}
              />
              Enabled — the connection can be used by a BI tool
            </label>
            <label className="inline-flex items-start gap-2 text-[12px]">
              <input
                type="checkbox"
                checked={includeFinancial}
                aria-describedby="bi-create-financial-warning"
                onChange={(event) => setIncludeFinancial(event.target.checked)}
              />
              <span>
                Allow financial datasets (<code>analytics:financial:read</code>)
              </span>
            </label>
            <p
              id="bi-create-financial-warning"
              className="m-0 rounded-[var(--m-radius-control)] px-2.5 py-1.5 text-[12px]"
              role="note"
              style={{
                background: "var(--m-status-warning-bg)",
                color: "var(--m-status-warning-fg)",
              }}
            >
              Warning: a credential with financial scope can read revenue, cost, margin and
              invoicing datasets. Leave this off unless this BI tool is approved for financial
              data.
            </p>
          </div>

          <div>
            <SaveBar
              dirty={canCreate}
              saving={creating}
              error={createError}
              onSave={() => void createConnection()}
              saveTestId="bi-connection-create"
              saveLabel="Create connection"
            />
          </div>
        </form>
      </Card>

      <section aria-labelledby="bi-connections-heading" className="grid gap-3">
        <div className="flex flex-wrap items-center gap-2">
          <div className="flex-1 min-w-0">
            <h2 id="bi-connections-heading" className="m-0 text-[16px] font-semibold">
              BI connections
            </h2>
            <p
              className="m-0 mt-0.5 text-[12px]"
              style={{ color: "var(--m-text-secondary)" }}
            >
              Pull targets and the read-only keys they use against the dataset feed.
            </p>
          </div>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => void loadConnections()}
            disabled={anyPending}
          >
            Refresh
          </Button>
        </div>

        {connectionsError !== null ? (
          <div
            role="alert"
            className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] px-3 py-2 text-[13px] font-medium"
            style={{
              background: "var(--m-status-danger-bg)",
              color: "var(--m-status-danger-fg)",
            }}
          >
            <span className="flex-1">{connectionsError}</span>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void loadConnections()}
              disabled={anyPending}
            >
              Try again
            </Button>
          </div>
        ) : null}

        {actionError !== null ? (
          <div
            role="alert"
            className="rounded-[var(--m-radius-control)] px-3 py-2 text-[13px] font-medium"
            style={{
              background: "var(--m-status-danger-bg)",
              color: "var(--m-status-danger-fg)",
            }}
          >
            {actionError}
          </div>
        ) : null}

        {connectionsLoading && connections === null ? (
          <Card>
            <div className="flex justify-center p-6">
              <Spinner />
            </div>
          </Card>
        ) : connections === null ? null : connections.length === 0 ? (
          <Card>
            <div className="p-4">
              <EmptyState message="No BI connections yet — add one above to mint its read-only key." />
            </div>
          </Card>
        ) : (
          <div className="grid gap-3" data-testid="bi-connections-list">
            {connections.map((connection) => (
              <ConnectionCard
                key={connection.id}
                connection={connection}
                pendingAction={
                  pending !== null && pending.id === connection.id ? pending.action : null
                }
                anyPending={anyPending}
                testResult={testResults[connection.id] ?? null}
                editing={editingId === connection.id}
                editDraft={editDraft}
                editDirty={editDirty}
                editError={editError}
                onEditDraftChange={updateEditDraft}
                onStartEdit={() => startEdit(connection)}
                onCancelEdit={cancelEdit}
                onRevertEdit={revertEdit}
                onSaveEdit={() => void saveEdit()}
                onTest={() => void testConnection(connection)}
                onToggleEnabled={() => void toggleEnabled(connection)}
                onRotate={() => startRotate(connection)}
                onDelete={() => setDeleteTarget(connection)}
              />
            ))}
          </div>
        )}
      </section>

      <section aria-labelledby="analytics-datasets-heading" className="grid gap-3">
        <div className="flex flex-wrap items-center gap-2">
          <div className="flex-1 min-w-0">
            <h2 id="analytics-datasets-heading" className="m-0 text-[16px] font-semibold">
              Analytics datasets
            </h2>
            <p
              className="m-0 mt-0.5 text-[12px]"
              style={{ color: "var(--m-text-secondary)" }}
            >
              Curated datasets to pull from{" "}
              <code>/api/v1/analytics/datasets/{'{view}'}/data</code> with a connection key
              in the <code>x-api-key</code> header.
            </p>
          </div>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => void loadDatasets()}
            disabled={datasetsLoading}
          >
            Refresh
          </Button>
        </div>

        <p
          className="m-0 rounded-[var(--m-radius-control)] px-2.5 py-1.5 text-[12px]"
          role="note"
          style={{
            background: "var(--m-status-warning-bg)",
            color: "var(--m-status-warning-fg)",
          }}
        >
          {FINANCIAL_SCOPE_NOTE}
        </p>

        {datasetsError !== null ? (
          <div
            role="alert"
            className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] px-3 py-2 text-[13px] font-medium"
            style={{
              background: "var(--m-status-danger-bg)",
              color: "var(--m-status-danger-fg)",
            }}
          >
            <span className="flex-1">{datasetsError}</span>
            <Button variant="secondary" size="sm" onClick={() => void loadDatasets()}>
              Try again
            </Button>
          </div>
        ) : null}

        {datasetsLoading && manifest === null ? (
          <Card>
            <div className="flex justify-center p-6">
              <Spinner />
            </div>
          </Card>
        ) : manifest === null ? null : manifest.datasets.length === 0 ? (
          <Card>
            <div className="p-4">
              <EmptyState message="No analytics datasets are available for your permissions." />
            </div>
          </Card>
        ) : (
          <div className="grid gap-3" data-testid="analytics-datasets-list">
            {manifest.datasets.map((dataset) => (
              <DatasetCard
                key={dataset.slug}
                dataset={dataset}
                manifest={manifest}
                apiOrigin={apiOrigin}
              />
            ))}
          </div>
        )}
      </section>

      <Dialog
        open={rotateTarget !== null}
        onOpenChange={(open) => {
          if (!open && pending === null) setRotateTarget(null);
        }}
      >
        <DialogContent
          title={`Rotate credential for “${rotateTarget?.label ?? ""}”?`}
          description="The current API key is revoked immediately. The new raw key is shown once after rotation."
        >
          <div className="grid gap-2">
            {rotateError !== null ? (
              <p
                role="alert"
                className="m-0 rounded-[var(--m-radius-control)] px-2.5 py-1.5 text-[12px]"
                style={{
                  background: "var(--m-status-danger-bg)",
                  color: "var(--m-status-danger-fg)",
                }}
              >
                {rotateError}
              </p>
            ) : null}
            <label className="inline-flex items-start gap-2 text-[12px]">
              <input
                type="checkbox"
                checked={rotateIncludeFinancial}
                aria-describedby="bi-rotate-financial-warning"
                onChange={(event) => setRotateIncludeFinancial(event.target.checked)}
              />
              <span>
                Allow financial datasets (<code>analytics:financial:read</code>)
              </span>
            </label>
            <p
              id="bi-rotate-financial-warning"
              className="m-0 text-[12px]"
              style={{ color: "var(--m-status-warning-fg)" }}
            >
              A financial-scoped credential can read revenue, cost, margin and invoicing datasets.
            </p>
          </div>
          <DialogActions>
            <Button
              variant="secondary"
              onClick={() => setRotateTarget(null)}
              disabled={pending !== null || creating}
            >
              Cancel
            </Button>
            <Button
              onClick={() => void rotateCredential()}
              disabled={pending !== null || creating}
            >
              {pending?.action === "rotate" ? "Rotating…" : "Rotate credential"}
            </Button>
          </DialogActions>
        </DialogContent>
      </Dialog>

      <ConfirmDestructive
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open && pending === null) setDeleteTarget(null);
        }}
        title={`Delete “${deleteTarget?.label ?? ""}”?`}
        body="Deleting this connection revokes its API key immediately. Any BI tool still using that key stops working."
        confirmLabel="Delete connection"
        busy={pending?.action === "delete"}
        onConfirm={() => void deleteConnection()}
      />
    </div>
  );
}
