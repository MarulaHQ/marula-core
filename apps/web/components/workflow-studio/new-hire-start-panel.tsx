// Client boundary: the start dialog owns interactive form state, a one-time
// clipboard link and a workflow-documents fetch; the Team page is already
// client-rendered for the invite flow and directory.
"use client";

import { Button, Dialog, DialogActions, DialogContent, DialogTrigger, Input, Label, Textarea } from "@marula-core/ui";
import { useEffect, useMemo, useState } from "react";
import { useAuth } from "../../lib/api";
import { BUILTIN_ROLES } from "../../lib/settings/roles";
import { LocalTime } from "../local-time";
import {
  CanvasApiError,
  listWorkflowDocuments,
  runWorkflowDocument,
  type WorkflowDocumentView,
} from "../../lib/workflow-canvas/api";

interface MemberOption {
  id: string;
  display_name: string;
  email: string;
  is_active?: boolean;
}

interface TemplateInput {
  key: string;
  label?: string;
  type: string;
  required?: boolean;
  description?: string;
  options?: string[];
  default?: unknown;
}

const REQUIRED_KEYS = new Set(["employee_name", "employee_email", "role"]);

function templateInputs(workflow: WorkflowDocumentView | null): TemplateInput[] {
  const raw = workflow?.definition?.inputs;
  if (!Array.isArray(raw)) return [];
  return raw
    .filter((entry): entry is Record<string, unknown> => typeof entry === "object" && entry !== null)
    .map((entry) => ({
      key: String(entry.key ?? ""),
      label: typeof entry.label === "string" ? entry.label : undefined,
      type: String(entry.type ?? "text"),
      required: entry.required === true,
      description: typeof entry.description === "string" ? entry.description : undefined,
      options: Array.isArray(entry.options)
        ? entry.options.filter((option): option is string => typeof option === "string")
        : undefined,
      default: entry.default,
    }))
    .filter((entry) => entry.key !== "");
}

/**
 * Start the seeded New-hire onboarding workflow from Settings -> Team.
 *
 * The workflow creates the invited user from its own start inputs, so there is
 * no user record to open first. This surface only appears once an enabled
 * `new-hire-onboarding` workflow exists (the seeded default starts paused until
 * setup is confirmed), and it never sets a password: the server creates the
 * user inactive and queues the normal invitation.
 */
