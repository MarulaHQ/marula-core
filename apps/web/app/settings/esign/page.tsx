// /settings/esign — e-signature provider settings (issue 406).
//
// Purpose: the admin surface for e-signature connections: provider catalogue,
// connections with write-only sealed credentials, connection test, enable /
// disable, webhook URL rotation and credential replacement, plus the org
// export policy switch for signed-copy metadata.
//
// RBAC: esign:read opens the page; esign:manage is required for every write
// (create, update, test, enable/disable, rotate token, delete, export policy).
// A member without esign:read gets an honest not-available state and no
// fetches. Nothing renders a credential value after submit.
//
// Policy shown here: signed-copy bytes never enter an export bundle. The
// `esign.export_signed_copies` switch is off by default; when on, exports
// include only request metadata and sha256 file references, never secrets or
// PDF bytes, and every change is audited.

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
import Link from "next/link";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  NotAvailable,
  SettingsHeader,
} from "../../../components/settings/settings-shell";
import { LocalTime } from "../../../components/local-time";
import { apiBaseUrl, useRequireAuth } from "../../../lib/api";
import {
  ESIGN_LIMITS,
  esignApi,
  type EsignConnectionView,
  type EsignProviderView,
  type EsignWebhookTokenResponse,
} from "../../../lib/esign";

const READ = "esign:read";
const MANAGE = "esign:manage";

function statusTone(status: string): "neutral" | "success" | "warning" | "danger" {
  switch (status) {
    case "connected":
      return "success";
    case "error":
      return "danger";
    case "unconfigured":
      return "warning";
    default:
      return "neutral";
  }
}

function statusLabel(status: string): string {
  switch (status) {
    case "connected":
      return "Connected";
    case "error":
      return "Test failed";
    case "unconfigured":
      return "Not tested";
    default:
      return status;
  }
}

function FieldSelect({
  id,
  value,
  onChange,
  children,
  disabled,
}: {
  id?: string;
  value: string;
  onChange: (value: string) => void;
  children: React.ReactNode;
  disabled?: boolean;
}) {
  return (
    <select
      id={id}
      value={value}
      disabled={disabled}
      onChange={(event) => onChange(event.target.value)}
      className="h-[var(--m-density-control)] w-full rounded-[var(--m-radius-control)] border px-2 text-[13px]"
      style={{
        borderColor: "var(--m-border)",
        background: "var(--m-surface)",
        color: "var(--m-text)",
      }}
    >
      {children}
    </select>
  );
}

