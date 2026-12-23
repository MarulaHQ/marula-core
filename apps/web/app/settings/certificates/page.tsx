// /settings/certificates — owner/admin certificate lifecycle health and
// guided lifecycle actions for a self-hosted deployment.
//
// Purpose: show the safe core-tls status (CA/leaf expiry, fingerprints,
// verification, SAN drift, affected link, severity, rollover and last apply
// state), let an admin request renew/rotate/apply/rollover/backup/restore, and
// link the operator guide. The API returns redacted data only — no key bytes.
//
// Non-purpose: no certificate parsing or generation in the browser; no status
// for non-admins (they get the typed not-available state and no fetch); no
// claim that a request-only action (apply/backup/restore) already ran.
"use client";

import {
  Badge,
  Button,
  Card,
  Spinner,
} from "@marula-core/ui";
import { useCallback, useEffect, useRef, useState } from "react";
import { LocalTime } from "../../../components/local-time";
import {
  NotAvailable,
  SettingsHeader,
} from "../../../components/settings/settings-shell";
import { useRequireAuth } from "../../../lib/api";
import {
  fetchCertificateStatus,
  isCertificateAdmin,
  postCertificateAction,
  type CertificateActionKind,
  type CertificateLeafView,
  type CertificateLifecycleView,
  type CertificateLifecycleState,
} from "../../../lib/certificates";

const GUIDED_COMMANDS: { label: string; command: string }[] = [
  {
    label: "Check status and SAN drift",
    command: 'marula tls status --dir "$TLS_DIR"',
  },
  {
    label: "Renew due or drifted leaves",
    command:
      'marula tls renew --dir "$TLS_DIR" --apply --env-file "$INSTALL/marula.env" --compose-file deploy/docker-compose.yml --project marula',
  },
  {
    label: "Rotate leaves and apply to running services",
    command:
      'marula tls rotate --dir "$TLS_DIR" --apply --env-file "$INSTALL/marula.env" --compose-file deploy/docker-compose.yml --project marula',
  },
  {
    label: "Stage a new root with dual trust",
    command: 'marula tls ca rotate --stage --dir "$TLS_DIR"',
  },
  {
    label: "Commit the staged root rollover",
    command: 'marula tls ca rotate --commit --dir "$TLS_DIR"',
  },
  {
    label: "Back up the CA pair (encrypted)",
    command: 'MARULA_TLS_BACKUP_PASSPHRASE=... marula tls backup --dir "$TLS_DIR" --out ca-backup.json',
  },
  {
    label: "Restore the CA pair on a new host",
    command: 'MARULA_TLS_BACKUP_PASSPHRASE=... marula tls restore --dir "$TLS_DIR" --input ca-backup.json',
  },
];

function stateMeta(state: CertificateLifecycleState): {
  label: string;
  tone: "success" | "warning" | "danger" | "neutral";
  summary: string;
} {
  switch (state) {
    case "healthy":
      return {
        label: "Healthy",
        tone: "success",
        summary: "Every transport certificate verifies and has time before expiry.",
      };
    case "warning":
      return {
        label: "Renewal due",
        tone: "warning",
        summary: "A certificate is inside the renewal window or a rollover commit is due.",
      };
    case "failure":
      return {
        label: "Action required",
        tone: "danger",
        summary: "One or more certificate checks failed. Renew, rotate, or stage a CA rollover.",
      };
    default:
      return {
        label: "Not configured",
        tone: "neutral",
        summary: "This deployment has no local certificate status directory configured.",
      };
  }
}

function leafStatus(leaf: CertificateLeafView): {
  label: string;
  tone: "success" | "warning" | "danger";
} {
  if (!leaf.present) return { label: "missing", tone: "danger" };
  if (leaf.expired) return { label: "expired", tone: "danger" };
  if (leaf.not_yet_valid) return { label: "not yet valid", tone: "danger" };
  if (leaf.drift) return { label: "SAN drift", tone: "danger" };
  if (!leaf.verifies_against_ca) return { label: "verification failed", tone: "danger" };
  if (!leaf.key_present || !leaf.key_matches_cert) return { label: "key mismatch", tone: "danger" };
  if (leaf.severity === "warning") return { label: "expiring soon", tone: "warning" };
  if (leaf.severity === "failure") return { label: "failed", tone: "danger" };
  return { label: "valid", tone: "success" };
}