export function NewHireStartPanel({
  members,
  onStarted,
}: {
  members: MemberOption[];
  onStarted?: (result: { userId: string | null; email: string }) => void;
}) {
  const auth = useAuth();
  const canRun = auth.me?.permissions.includes("admin:edit") ?? false;
  const [workflow, setWorkflow] = useState<WorkflowDocumentView | null>(null);
  const [open, setOpen] = useState(false);
  const [values, setValues] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<{
    email: string;
    setupToken: string | null;
    expiresAt: string | null;
  } | null>(null);

  useEffect(() => {
    let cancelled = false;
    listWorkflowDocuments()
      .then((documents) => {
        if (cancelled) return;
        const found =
          documents.find(
            (doc) =>
              doc.template_key === "new-hire-onboarding" &&
              doc.enabled &&
              !doc.archived_at,
          ) ?? null;
        setWorkflow(found);
      })
      .catch(() => {
        if (!cancelled) setWorkflow(null);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const inputs = useMemo(() => templateInputs(workflow), [workflow]);
  if (workflow === null || !canRun) return null;

  const reset = () => {
    setValues({});
    setError(null);
    setResult(null);
  };

  const submit = async () => {
    setError(null);
    const built: Record<string, unknown> = {};
    for (const input of inputs) {
      const raw = (
        values[input.key] ?? (input.key === "role" ? "technician" : "")
      ).trim();
      const label = input.label ?? input.key;
      if (raw === "") {
        if (REQUIRED_KEYS.has(input.key) || input.required) {
          setError(`${label} is required.`);
          return;
        }
        continue;
      }
      if (input.key === "role") built[input.key] = raw.toLowerCase();
      else built[input.key] = raw;
    }
    setBusy(true);
    try {
      const idempotencyKey =
        typeof crypto !== "undefined" && "randomUUID" in crypto
          ? crypto.randomUUID()
          : `new-hire-${Date.now()}-${Math.random().toString(16).slice(2)}`;
      const response = await runWorkflowDocument(workflow.id, {
        subject_kind: "user",
        inputs: built,
        idempotency_key: idempotencyKey,
      });
      const email = String(built.employee_email ?? "");
      setResult({
        email,
        setupToken: response.invite?.setup_token ?? null,
        expiresAt: response.invite?.expires_at ?? null,
      });
      onStarted?.({ userId: response.subject_id ?? null, email });
    } catch (e) {
      if (e instanceof CanvasApiError && e.reason === "user_email_taken") {
        setError("A user with this email already exists in this org.");
      } else if (e instanceof CanvasApiError && e.reason === "invalid_org_role") {
        setError(e.message);
      } else {
        setError(e instanceof Error ? e.message : "Could not start onboarding.");
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) reset();
      }}
    >
      <DialogTrigger asChild>
        <Button variant="secondary" data-testid="new-hire-start-trigger">
          Start onboarding
        </Button>
      </DialogTrigger>
      <DialogContent
        title={result ? "Onboarding started" : "Start new-hire onboarding"}
        description={
          result
            ? "The new hire was created inactive through the normal invitation path. The run now tracks the onboarding checklist."
            : "Invite the new hire inactive with the validated role(s), then track identity-provider access, licences, equipment and training with evidence."
        }
      >
        {result ? (
          <div
            className="grid max-h-[70vh] gap-3 overflow-y-auto p-1"
            data-testid="new-hire-start-success"
          >
            <p className="text-sm">
              Started onboarding for <strong>{result.email}</strong>. The invitation email was queued
              and the run is visible from the user row in Team and in Workflows.
            </p>
            {result.setupToken ? (
              <div className="grid gap-1">
                <Label htmlFor="new-hire-invite-link">Accept-invite link (shown once)</Label>
                <Input
                  id="new-hire-invite-link"
                  readOnly
                  value={`${typeof window !== "undefined" ? window.location.origin : ""}/accept-invite?token=${result.setupToken}`}
                  onFocus={(e) => e.currentTarget.select()}
                />
                {result.expiresAt ? (
                  <span className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                    Expires <LocalTime value={result.expiresAt} kind="datetime" />. Deliver it
                    out-of-band if email transport is not configured.
                  </span>
                ) : null}
              </div>
            ) : null}
            <DialogActions>
              <Button
                variant="secondary"
                onClick={() => {
                  if (result.setupToken) {
                    void navigator.clipboard.writeText(
                      `${window.location.origin}/accept-invite?token=${result.setupToken}`,
                    );
                  }
                }}
              >
                Copy link
              </Button>
              <Button onClick={() => setOpen(false)}>Done</Button>
            </DialogActions>
          </div>
        ) : (
          <div className="grid max-h-[70vh] gap-3 overflow-y-auto p-1">
            {inputs.map((input) => {
              const id = `new-hire-input-${input.key}`;
              const value = values[input.key] ?? "";
              const setValue = (next: string) =>
                setValues((current) => ({ ...current, [input.key]: next }));
              const required = REQUIRED_KEYS.has(input.key) || input.required === true;
              return (
                <div key={input.key} className="grid gap-1">
                  <Label htmlFor={id}>
                    {input.label ?? input.key}
                    {required ? " *" : " (optional)"}
                  </Label>
                  {input.description ? (
                    <span className="text-xs" style={{ color: "var(--m-text-muted)" }}>
                      {input.description}
                    </span>
                  ) : null}
                  {input.key === "role" ? (
                    <select
                      id={id}
                      value={values[input.key] ?? "technician"}
                      onChange={(e) => setValue(e.target.value)}
                      className="h-9 rounded-[var(--m-radius-control)] border px-2 text-sm"
                      style={{
                        borderColor: "var(--m-input)",
                        background: "var(--m-surface)",
                        color: "var(--m-text)",
                      }}
                    >
                      {BUILTIN_ROLES.map((role) => (
                        <option key={role} value={role}>
                          {role}
                        </option>
                      ))}
                    </select>
                  ) : input.key === "manager_user_id" ? (
                    <select
                      id={id}
                      value={value}
                      onChange={(e) => setValue(e.target.value)}
                      className="h-9 rounded-[var(--m-radius-control)] border px-2 text-sm"
                      style={{
                        borderColor: "var(--m-input)",
                        background: "var(--m-surface)",
                        color: "var(--m-text)",
                      }}
                    >
                      <option value="">Use the run starter</option>
                      {members
                        .filter((member) => member.is_active !== false)
                        .map((member) => (
                          <option key={member.id} value={member.id}>
                            {member.display_name} ({member.email})
                          </option>
                        ))}
                    </select>
                  ) : input.type === "long_text" ? (
                    <Textarea
                      id={id}
                      rows={3}
                      value={value}
                      onChange={(e) => setValue(e.target.value)}
                    />
                  ) : (
                    <Input
                      id={id}
                      type={input.type === "date" ? "date" : "text"}
                      value={value}
                      onChange={(e) => setValue(e.target.value)}
                    />
                  )}
                </div>
              );
            })}
            {error ? (
              <p role="alert" className="text-sm" style={{ color: "var(--m-status-danger-fg)" }}>
                {error}
              </p>
            ) : null}
            <DialogActions>
              <Button variant="ghost" onClick={() => setOpen(false)} disabled={busy}>
                Cancel
              </Button>
              <Button
                variant="primary"
                data-testid="new-hire-start-submit"
                disabled={busy}
                onClick={() => void submit()}
              >
                {busy ? "Starting…" : "Start onboarding"}
              </Button>
            </DialogActions>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}
