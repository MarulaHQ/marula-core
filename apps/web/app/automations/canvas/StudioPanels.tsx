"use client";

import { Button, Spinner } from "@marula-core/ui";
import Link from "next/link";
import { useEffect, useMemo, useState } from "react";
import {
  authorWorkflowDraft,
  type AuthorDraft,
  type AuthorOutcome,
} from "../ai-client";
import {
  parseDocument,
  validateDocument,
  type DocumentIssue,
  type WorkflowDocumentDoc,
  type WorkflowNodeDoc,
} from "../../../lib/workflow-canvas/document";
import {
  getTemplateUpdatePreview,
  type RegistryNodeView,
  type TemplateUpdatePreview,
  type WorkflowDocumentView,
} from "../../../lib/workflow-canvas/api";
import { validateAgainstSchema, type JsonSchema } from "../../../lib/workflow-canvas/schema";

// --- Advanced code / "If this and that" editor -----------------------------

const CONDITION_NODES = new Set([
  "field.equals",
  "field.notEquals",
  "field.contains",
  "field.isEmpty",
  "number.gt",
  "number.gte",
  "number.lt",
  "number.lte",
  "number.between",
  "list.contains",
]);

export function AdvancedView({
  doc,
  issues,
  onApply,
  registry,
}: {
  doc: WorkflowDocumentDoc;
  issues: DocumentIssue[];
  onApply: (doc: WorkflowDocumentDoc) => void;
  registry?: Map<string, RegistryNodeView>;
}) {
  const [text, setText] = useState(() => JSON.stringify(doc, null, 2));
  const [parseError, setParseError] = useState<string | null>(null);
  const serialized = useMemo(() => JSON.stringify(doc, null, 2), [doc]);
  useEffect(() => {
    setText(serialized);
    setParseError(null);
  }, [serialized]);

  const parsed = useMemo(() => {
    try {
      const value = JSON.parse(text) as unknown;
      const doc = parseDocument(value);
      if (!doc) {
        return {
          doc: null,
          error: "The JSON must be a workflow document with version, nodes and edges.",
        };
      }
      return { doc, error: null as string | null };
    } catch (e) {
      return { doc: null, error: e instanceof Error ? e.message : "Invalid JSON" };
    }
  }, [text]);
  const localIssues = useMemo(() => {
    if (!parsed.doc) return [];
    const base = validateDocument(parsed.doc, {
      knownNodeTypes: registry ? new Set(registry.keys()) : undefined,
    });
    if (registry) {
      for (const node of parsed.doc.nodes) {
        const reg = registry.get(node.node_type);
        if (!reg) continue;
        const violations = validateAgainstSchema(reg.input_schema as JsonSchema, node.params);
        for (const v of violations) {
          base.push({
            nodeId: node.id,
            message: `${node.id}: ${v.path || "params"} ${v.message}`,
            severity: "error",
          });
        }
      }
    }
    return base;
  }, [parsed.doc, registry]);

  // The structured controls edit the document currently in the textarea.
  // They are disabled while the text is invalid so a control cannot rewrite
  // the user's broken text from a stale prop.
  const editableDoc = parsed.doc ?? doc;
  const structuredEnabled = parsed.doc !== null;
  const conditions = editableDoc.nodes.filter((n) => CONDITION_NODES.has(n.node_type));
  const branches = editableDoc.nodes.filter((n) => n.node_type === "flow.branch");

  const updateNodeParam = (nodeId: string, key: string, value: unknown) => {
    if (!parsed.doc) return;
    const next: WorkflowDocumentDoc = {
      ...parsed.doc,
      nodes: parsed.doc.nodes.map((n) =>
        n.id === nodeId ? { ...n, params: { ...n.params, [key]: value } } : n,
      ),
    };
    setText(JSON.stringify(next, null, 2));
  };

  const updateBranchLabels = (nodeId: string, key: "trueLabel" | "falseLabel", nextLabel: string) => {
    if (!parsed.doc) return;
    const current = parsed.doc.nodes.find((n) => n.id === nodeId);
    if (!current) return;
    const previous =
      typeof current.params[key] === "string" && current.params[key] !== ""
        ? String(current.params[key])
        : key === "trueLabel"
          ? "true"
          : "false";
    const next: WorkflowDocumentDoc = {
      ...parsed.doc,
      nodes: parsed.doc.nodes.map((n) =>
        n.id === nodeId ? { ...n, params: { ...n.params, [key]: nextLabel } } : n,
      ),
      edges: parsed.doc.edges.map((edge) =>
        edge.from === nodeId && edge.label === previous ? { ...edge, label: nextLabel } : edge,
      ),
    };
    setText(JSON.stringify(next, null, 2));
  };

  return (
    <div className="wf-advanced" style={{ padding: "20px", overflow: "auto", flex: 1 }}>
      <div style={{ maxWidth: 1100, margin: "0 auto", display: "grid", gap: 16 }}>
        <div>
          <h2 style={{ margin: 0, fontSize: 18 }}>Advanced: code and if-this-and-that editor</h2>
          <p className="wf-hint" style={{ marginTop: 4 }}>
            This edits the same WorkflowDocument as the canvas. Save still validates through the
            engine. Use the canvas for drag-and-drop authoring.
          </p>
        </div>

        {conditions.length > 0 ? (
          <section
            aria-label="If this and that logic"
            style={{
              border: "1px solid var(--m-border)",
              borderRadius: 12,
              padding: 14,
              background: "var(--m-surface)",
            }}
          >
            <h3 style={{ margin: "0 0 8px", fontSize: 14 }}>If this and that</h3>
            <div style={{ display: "grid", gap: 8 }}>
              {conditions.map((node) => (
                <div
                  key={node.id}
                  style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}
                >
                  <strong style={{ fontSize: 12 }}>{node.id}</strong>
                  <span className="wf-hint">{node.node_type}</span>
                  {node.node_type.startsWith("field.") ? (
                    <>
                      <label style={{ fontSize: 12 }}>
                        Field
                        <input
                          className="wf-fi"
                          style={{ marginLeft: 4, width: 180 }}
                          value={String(node.params.field ?? "")}
                          disabled={!structuredEnabled}
                          data-testid={`advanced-condition-field-${node.id}`}
                          onChange={(e) => updateNodeParam(node.id, "field", e.target.value)}
                        />
                      </label>
                      {!node.node_type.endsWith("isEmpty") ? (
                        <label style={{ fontSize: 12 }}>
                          Value
                          <input
                            className="wf-fi"
                            style={{ marginLeft: 4, width: 160 }}
                            value={String(node.params.value ?? node.params.needle ?? "")}
                            disabled={!structuredEnabled}
                            data-testid={`advanced-condition-value-${node.id}`}
                            onChange={(e) =>
                              updateNodeParam(
                                node.id,
                                node.params.needle !== undefined ? "needle" : "value",
                                e.target.value,
                              )
                            }
                          />
                        </label>
                      ) : null}
                    </>
                  ) : (
                    <span className="wf-hint">Edit this condition in the JSON below.</span>
                  )}
                </div>
              ))}
            </div>
          </section>
        ) : (
          <p className="wf-hint">
            No conditions yet. Add an “If this, then that” block on the canvas and its condition
            appears here.
          </p>
        )}

        {branches.length > 0 ? (
          <section
            aria-label="Branches"
            style={{
              border: "1px solid var(--m-border)",
              borderRadius: 12,
              padding: 14,
              background: "var(--m-surface)",
            }}
          >
            <h3 style={{ margin: "0 0 8px", fontSize: 14 }}>Branches</h3>
            <div style={{ display: "grid", gap: 8 }}>
              {branches.map((node) => (
                <div
                  key={node.id}
                  data-testid={`advanced-branch-${node.id}`}
                  style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}
                >
                  <strong style={{ fontSize: 12 }}>{node.id}</strong>
                  <label style={{ fontSize: 12 }}>
                    When
                    <select
                      className="wf-fi"
                      style={{ marginLeft: 4 }}
                      value={String(node.params.condition ?? "")}
                      disabled={!structuredEnabled}
                      onChange={(e) => updateNodeParam(node.id, "condition", e.target.value)}
                    >
                      <option value="">Choose a condition…</option>
                      {conditions.map((c) => (
                        <option key={c.id} value={c.id}>
                          {c.id} ({c.node_type})
                        </option>
                      ))}
                      {node.params.condition &&
                      !conditions.some((c) => c.id === node.params.condition) ? (
                        <option value={String(node.params.condition)}>
                          {String(node.params.condition)}
                        </option>
                      ) : null}
                    </select>
                  </label>
                  <label style={{ fontSize: 12 }}>
                    True path
                    <input
                      className="wf-fi"
                      style={{ marginLeft: 4, width: 120 }}
                      value={String(node.params.trueLabel ?? "true")}
                      disabled={!structuredEnabled}
                      onChange={(e) => updateBranchLabels(node.id, "trueLabel", e.target.value)}
                    />
                  </label>
                  <label style={{ fontSize: 12 }}>
                    False path
                    <input
                      className="wf-fi"
                      style={{ marginLeft: 4, width: 120 }}
                      value={String(node.params.falseLabel ?? "false")}
                      disabled={!structuredEnabled}
                      onChange={(e) => updateBranchLabels(node.id, "falseLabel", e.target.value)}
                    />
                  </label>
                </div>
              ))}
            </div>
          </section>
        ) : null}

        <textarea
          aria-label="Workflow document JSON"
          data-testid="workflow-advanced-json"
          className="wf-fi wf-fi-area wf-fi-mono"
          style={{ minHeight: 420, fontFamily: "var(--m-font-mono)", fontSize: 12 }}
          value={text}
          onChange={(e) => {
            setText(e.target.value);
            setParseError(null);
          }}
        />
        {parsed.error ? (
          <div role="alert" style={{ color: "var(--m-danger)", fontSize: 13 }}>
            JSON: {parsed.error}
          </div>
        ) : null}
        {parseError ? (
          <div role="alert" style={{ color: "var(--m-danger)", fontSize: 13 }}>
            {parseError}
          </div>
        ) : null}
        {localIssues.length > 0 ? (
          <ul className="wf-hint wf-issues" aria-label="Document problems">
            {localIssues.map((issue, i) => (
              <li key={i}>{issue.message}</li>
            ))}
          </ul>
        ) : null}
        {issues.length > 0 ? (
          <ul className="wf-hint wf-issues" aria-label="Validation problems">
            {issues.map((issue, i) => (
              <li key={`p-${i}`}>{issue.message}</li>
            ))}
          </ul>
        ) : null}
        <div>
          <Button
            variant="primary"
            size="sm"
            data-testid="workflow-advanced-apply"
            disabled={!parsed.doc}
            onClick={() => {
              if (!parsed.doc) {
                setParseError("Fix the JSON before applying.");
                return;
              }
              setParseError(null);
              onApply(parsed.doc);
            }}
          >
            Apply to canvas
          </Button>
        </div>
      </div>
    </div>
  );
}