export default function EsignSettingsPage() {
  const auth = useRequireAuth();
  const permissions = auth.me?.permissions ?? [];
  const canRead = permissions.includes(READ) || permissions.includes(MANAGE);
  const canManage = permissions.includes(MANAGE);

  const [providers, setProviders] = useState<EsignProviderView[] | null>(null);
  const [connections, setConnections] = useState<EsignConnectionView[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  // Create form.
  const [providerKey, setProviderKey] = useState("");
  const [label, setLabel] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [testMode, setTestMode] = useState(false);
  const [secrets, setSecrets] = useState<Record<string, string>>({});
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  // Inline edit form.
  const [editId, setEditId] = useState<string | null>(null);
  const [editLabel, setEditLabel] = useState("");
  const [editBaseUrl, setEditBaseUrl] = useState("");
  const [editTestMode, setEditTestMode] = useState(false);
  const [editSecrets, setEditSecrets] = useState<Record<string, string>>({});
  const [replaceSecrets, setReplaceSecrets] = useState(false);
  const [editError, setEditError] = useState<string | null>(null);

  // Webhook token is shown once; the DB stores only its hash.
  const [webhookTokens, setWebhookTokens] = useState<Record<string, EsignWebhookTokenResponse>>(
    {},
  );
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<
    Record<
      string,
      { ok: boolean; account: string | null; detail: string | null; configVersion: number }
    >
  >({});

  // Export policy.
  const [exportEnabled, setExportEnabled] = useState<boolean | null>(null);
  const [savingExport, setSavingExport] = useState(false);

  const loadSeq = useRef(0);
  const exportMutationSeq = useRef(0);

  const load = useCallback(async () => {
    const seq = ++loadSeq.current;
    const exportSeq = exportMutationSeq.current;
    setLoadError(null);
    const [providersResult, connectionsResult, exportResult] = await Promise.all([
      esignApi.listProviders(),
      esignApi.listConnections(),
      esignApi.getExportSetting(),
    ]);
    if (loadSeq.current !== seq) return;
    if (!providersResult.ok) {
      setLoadError(providersResult.message);
      return;
    }
    if (!connectionsResult.ok) {
      setLoadError(connectionsResult.message);
      return;
    }
    setProviders(providersResult.data.providers);
    setConnections(connectionsResult.data);
    if (exportMutationSeq.current === exportSeq) {
      if (exportResult.ok) {
        setExportEnabled(exportResult.data.enabled);
      } else {
        setExportEnabled(null);
      }
    }
    setProviderKey((current) => {
      if (current !== "" && providersResult.data.providers.some((p) => p.key === current)) {
        return current;
      }
      return providersResult.data.providers[0]?.key ?? "";
    });
  }, []);

  useEffect(() => {
    if (auth.status !== "authed" || !canRead) return;
    void load();
    return () => {
      loadSeq.current += 1;
    };
  }, [auth.status, canRead, load]);

  useEffect(() => {
    setSecrets({});
  }, [providerKey]);

  const selectedProvider = (providers ?? []).find((p) => p.key === providerKey) ?? null;

  if (auth.status !== "authed") {
    return <Spinner aria-label="Loading" />;
  }
  if (!canRead) {
    return (
      <div className="grid gap-6 max-w-3xl">
        <SettingsHeader
          title="E-signature"
          description="Connect an e-signature provider, test it and control the webhook."
        />
        <NotAvailable
          what="E-signature settings"
          hint="this needs the esign:read permission; an owner or admin can grant it in Roles and permissions"
        />
      </div>
    );
  }

  async function createConnection() {
    if (selectedProvider === null) {
      setCreateError("Choose a provider.");
      return;
    }
    const trimmedLabel = label.trim();
    if (trimmedLabel.length === 0) {
      setCreateError("Give this connection a short label.");
      return;
    }
    if (Array.from(trimmedLabel).length > ESIGN_LIMITS.labelChars) {
      setCreateError(`Label must be at most ${ESIGN_LIMITS.labelChars} characters.`);
      return;
    }
    if (baseUrl.trim() !== "" && Array.from(baseUrl.trim()).length > ESIGN_LIMITS.baseUrlChars) {
      setCreateError(`Base URL must be at most ${ESIGN_LIMITS.baseUrlChars} characters.`);
      return;
    }
    const secretList = selectedProvider.secret_fields
      .map((field) => ({ name: field.name, value: (secrets[field.name] ?? "").trim() }))
      .filter((field) => field.value.length > 0);
    for (const field of selectedProvider.secret_fields) {
      if (field.required && !secretList.some((s) => s.name === field.name)) {
        setCreateError(`${field.label} is required for ${selectedProvider.display_name}.`);
        return;
      }
    }
    setCreating(true);
    setCreateError(null);
    setNotice(null);
    const result = await esignApi.createConnection({
      provider_key: selectedProvider.key,
      label: trimmedLabel,
      base_url: baseUrl.trim() === "" ? null : baseUrl.trim(),
      settings: { test_mode: testMode },
      secrets: secretList,
    });
    setCreating(false);
    if (!result.ok) {
      setCreateError(result.message);
      return;
    }
    setLabel("");
    setBaseUrl("");
    setTestMode(false);
    setSecrets({});
    setNotice(
      "Connection saved with write-only credentials. Run the connection test before enabling it.",
    );
    await load();
  }

  async function runTest(connection: EsignConnectionView) {
    setBusy(`test-${connection.id}`);
    setActionError(null);
    setNotice(null);
    setTestResult((current) => {
      const next = { ...current };
      delete next[connection.id];
      return next;
    });
    const result = await esignApi.testConnection(connection.id);
    setBusy(null);
    if (!result.ok) {
      setActionError(result.message);
      return;
    }
    setTestResult((current) => ({
      ...current,
      [connection.id]: {
        ok: result.data.result.ok,
        account: result.data.result.account_label,
        detail: result.data.result.detail,
        configVersion: result.data.connection.config_version,
      },
    }));
    await load();
  }

  async function setEnabled(connection: EsignConnectionView, enabled: boolean) {
    setBusy(`toggle-${connection.id}`);
    setActionError(null);
    setNotice(null);
    const result = enabled
      ? await esignApi.enableConnection(connection.id)
      : await esignApi.disableConnection(connection.id);
    setBusy(null);
    if (!result.ok) {
      setActionError(result.message);
      return;
    }
    setNotice(enabled ? "Connection enabled for sending." : "Connection disabled.");
    await load();
  }

  async function rotateToken(connection: EsignConnectionView) {
    setBusy(`rotate-${connection.id}`);
    setActionError(null);
    setNotice(null);
    setCopiedId(null);
    const result = await esignApi.rotateWebhookToken(connection.id);
    setBusy(null);
    if (!result.ok) {
      setActionError(result.message);
      return;
    }
    setWebhookTokens((current) => ({ ...current, [connection.id]: result.data }));
    setNotice(
      "A new webhook URL was issued. Copy it now — the token is shown once and only its hash is stored.",
    );
    await load();
  }

  async function copyWebhook(connectionId: string, path: string) {
    const url = `${apiBaseUrl()}${path}`;
    try {
      await navigator.clipboard.writeText(url);
      setCopiedId(connectionId);
    } catch {
      setActionError("Copying to the clipboard was blocked. Select the URL field and copy it manually.");
    }
  }

  async function removeConnection(connection: EsignConnectionView) {
    if (!window.confirm(`Delete the ${connection.label} connection? This cannot be undone.`)) {
      return;
    }
    setBusy(`delete-${connection.id}`);
    setActionError(null);
    setNotice(null);
    const result = await esignApi.deleteConnection(connection.id);
    setBusy(null);
    if (!result.ok) {
      setActionError(result.message);
      return;
    }
    setNotice("Connection deleted.");
    await load();
  }

  function openEdit(connection: EsignConnectionView) {
    setEditId(connection.id);
    setEditLabel(connection.label);
    setEditBaseUrl(connection.base_url ?? "");
    setEditTestMode(connection.settings.test_mode === true);
    setEditSecrets({});
    setReplaceSecrets(false);
    setEditError(null);
  }

  async function saveEdit(connection: EsignConnectionView, provider: EsignProviderView | null) {
    const trimmedLabel = editLabel.trim();
    if (trimmedLabel.length === 0) {
      setEditError("Give this connection a short label.");
      return;
    }
    if (Array.from(trimmedLabel).length > ESIGN_LIMITS.labelChars) {
      setEditError(`Label must be at most ${ESIGN_LIMITS.labelChars} characters.`);
      return;
    }
    let secretList: { name: string; value: string }[] | undefined;
    if (replaceSecrets && provider !== null) {
      secretList = provider.secret_fields
        .map((field) => ({ name: field.name, value: (editSecrets[field.name] ?? "").trim() }))
        .filter((field) => field.value.length > 0);
      const list = secretList;
      for (const field of provider.secret_fields) {
        if (field.required && !list.some((s) => s.name === field.name)) {
          setEditError(`${field.label} is required when replacing credentials.`);
          return;
        }
      }
    }
    setBusy(`save-${connection.id}`);
    setEditError(null);
    setActionError(null);
    setNotice(null);
    const result = await esignApi.updateConnection(connection.id, {
      label: trimmedLabel,
      base_url: editBaseUrl.trim() === "" ? null : editBaseUrl.trim(),
      settings: { ...connection.settings, test_mode: editTestMode },
      ...(secretList !== undefined ? { secrets: secretList } : {}),
    });
    setBusy(null);
    if (!result.ok) {
      setEditError(result.message);
      return;
    }
    setEditId(null);
    setEditSecrets({});
    setReplaceSecrets(false);
    setNotice("Connection updated. Configuration changes require a fresh connection test.");
    await load();
  }

  async function toggleExport() {
    if (exportEnabled === null) return;
    exportMutationSeq.current += 1;
    setSavingExport(true);
    setActionError(null);
    setNotice(null);
    const result = await esignApi.updateExportSetting(!exportEnabled);
    setSavingExport(false);
    // Invalidate any list/detail read that started while this mutation was in
    // flight so an older policy response cannot overwrite the saved value.
    exportMutationSeq.current += 1;
    if (!result.ok) {
      setActionError(result.message);
      return;
    }
    setExportEnabled(result.data.enabled);
    setNotice(
      result.data.enabled
        ? "Export bundles will include signature-request metadata and sha256 file references."
        : "Export bundles no longer include signature-request metadata.",
    );
  }

  return (
    <div className="grid gap-6 max-w-3xl">
      <SettingsHeader
        title="E-signature"
        description="Connect Dropbox Sign (or another installed e-signature provider), test the connection, and copy the webhook URL into the provider's callback settings."
      />

      {loadError !== null ? (
        <Card className="grid gap-2 p-4">
          <p role="alert" className="text-[12px]" style={{ color: "var(--m-status-danger-fg)" }}>
            {loadError}
          </p>
          <div>
            <Button variant="secondary" size="sm" onClick={() => void load()}>
              Try again
            </Button>
          </div>
        </Card>
      ) : null}

      {actionError !== null ? (
        <p
          role="alert"
          data-testid="esign-settings-error"
          className="text-[12px]"
          style={{ color: "var(--m-status-danger-fg)" }}
        >
          {actionError}
        </p>
      ) : null}
      {notice !== null ? (
        <p role="status" data-testid="esign-settings-notice" className="text-[12px]">
          {notice}
        </p>
      ) : null}

      {providers === null && connections === null && loadError === null ? (
        <Card className="p-5">
          <Spinner aria-label="Loading e-signature settings" />
        </Card>
      ) : null}

      {providers !== null ? (
        <Card className="grid gap-4 p-5" data-testid="esign-create-card">
          <h2 className="text-sm font-semibold">Add a connection</h2>
          {providers.length === 0 ? (
            <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
              No e-signature provider is available yet. Enable the bundled Dropbox Sign plugin in{" "}
              <Link href="/settings/plugins" className="underline">
                Settings → Plugins
              </Link>
              .
            </p>
          ) : (
            <form
              className="grid gap-4"
              noValidate
              onSubmit={(event) => {
                event.preventDefault();
                if (!canManage || creating) return;
                void createConnection();
              }}
            >
              <div className="grid gap-2 sm:grid-cols-2">
                <div className="grid gap-1">
                  <Label htmlFor="esign-provider">Provider</Label>
                  <FieldSelect
                    id="esign-provider"
                    value={providerKey}
                    onChange={setProviderKey}
                    disabled={!canManage || creating}
                  >
                    {providers.map((provider) => (
                      <option key={provider.key} value={provider.key}>
                        {provider.display_name}
                        {provider.bundled ? " (bundled)" : ""}
                      </option>
                    ))}
                  </FieldSelect>
                </div>
                <div className="grid gap-1">
                  <Label htmlFor="esign-label">Label</Label>
                  <Input
                    id="esign-label"
                    value={label}
                    onChange={(event) => setLabel(event.target.value)}
                    disabled={!canManage || creating}
                    placeholder="Dropbox Sign — production"
                    data-testid="esign-label"
                  />
                </div>
              </div>
              {selectedProvider !== null ? (
                <div className="grid gap-2">
                  <p className="text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                    {selectedProvider.description}
                  </p>
                  <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                    {selectedProvider.setup_guidance}
                  </p>
                </div>
              ) : null}
              <div className="grid gap-1">
                <Label htmlFor="esign-baseurl">API base URL (optional)</Label>
                <Input
                  id="esign-baseurl"
                  value={baseUrl}
                  onChange={(event) => setBaseUrl(event.target.value)}
                  disabled={!canManage || creating}
                  placeholder="https://api.hellosign.com/v1"
                  data-testid="esign-baseurl"
                />
                <FieldHint>
                  Leave empty for the provider's default. Only https URLs the plugin's consented
                  egress scope allows will connect.
                </FieldHint>
              </div>
              <label className="flex items-center gap-2 text-[13px]">
                <input
                  type="checkbox"
                  checked={testMode}
                  disabled={!canManage || creating}
                  onChange={(event) => setTestMode(event.target.checked)}
                  data-testid="esign-test-mode"
                />
                Test mode (provider requests are marked as tests; no live envelopes)
              </label>
              {selectedProvider !== null
                ? selectedProvider.secret_fields.map((field) => (
                    <div key={field.name} className="grid gap-1">
                      <Label htmlFor={`esign-secret-${field.name}`}>
                        {field.label}
                        {field.required ? " (required)" : " (optional)"}
                      </Label>
                      <Input
                        id={`esign-secret-${field.name}`}
                        type="password"
                        autoComplete="off"
                        value={secrets[field.name] ?? ""}
                        disabled={!canManage || creating}
                        onChange={(event) =>
                          setSecrets((current) => ({
                            ...current,
                            [field.name]: event.target.value,
                          }))
                        }
                        data-testid={`esign-secret-${field.name}`}
                      />
                      <FieldHint>
                        Stored write-only and encrypted. Never shown again after saving.
                      </FieldHint>
                    </div>
                  ))
                : null}
              {createError !== null ? (
                <p
                  role="alert"
                  data-testid="esign-create-error"
                  className="text-[12px]"
                  style={{ color: "var(--m-status-danger-fg)" }}
                >
                  {createError}
                </p>
              ) : null}
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  type="submit"
                  disabled={!canManage || creating || selectedProvider === null}
                  data-testid="esign-create"
                >
                  {creating ? "Saving…" : "Save connection"}
                </Button>
                {!canManage ? (
                  <span className="text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                    esign:manage is required to add or change connections.
                  </span>
                ) : null}
              </div>
            </form>
          )}
        </Card>
      ) : null}

      <Card className="grid gap-4 p-5" data-testid="esign-connections-card">
        <h2 className="text-sm font-semibold">Connections</h2>
        {connections === null ? (
          <Spinner aria-label="Loading connections" />
        ) : connections.length === 0 ? (
          <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
            No e-signature connection yet. Add one above, then run the connection test.
          </p>
        ) : (
          <div className="grid gap-3">
            {connections.map((connection) => {
              const provider =
                (providers ?? []).find((p) => p.key === connection.provider_key) ?? null;
              const token = webhookTokens[connection.id];
              const storedResult = testResult[connection.id];
              const result =
                storedResult !== undefined &&
                storedResult.configVersion === connection.config_version
                  ? storedResult
                  : undefined;
              const rowBusy = busy !== null;
              return (
                <div
                  key={connection.id}
                  className="grid gap-3 rounded-[var(--m-radius-control)] border p-4"
                  style={{ borderColor: "var(--m-border)" }}
                  data-testid={`esign-connection-${connection.id}`}
                >
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div>
                      <p className="text-[13px] font-semibold">
                        {connection.label}{" "}
                        <span style={{ color: "var(--m-text-muted)" }}>
                          · {connection.provider_name}
                        </span>
                      </p>
                      <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                        {connection.provider_entry_key} · config v{connection.config_version}
                        {connection.last_tested_at !== null ? (
                          <>
                            {" "}
                            · tested <LocalTime value={connection.last_tested_at} />
                          </>
                        ) : null}
                      </p>
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <Badge tone={statusTone(connection.status)}>
                        {statusLabel(connection.status)}
                      </Badge>
                      {connection.enabled ? (
                        <Badge tone="success">Sending on</Badge>
                      ) : (
                        <Badge tone="neutral">Sending off</Badge>
                      )}
                      {connection.retest_required ? (
                        <Badge tone="warning">Test required</Badge>
                      ) : null}
                    </div>
                  </div>

                  <div className="grid gap-1 text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                    <p>
                      Credentials:{" "}
                      {connection.secrets_unreadable ? (
                        <span style={{ color: "var(--m-status-danger-fg)" }}>
                          stored credentials cannot be opened under the active key — re-enter them
                        </span>
                      ) : connection.secrets_configured ? (
                        <span style={{ color: "var(--m-text)" }}>
                          stored ({connection.secrets_set.join(", ")})
                        </span>
                      ) : (
                        "none stored"
                      )}
                    </p>
                    {connection.status_detail !== null && connection.status_detail !== "" ? (
                      <p>Last test: {connection.status_detail}</p>
                    ) : null}
                    {connection.base_url !== null ? <p>Base URL: {connection.base_url}</p> : null}
                    <p>
                      Webhook token:{" "}
                      {connection.webhook_token_configured ? (
                        <>
                          configured
                          {connection.webhook_token_rotated_at !== null ? (
                            <>
                              {" "}
                              · rotated <LocalTime value={connection.webhook_token_rotated_at} />
                            </>
                          ) : null}
                        </>
                      ) : (
                        "not issued yet — rotate to get a URL"
                      )}
                    </p>
                    {connection.settings.test_mode === true ? (
                      <p>Test mode is on.</p>
                    ) : null}
                  </div>

                  {result !== undefined ? (
                    <p
                      role="status"
                      className="text-[12px]"
                      data-testid={`esign-test-result-${connection.id}`}
                      style={{
                        color: result.ok
                          ? "var(--m-status-success-fg)"
                          : "var(--m-status-danger-fg)",
                      }}
                    >
                      {result.ok
                        ? `Connection test passed${result.account ? ` for ${result.account}` : ""}.`
                        : `Connection test failed: ${result.detail ?? "the provider refused the check"}`}
                    </p>
                  ) : null}

                  {token !== undefined ? (
                    <div className="grid gap-2 rounded-[var(--m-radius-control)] border p-3" style={{ borderColor: "var(--m-border)" }}>
                      <Label htmlFor={`esign-webhook-url-${connection.id}`}>
                        Webhook URL (shown once)
                      </Label>
                      <Input
                        id={`esign-webhook-url-${connection.id}`}
                        readOnly
                        value={`${apiBaseUrl()}${token.webhook_path}`}
                        onFocus={(event) => event.currentTarget.select()}
                        data-testid={`esign-webhook-url-${connection.id}`}
                      />
                      <FieldHint>
                        Paste this URL into the provider&apos;s callback settings. Rotating again
                        invalidates this URL immediately.
                      </FieldHint>
                      <div className="flex flex-wrap items-center gap-2">
                        <Button
                          size="sm"
                          variant="secondary"
                          onClick={() => void copyWebhook(connection.id, token.webhook_path)}
                          data-testid={`esign-copy-webhook-${connection.id}`}
                        >
                          {copiedId === connection.id ? "Copied" : "Copy webhook URL"}
                        </Button>
                      </div>
                    </div>
                  ) : null}

                  <div className="flex flex-wrap gap-2">
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={!canManage || rowBusy || !connection.secrets_configured || connection.secrets_unreadable}
                      onClick={() => void runTest(connection)}
                      data-testid={`esign-test-${connection.id}`}
                    >
                      {busy === `test-${connection.id}` ? "Testing…" : "Test connection"}
                    </Button>
                    {connection.enabled ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={!canManage || rowBusy}
                        onClick={() => void setEnabled(connection, false)}
                        data-testid={`esign-disable-${connection.id}`}
                      >
                        {busy === `toggle-${connection.id}` ? "Saving…" : "Disable sending"}
                      </Button>
                    ) : (
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={!canManage || rowBusy || connection.retest_required || connection.status !== "connected"}
                        onClick={() => void setEnabled(connection, true)}
                        data-testid={`esign-enable-${connection.id}`}
                      >
                        {busy === `toggle-${connection.id}` ? "Saving…" : "Enable sending"}
                      </Button>
                    )}
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={!canManage || rowBusy}
                      onClick={() => void rotateToken(connection)}
                      data-testid={`esign-rotate-${connection.id}`}
                    >
                      {busy === `rotate-${connection.id}`
                        ? "Rotating…"
                        : connection.webhook_token_configured
                          ? "Rotate webhook URL"
                          : "Create webhook URL"}
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={!canManage || rowBusy}
                      onClick={() => openEdit(connection)}
                    >
                      Edit settings
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={!canManage || rowBusy}
                      onClick={() => void removeConnection(connection)}
                      data-testid={`esign-delete-${connection.id}`}
                    >
                      {busy === `delete-${connection.id}` ? "Deleting…" : "Delete"}
                    </Button>
                  </div>
                  {!connection.retest_required && connection.status !== "connected" ? (
                    <FieldHint>
                      Enabling needs a successful connection test first. Untested or changed
                      settings keep sending off.
                    </FieldHint>
                  ) : null}

                  {editId === connection.id ? (
                    <form
                      className="grid gap-3 rounded-[var(--m-radius-control)] border p-3"
                      style={{ borderColor: "var(--m-border)" }}
                      noValidate
                      onSubmit={(event) => {
                        event.preventDefault();
                        if (!canManage || rowBusy) return;
                        void saveEdit(connection, provider);
                      }}
                      data-testid={`esign-edit-${connection.id}`}
                    >
                      <div className="grid gap-2 sm:grid-cols-2">
                        <div className="grid gap-1">
                          <Label htmlFor={`esign-edit-label-${connection.id}`}>Label</Label>
                          <Input
                            id={`esign-edit-label-${connection.id}`}
                            value={editLabel}
                            onChange={(event) => setEditLabel(event.target.value)}
                            disabled={rowBusy}
                          />
                        </div>
                        <div className="grid gap-1">
                          <Label htmlFor={`esign-edit-base-${connection.id}`}>Base URL</Label>
                          <Input
                            id={`esign-edit-base-${connection.id}`}
                            value={editBaseUrl}
                            onChange={(event) => setEditBaseUrl(event.target.value)}
                            disabled={rowBusy}
                            placeholder="https://api.hellosign.com/v1"
                          />
                        </div>
                      </div>
                      <label className="flex items-center gap-2 text-[13px]">
                        <input
                          type="checkbox"
                          checked={editTestMode}
                          disabled={rowBusy}
                          onChange={(event) => setEditTestMode(event.target.checked)}
                        />
                        Test mode
                      </label>
                      <label className="flex items-center gap-2 text-[13px]">
                        <input
                          type="checkbox"
                          checked={replaceSecrets}
                          disabled={rowBusy}
                          onChange={(event) => setReplaceSecrets(event.target.checked)}
                        />
                        Replace credentials
                      </label>
                      {replaceSecrets && provider !== null
                        ? provider.secret_fields.map((field) => (
                            <div key={field.name} className="grid gap-1">
                              <Label htmlFor={`esign-edit-secret-${connection.id}-${field.name}`}>
                                {field.label}
                                {field.required ? " (required)" : " (optional)"}
                              </Label>
                              <Input
                                id={`esign-edit-secret-${connection.id}-${field.name}`}
                                type="password"
                                autoComplete="off"
                                value={editSecrets[field.name] ?? ""}
                                disabled={rowBusy}
                                onChange={(event) =>
                                  setEditSecrets((current) => ({
                                    ...current,
                                    [field.name]: event.target.value,
                                  }))
                                }
                              />
                            </div>
                          ))
                        : null}
                      <FieldHint>
                        Changing any setting or credential bumps the config version; sending stays
                        off until a fresh connection test passes.
                      </FieldHint>
                      {editError !== null ? (
                        <p
                          role="alert"
                          className="text-[12px]"
                          style={{ color: "var(--m-status-danger-fg)" }}
                        >
                          {editError}
                        </p>
                      ) : null}
                      <div className="flex flex-wrap gap-2">
                        <Button
                          type="submit"
                          size="sm"
                          disabled={rowBusy}
                          data-testid={`esign-save-${connection.id}`}
                        >
                          {busy === `save-${connection.id}` ? "Saving…" : "Save changes"}
                        </Button>
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          disabled={rowBusy}
                          onClick={() => setEditId(null)}
                        >
                          Cancel
                        </Button>
                      </div>
                    </form>
                  ) : null}
                </div>
              );
            })}
          </div>
        )}
      </Card>

      <Card className="grid gap-3 p-5" data-testid="esign-export-policy">
        <h2 className="text-sm font-semibold">Signed copies in org exports</h2>
        <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
          Off by default. When on, an org export bundle includes signature-request metadata and
          sha256 file references (snapshot, signed PDF and certificate). It never includes
          credentials, webhook tokens, recipient emails or PDF bytes. Signed copies themselves are
          downloaded only through the authenticated request download.
        </p>
        <div className="flex flex-wrap items-center gap-3">
          <Badge tone={exportEnabled === true ? "success" : "neutral"}>
            {exportEnabled === null ? "Unavailable" : exportEnabled ? "Included" : "Not included"}
          </Badge>
          <Button
            variant="secondary"
            size="sm"
            disabled={!canManage || savingExport || exportEnabled === null}
            onClick={() => void toggleExport()}
            data-testid="esign-export-toggle"
          >
            {savingExport
              ? "Saving…"
              : exportEnabled === true
                ? "Stop including signed-copy metadata"
                : "Include signed-copy metadata in exports"}
          </Button>
          <Link href="/settings/export" className="text-[12px] underline">
            Open export settings
          </Link>
        </div>
        {!canManage ? (
          <FieldHint>Changing this policy needs the esign:manage permission and is audited.</FieldHint>
        ) : (
          <FieldHint>Every change to this policy is recorded in the audit trail.</FieldHint>
        )}
      </Card>
    </div>
  );
}