function daysLabel(days: number | null): string {
  if (days === null) return "—";
  if (days < 0) return `${Math.abs(days)} ${Math.abs(days) === 1 ? "day" : "days"} ago`;
  return `${days} ${days === 1 ? "day" : "days"}`;
}

function newActionKey(action: CertificateActionKind): string {
  const random =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(36).slice(2)}`;
  return `${action}-${random}`;
}

function FactRow({
  label,
  value,
  testId,
}: {
  label: string;
  value: React.ReactNode;
  testId?: string;
}) {
  return (
    <div
      data-testid={testId}
      className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 border-b py-2 last:border-b-0"
      style={{ borderColor: "var(--m-border)" }}
    >
      <span className="text-xs" style={{ color: "var(--m-text-muted)" }}>
        {label}
      </span>
      <span className="text-xs break-all" style={{ color: "var(--m-text)" }}>
        {value}
      </span>
    </div>
  );
}

function CommandBlock({ command, testId }: { command: string; testId?: string }) {
  return (
    <pre
      data-testid={testId}
      className="text-xs font-mono overflow-x-auto p-2 rounded-sm"
      style={{
        background: "var(--m-surface)",
        border: "1px solid var(--m-border)",
        color: "var(--m-text-secondary)",
      }}
    >
      {command}
    </pre>
  );
}

const ACTION_BUTTONS: {
  action: CertificateActionKind;
  label: string;
  busyLabel: string;
}[] = [
  { action: "renew", label: "Renew leaves", busyLabel: "Renewing…" },
  { action: "rotate", label: "Rotate leaves", busyLabel: "Rotating…" },
  { action: "apply", label: "Apply to services", busyLabel: "Requesting…" },
  { action: "stage_ca_rollover", label: "Stage CA rollover", busyLabel: "Staging…" },
  { action: "commit_ca_rollover", label: "Commit CA rollover", busyLabel: "Committing…" },
  { action: "backup", label: "Back up CA", busyLabel: "Requesting…" },
  { action: "restore", label: "Restore CA", busyLabel: "Requesting…" },
];

export default function CertificatesSettingsPage() {
  const auth = useRequireAuth();
  const admin = isCertificateAdmin(auth.me);
  const [view, setView] = useState<CertificateLifecycleView | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [busyAction, setBusyAction] = useState<CertificateActionKind | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionResult, setActionResult] = useState<{
    requested: boolean;
    summary: string;
    command: string | null;
  } | null>(null);
  // Kept across a failed request so retrying the same action replays the
  // original idempotency key instead of recording a second host-action row.
  const pendingAction = useRef<{ action: CertificateActionKind; key: string } | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    const result = await fetchCertificateStatus();
    if (result.kind === "forbidden") {
      setDenied(true);
      setView(null);
      setActionError(null);
      setActionResult(null);
    } else if (result.kind === "error") {
      setError(result.message);
    } else {
      setView(result.view);
      setDenied(false);
    }
    setLoading(false);
  }, []);

  useEffect(() => {
    if (auth.status !== "authed" || !admin) return;
    void load();
  }, [auth.status, admin, load]);

  const runAction = useCallback(
    async (action: CertificateActionKind) => {
      if (view === null) return;
      setBusyAction(action);
      setActionError(null);
      setActionResult(null);
      const idempotencyKey =
        pendingAction.current?.action === action
          ? pendingAction.current.key
          : newActionKey(action);
      pendingAction.current = { action, key: idempotencyKey };
      const result = await postCertificateAction(view.org_id, action, idempotencyKey);
      if (!result.ok) {
        setActionError(result.message);
        setBusyAction(null);
        return;
      }
      pendingAction.current = null;
      setActionResult({
        requested: result.result.status === "requested",
        summary: result.result.summary,
        command: result.result.command,
      });
      setBusyAction(null);
      await load();
    },
    [view, load],
  );

  if (auth.status === "authed" && !admin) {
    return (
      <div className="grid gap-6 max-w-3xl">
        <SettingsHeader
          title="Transport TLS certificates"
          description="Certificate health and renewal for this deployment."
        />
        <NotAvailable
          what="Certificate health"
          hint="this page is limited to org owners and admins"
        />
      </div>
    );
  }

  const meta = view !== null ? stateMeta(view.state) : null;
  const actionsEnabled = view?.issuer.actions_enabled === true;

  return (
    <div className="grid gap-6 max-w-3xl">
      <SettingsHeader
        title="Transport TLS certificates"
        description="Health, expiry and renewal for this deployment's internal transport certificates. Key material never leaves the host."
      >
        <Button variant="secondary" onClick={() => void load()} disabled={loading}>
          {loading ? "Checking…" : "Refresh"}
        </Button>
      </SettingsHeader>

      {denied ? (
        <NotAvailable
          what="Certificate health"
          hint="this page is limited to org owners and admins"
        />
      ) : null}

      {error !== null ? (
        <p
          role="alert"
          data-testid="certificate-error"
          className="text-sm"
          style={{ color: "var(--m-status-danger-fg)" }}
        >
          {error}
        </p>
      ) : null}

      {view === null && !denied && error === null ? <Spinner /> : null}

      {view !== null && !denied && meta !== null ? (
        <>
          <Card className="p-4 grid gap-3" data-testid="certificate-summary">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Badge tone={meta.tone} data-testid="certificate-state-badge">
                  {meta.label}
                </Badge>
                <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                  {view.state === "healthy"
                    ? "Every check passed"
                    : view.state === "warning"
                      ? "Certificate renewal needs attention"
                      : view.state === "failure"
                        ? "Certificate checks failed"
                        : "Certificate status is not available"}
                </h2>
              </div>
              <span className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                checked <LocalTime value={view.generated_at} kind="time" />
              </span>
            </div>

            <div
              data-testid="certificate-state-summary"
              className="rounded-ctl px-3 py-2 text-xs"
              style={{
                background:
                  view.state === "failure"
                    ? "var(--m-status-danger-bg)"
                    : view.state === "warning"
                      ? "var(--m-status-warning-bg)"
                      : "var(--m-bg-subtle)",
                color:
                  view.state === "failure"
                    ? "var(--m-status-danger-fg)"
                    : view.state === "warning"
                      ? "var(--m-status-warning-fg)"
                      : "var(--m-text-secondary)",
              }}
            >
              <p>{meta.summary}</p>
              <p className="mt-1" data-testid="certificate-recommended-summary">
                Next: {view.recommended_action.summary}
              </p>
              {view.recommended_action.command !== null ? (
                <CommandBlock
                  command={view.recommended_action.command}
                  testId="certificate-recommended-command"
                />
              ) : null}
            </div>

            {view.problems.length > 0 ? (
              <ul
                data-testid="certificate-problems"
                className="list-disc pl-5 grid gap-1 text-xs"
                style={{ color: "var(--m-text-secondary)" }}
              >
                {view.problems.map((problem, index) => (
                  <li key={`${index}-${problem}`}>{problem}</li>
                ))}
              </ul>
            ) : null}

            <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs" style={{ color: "var(--m-text-muted)" }}>
              <span>
                Issuer:{" "}
                <span className="font-mono" data-testid="certificate-issuer-mode">
                  {view.issuer.mode}
                </span>
              </span>
              {view.issuer.managed_locally ? (
                <span>This deployment owns its internal CA.</span>
              ) : (
                <span>A management plane or external issuer owns key custody.</span>
              )}
            </div>
          </Card>

          {view.state !== "not_configured" ? (
            <>
              <div className="grid gap-3 sm:grid-cols-2">
                <Card className="p-4 grid gap-2" data-testid="certificate-ca">
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                      Root CA
                    </h2>
                    <Badge tone={view.ca.severity === "ok" ? "success" : view.ca.severity === "warning" ? "warning" : "danger"}>
                      {view.ca.present ? view.ca.severity : "missing"}
                    </Badge>
                  </div>
                  <FactRow
                    label="Fingerprint"
                    value={
                      <span className="font-mono text-xs">
                        {view.ca.fingerprint_sha256 ?? "—"}
                      </span>
                    }
                  />
                  <FactRow label="Subject" value={view.ca.subject ?? "—"} />
                  <FactRow
                    label="Expires"
                    value={
                      <span>
                        {view.ca.not_after !== null ? <LocalTime value={view.ca.not_after} /> : "—"}
                        {view.ca.days_remaining !== null ? ` · ${daysLabel(view.ca.days_remaining)}` : ""}
                      </span>
                    }
                  />
                  <FactRow
                    label="Key matches cert"
                    value={view.ca.key_matches_cert ? "yes" : "no"}
                  />
                  {view.ca.previous_fingerprints.length > 0 ? (
                    <FactRow
                      label="Previous roots"
                      value={
                        <span className="font-mono text-xs">
                          {view.ca.previous_fingerprints.join(", ")}
                        </span>
                      }
                    />
                  ) : null}
                  {view.ca.error !== null ? (
                    <p className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>
                      {view.ca.error}
                    </p>
                  ) : null}
                </Card>

                <Card className="p-4 grid gap-2" data-testid="certificate-bundle">
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                      Trust bundle
                    </h2>
                    <Badge tone={view.bundle.ok ? "success" : view.bundle.present ? "danger" : "neutral"}>
                      {view.bundle.ok ? "valid" : view.bundle.present ? "invalid" : "missing"}
                    </Badge>
                  </div>
                  <FactRow label="Present" value={view.bundle.present ? "yes" : "no"} />
                  <FactRow label="Carries internal CA" value={view.bundle.carries_ca ? "yes" : "no"} />
                  <FactRow
                    label="Carries previous root"
                    value={view.bundle.carries_previous_ca ? "yes" : "no"}
                  />
                  {view.bundle.error !== null ? (
                    <p className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>
                      {view.bundle.error}
                    </p>
                  ) : null}
                </Card>
              </div>

              <Card className="p-4 grid gap-3" data-testid="certificate-leaves">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                    Leaves and affected links
                  </h2>
                  <span className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                    {view.leaves.filter((leaf) => leaf.severity !== "ok").length} of{" "}
                    {view.leaves.length} need attention
                  </span>
                </div>
                <div className="overflow-x-auto">
                  <table className="w-full text-left text-xs border-collapse">
                    <caption className="sr-only">
                      Transport certificate leaves with expiry, verification and SAN drift
                    </caption>
                    <thead>
                      <tr style={{ color: "var(--m-text-muted)" }}>
                        <th className="py-2 pr-3 font-medium">Affected link</th>
                        <th className="py-2 pr-3 font-medium">Status</th>
                        <th className="py-2 pr-3 font-medium">Expires</th>
                        <th className="py-2 pr-3 font-medium">Verification</th>
                        <th className="py-2 pr-3 font-medium">SAN inventory</th>
                        <th className="py-2 font-medium">Next</th>
                      </tr>
                    </thead>
                    <tbody>
                      {view.leaves.map((leaf) => {
                        const status = leafStatus(leaf);
                        return (
                          <tr
                            key={leaf.service}
                            data-testid={`certificate-leaf-${leaf.service}`}
                            className="border-t align-top"
                            style={{ borderColor: "var(--m-border)" }}
                          >
                            <td className="py-2 pr-3">
                              <div style={{ color: "var(--m-text)" }}>{leaf.affected_link}</div>
                              <div className="text-xs font-mono" style={{ color: "var(--m-text-muted)" }}>
                                {leaf.service}
                                {leaf.apply_action !== "none" ? ` · ${leaf.apply_action}` : ""}
                              </div>
                            </td>
                            <td className="py-2 pr-3">
                              <Badge tone={status.tone}>{status.label}</Badge>
                              {leaf.error !== null ? (
                                <div className="text-xs mt-1" style={{ color: "var(--m-status-danger-fg)" }}>
                                  {leaf.error}
                                </div>
                              ) : null}
                            </td>
                            <td className="py-2 pr-3" style={{ color: "var(--m-text-secondary)" }}>
                              <div>
                                {leaf.not_after !== null ? <LocalTime value={leaf.not_after} /> : "—"}
                              </div>
                              <div className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                                {daysLabel(leaf.days_remaining)}
                              </div>
                            </td>
                            <td className="py-2 pr-3" style={{ color: "var(--m-text-secondary)" }}>
                              <div>{leaf.verifies_against_ca ? "verifies" : "not verified"}</div>
                              <div className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                                key {leaf.key_matches_cert ? "matches" : "missing or mismatched"}
                              </div>
                            </td>
                            <td className="py-2 pr-3" style={{ color: "var(--m-text-secondary)" }}>
                              {leaf.drift ? (
                                <div className="grid gap-1">
                                  {leaf.missing_dns_names.length > 0 ? (
                                    <span>missing: {leaf.missing_dns_names.join(", ")}</span>
                                  ) : null}
                                  {leaf.extra_dns_names.length > 0 ? (
                                    <span>extra: {leaf.extra_dns_names.join(", ")}</span>
                                  ) : null}
                                </div>
                              ) : (
                                <div className="flex flex-wrap gap-1">
                                  {leaf.dns_names.map((name) => (
                                    <span
                                      key={name}
                                      className="text-xs font-mono"
                                      style={{ color: "var(--m-text-muted)" }}
                                    >
                                      {name}
                                    </span>
                                  ))}
                                </div>
                              )}
                            </td>
                            <td className="py-2" style={{ color: "var(--m-text-secondary)" }}>
                              {leaf.recommended_action === "none" ? "—" : leaf.recommended_action}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              </Card>

              <div className="grid gap-3 sm:grid-cols-2">
                <Card className="p-4 grid gap-2" data-testid="certificate-rollover">
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                      CA rollover
                    </h2>
                    <Badge tone={view.rollover.state === "staged" ? "warning" : view.rollover.state === "committed" ? "success" : "neutral"}>
                      {view.rollover.state}
                    </Badge>
                  </div>
                  <FactRow label="Old root" value={<span className="font-mono text-xs">{view.rollover.old_fingerprint ?? "—"}</span>} />
                  <FactRow label="New root" value={<span className="font-mono text-xs">{view.rollover.new_fingerprint ?? "—"}</span>} />
                  <FactRow
                    label="Staged"
                    value={view.rollover.staged_at !== null ? <LocalTime value={view.rollover.staged_at} /> : "—"}
                  />
                  <FactRow
                    label="Commit after"
                    value={
                      <span>
                        {view.rollover.commit_after !== null ? <LocalTime value={view.rollover.commit_after} /> : "—"}
                        {view.rollover.due ? " · due" : ""}
                      </span>
                    }
                  />
                </Card>

                <Card className="p-4 grid gap-2" data-testid="certificate-apply">
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                      Last renewal and apply
                    </h2>
                    <Badge
                      tone={
                        view.last_apply.pending_apply
                          ? "warning"
                          : view.last_apply.services_applied_generation === null
                            ? "neutral"
                            : "success"
                      }
                    >
                      {view.last_apply.pending_apply
                        ? "apply pending"
                        : view.last_apply.services_applied_generation === null
                          ? "not recorded"
                          : "applied"}
                    </Badge>
                  </div>
                  <FactRow
                    label="Active generation"
                    value={<span className="font-mono text-xs">{view.last_apply.active_generation ?? "—"}</span>}
                  />
                  <FactRow
                    label="Services applied"
                    value={<span className="font-mono text-xs">{view.last_apply.services_applied_generation ?? "—"}</span>}
                  />
                  <FactRow
                    label="Last renewal"
                    value={
                      view.last_renewal !== null ? (
                        <span>
                          <LocalTime value={view.last_renewal.last_run} />
                          {` · ${view.last_renewal.result}`}
                          {view.last_renewal.renewed ? " · renewed" : ""}
                        </span>
                      ) : (
                        "—"
                      )
                    }
                  />
                  <FactRow
                    label="Renewal schedule"
                    value={view.schedule !== null ? view.schedule.schedule : "not recorded"}
                  />
                  {view.last_renewal !== null ? (
                    <p className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                      {view.last_renewal.summary}
                    </p>
                  ) : null}
                </Card>
              </div>
            </>
          ) : (
            <Card className="p-4 grid gap-2" data-testid="certificate-not-configured">
              <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                No local certificate status directory
              </h2>
              <p className="text-xs" style={{ color: "var(--m-text-secondary)" }}>
                {view.recommended_action.summary}
              </p>
            </Card>
          )}

          {/* --- lifecycle actions ------------------------------------------ */}
          <Card className="p-4 grid gap-3" data-testid="certificate-actions">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                Host lifecycle requests
              </h2>
              <a
                className="text-xs underline underline-offset-2"
                style={{ color: "var(--m-accent-text)" }}
                href={view.docs_url}
                target="_blank"
                rel="noreferrer"
                data-testid="certificate-docs-link"
              >
                Open the TLS lifecycle guide ↗
              </a>
            </div>
            <p
              className="text-xs"
              data-testid="certificate-actions-request-note"
              style={{ color: "var(--m-text-secondary)" }}
            >
              Each action records an audited host-action request and returns a guided command.
              Run that command on the host to change certificates; this API reads only the
              redacted status snapshot and never reads keys or edits the TLS directory.
            </p>

            {!actionsEnabled ? (
              <p
                role="status"
                data-testid="certificate-actions-refused"
                className="text-xs rounded-ctl px-3 py-2"
                style={{
                  background: "var(--m-bg-subtle)",
                  color: "var(--m-text-secondary)",
                }}
              >
                {view.issuer.refusal_reason ??
                  "Local lifecycle actions are not enabled for this deployment."}
              </p>
            ) : null}

            <div className="flex flex-wrap gap-2">
              {ACTION_BUTTONS.map(({ action, label, busyLabel }) => (
                <Button
                  key={action}
                  variant="secondary"
                  data-testid={`certificate-action-${action}`}
                  disabled={!actionsEnabled || busyAction !== null}
                  onClick={() => void runAction(action)}
                >
                  {busyAction === action ? busyLabel : label}
                </Button>
              ))}
            </div>

            {actionError !== null ? (
              <p
                role="alert"
                data-testid="certificate-action-error"
                className="text-xs"
                style={{ color: "var(--m-status-danger-fg)" }}
              >
                {actionError}
              </p>
            ) : null}

            {actionResult !== null ? (
              <div
                role="status"
                data-testid="certificate-action-result"
                className="text-xs rounded-ctl px-3 py-2 grid gap-1"
                style={{
                  background: actionResult.requested
                    ? "var(--m-status-warning-bg)"
                    : "var(--m-status-success-bg)",
                  color: actionResult.requested
                    ? "var(--m-status-warning-fg)"
                    : "var(--m-status-success-fg)",
                }}
              >
                <span>{actionResult.summary}</span>
                {actionResult.command !== null ? (
                  <CommandBlock command={actionResult.command} />
                ) : null}
              </div>
            ) : null}
          </Card>

          <Card className="p-4 grid gap-3" data-testid="certificate-guided-commands">
            <div>
              <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
                Guided commands
              </h2>
              <p className="text-xs mt-1" style={{ color: "var(--m-text-secondary)" }}>
                Run these on the host from the unpacked release directory when the API cannot run
                the operation directly (apply, backup, restore) or as a fallback.
              </p>
            </div>
            <div className="grid gap-2">
              {GUIDED_COMMANDS.map((entry) => (
                <div key={entry.label} className="grid gap-1">
                  <span className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                    {entry.label}
                  </span>
                  <CommandBlock command={entry.command} />
                </div>
              ))}
            </div>
          </Card>
        </>
      ) : null}
    </div>
  );
}