// --- Build with AI panel (primary creation path) ----------------------------

const EXAMPLE_PROMPTS = [
  "When a new P1 ticket arrives, add an internal note and ask a team member to acknowledge it.",
  "Every new client ticket should send a templated email to the requester and create a follow-up task.",
  "When a ticket is created, ask the AI triage surface for urgency, then ask a person to review it.",
];

export function BuildWithAiPanel({
  open,
  onClose,
  currentDoc,
  subjectKind,
  triggerEvent,
  onAccept,
}: {
  open: boolean;
  onClose: () => void;
  currentDoc: WorkflowDocumentDoc | null;
  subjectKind: string;
  triggerEvent: string;
  onAccept: (draft: AuthorDraft) => void;
}) {
  const [prompt, setPrompt] = useState("");
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<AuthorOutcome | null>(null);
  const [refine, setRefine] = useState(false);

  if (!open) return null;

  const submit = async () => {
    if (!prompt.trim()) return;
    setBusy(true);
    setOutcome(null);
    try {
      const result = await authorWorkflowDraft(prompt.trim(), {
        document: refine && currentDoc ? (currentDoc as unknown as Record<string, unknown>) : null,
        subject_kind: subjectKind,
        trigger_event: triggerEvent,
      });
      setOutcome(result);
    } catch (e) {
      setOutcome({
        ok: false,
        refusal: "transport",
        message: e instanceof Error ? e.message : "Could not reach the AI authoring service.",
      });
    } finally {
      setBusy(false);
    }
  };

  const draft = outcome?.ok ? outcome.result : null;

  return (
    <section
      aria-label="Build a workflow with AI"
      data-testid="workflow-ai-panel"
      style={{
        position: "absolute",
        zIndex: 20,
        top: 12,
        left: 12,
        right: 12,
        maxWidth: 760,
        margin: "0 auto",
        background: "var(--m-surface)",
        border: "1px solid var(--m-border)",
        borderRadius: 14,
        boxShadow: "var(--m-shadow)",
        padding: 16,
        maxHeight: "calc(100% - 24px)",
        overflow: "auto",
      }}
    >
      <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
        <div>
          <h2 style={{ margin: 0, fontSize: 17 }}>Build with AI</h2>
          <p className="wf-hint" style={{ margin: "2px 0 0" }}>
            Describe the workflow in plain language. AI returns a reviewable draft; nothing is
            saved or enabled automatically.
          </p>
        </div>
        <span style={{ flex: 1 }} />
        <Button variant="ghost" size="sm" onClick={onClose}>
          Close
        </Button>
      </div>

      <div style={{ marginTop: 12, display: "grid", gap: 8 }}>
        <textarea
          aria-label="Describe the workflow"
          data-testid="workflow-ai-prompt"
          className="wf-fi wf-fi-area"
          style={{ minHeight: 90 }}
          placeholder="When a new ticket arrives, notify the team and ask someone to review it…"
          value={prompt}
          onChange={(e) => setPrompt(e.target.value)}
        />
        <label className="wf-check">
          <input
            type="checkbox"
            checked={refine}
            onChange={(e) => setRefine(e.target.checked)}
          />
          <span className="wf-hint">Refine the workflow currently on the canvas</span>
        </label>
        <div aria-label="Example prompts" style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
          {EXAMPLE_PROMPTS.map((example) => (
            <button
              key={example}
              type="button"
              className="wf-lib-it"
              style={{ padding: "6px 8px", cursor: "pointer" }}
              onClick={() => setPrompt(example)}
            >
              <span className="wf-hint">{example}</span>
            </button>
          ))}
        </div>
        <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <Button
            variant="primary"
            size="sm"
            data-testid="workflow-ai-generate"
            onClick={submit}
            disabled={busy || !prompt.trim()}
          >
            {busy ? "Building draft…" : "Generate draft"}
          </Button>
          {busy ? <Spinner /> : null}
        </div>
      </div>

      {outcome && !outcome.ok ? (
        <div
          role="alert"
          style={{
            marginTop: 12,
            padding: 12,
            borderRadius: 10,
            border: "1px solid var(--m-border)",
            background: "var(--m-surface-2)",
          }}
        >
          <strong style={{ fontSize: 13 }}>AI could not build this draft</strong>
          <p className="wf-hint" style={{ margin: "4px 0 8px" }}>
            {outcome.message}
          </p>
          <Link href="/settings/ai" style={{ fontSize: 13, color: "var(--m-primary)" }}>
            Open Settings → AI
          </Link>
        </div>
      ) : null}

      {draft ? (
        <div style={{ marginTop: 12, display: "grid", gap: 10 }}>
          <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
            <strong style={{ fontSize: 14 }}>{draft.name ?? "Untitled draft"}</strong>
            <span className="wf-hint">{draft.trigger_event ?? triggerEvent}</span>
            <span className="wf-hint">· {draft.valid ? "checks out" : "needs fixes"}</span>
          </div>
          {draft.explanation ? (
            <p className="wf-hint" style={{ margin: 0 }}>
              {draft.explanation}
            </p>
          ) : null}
          {draft.assumptions && draft.assumptions.length > 0 ? (
            <div>
              <strong style={{ fontSize: 12 }}>Assumptions</strong>
              <ul className="wf-hint" style={{ margin: "4px 0 0 18px" }}>
                {draft.assumptions.map((a, i) => (
                  <li key={i}>{a}</li>
                ))}
              </ul>
            </div>
          ) : null}
          {draft.clarification_questions && draft.clarification_questions.length > 0 ? (
            <div role="status">
              <strong style={{ fontSize: 12 }}>Questions to clarify</strong>
              <ul className="wf-hint" style={{ margin: "4px 0 0 18px" }}>
                {draft.clarification_questions.map((q, i) => (
                  <li key={i}>{q}</li>
                ))}
              </ul>
            </div>
          ) : null}
          {draft.people_channels && draft.people_channels.length > 0 ? (
            <p className="wf-hint" style={{ margin: 0 }}>
              People/channels: {draft.people_channels.join(", ")}
            </p>
          ) : null}
          {draft.setup_requirements && draft.setup_requirements.length > 0 ? (
            <ul className="wf-hint" style={{ margin: "0 0 0 18px" }}>
              {draft.setup_requirements.map((s, i) => (
                <li key={i}>
                  {s.capability}: {s.available ? "ready" : "needs setup"}
                </li>
              ))}
            </ul>
          ) : null}
          {draft.issues.length > 0 ? (
            <ul className="wf-hint wf-issues" aria-label="Draft validation issues">
              {draft.issues.map((issue, i) => (
                <li key={i}>{issue.message}</li>
              ))}
            </ul>
          ) : null}
          {draft.diff.length > 0 ? (
            <details>
              <summary className="wf-hint" style={{ cursor: "pointer" }}>
                Review changes ({draft.diff.length})
              </summary>
              <ul className="wf-hint">
                {draft.diff.map((d, i) => (
                  <li key={i}>
                    {d.op} {d.path}
                  </li>
                ))}
              </ul>
            </details>
          ) : null}
          <div style={{ display: "flex", gap: 8 }}>
            <Button
              variant="primary"
              size="sm"
              data-testid="workflow-ai-accept"
              disabled={!draft.draft || !draft.valid}
              onClick={() => onAccept(draft)}
            >
              Use draft on canvas
            </Button>
            <Button variant="ghost" size="sm" onClick={() => setOutcome(null)}>
              Discard
            </Button>
          </div>
          {draft.skill_version ? (
            <span className="wf-hint">Authoring skill v{draft.skill_version}</span>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}

// --- Template update preview panel ------------------------------------------

export function TemplateUpdatePanel({
  workflowId,
  onApplied,
  onDismissed,
  onClose,
}: {
  workflowId: string;
  onApplied: (saved: WorkflowDocumentView) => void;
  onDismissed: () => void;
  onClose: () => void;
}) {
  const [preview, setPreview] = useState<TemplateUpdatePreview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(true);

  useEffect(() => {
    let cancelled = false;
    setBusy(true);
    setPreview(null);
    setError(null);
    getTemplateUpdatePreview(workflowId)
      .then((p) => {
        if (!cancelled) setPreview(p);
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof Error ? e.message : "Could not load the update.");
      })
      .finally(() => {
        if (!cancelled) setBusy(false);
      });
    return () => {
      cancelled = true;
    };
  }, [workflowId]);

  const apply = async (mode: "apply" | "reset") => {
    setBusy(true);
    setError(null);
    try {
      const api = await import("../../../lib/workflow-canvas/api");
      const saved = await api.applyTemplateUpdate(workflowId, mode);
      onApplied(saved);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not apply the update.");
    } finally {
      setBusy(false);
    }
  };

  const dismiss = async () => {
    setBusy(true);
    try {
      const api = await import("../../../lib/workflow-canvas/api");
      await api.dismissTemplateUpdate(workflowId, preview?.latest_version);
      onDismissed();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not dismiss the update.");
    } finally {
      setBusy(false);
    }
  };

  return (
    <aside
      aria-label="Template update"
      data-testid="workflow-update-panel"
      style={{
        position: "absolute",
        right: 16,
        top: 16,
        zIndex: 15,
        width: 360,
        background: "var(--m-surface)",
        border: "1px solid var(--m-border)",
        borderRadius: 12,
        boxShadow: "var(--m-shadow)",
        padding: 14,
      }}
    >
      <div style={{ display: "flex", alignItems: "center" }}>
        <strong style={{ fontSize: 14 }}>Template update</strong>
        <span style={{ flex: 1 }} />
        <Button variant="ghost" size="sm" onClick={onClose}>
          Close
        </Button>
      </div>
      {busy && !preview ? <Spinner /> : null}
      {error ? <p style={{ color: "var(--m-danger)", fontSize: 13 }}>{error}</p> : null}
      {preview ? (
        <div style={{ display: "grid", gap: 8, marginTop: 8 }}>
          <p className="wf-hint" style={{ margin: 0 }}>
            Installed v{preview.installed_version} · latest v{preview.latest_version}
            {preview.customized ? " · this copy has local edits" : " · unmodified copy"}
          </p>
          {preview.diff.length === 0 ? (
            <p className="wf-hint">No structural differences.</p>
          ) : (
            <ul className="wf-hint" style={{ margin: 0, maxHeight: 160, overflow: "auto" }}>
              {preview.diff.map((d, i) => (
                <li key={i}>
                  {d.op} {d.path}
                </li>
              ))}
            </ul>
          )}
          {preview.merge_conflicts && preview.merge_conflicts.length > 0 ? (
            <p className="wf-hint" style={{ margin: 0 }}>
              Kept locally on conflict: {preview.merge_conflicts.join(", ")}
            </p>
          ) : null}
          <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            <Button
              variant="primary"
              size="sm"
              data-testid="workflow-update-apply"
              disabled={busy}
              onClick={() => apply("apply")}
            >
              Apply update
            </Button>
            <Button
              variant="secondary"
              size="sm"
              data-testid="workflow-update-reset"
              disabled={busy}
              onClick={() => apply("reset")}
            >
              Reset to default
            </Button>
            <Button
              variant="ghost"
              size="sm"
              data-testid="workflow-update-dismiss"
              disabled={busy}
              onClick={dismiss}
            >
              Keep mine
            </Button>
          </div>
        </div>
      ) : null}
    </aside>
  );
}
