"use client";

import { Badge, Button, EmptyState, Spinner, SurfaceHeader, useFocusTrap } from "@marula-core/ui";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { useEffect, useMemo, useRef, useState } from "react";
import { PageFrame } from "../../../components/knowledge/ledger";
import { WorkflowStudioNav } from "../../../components/workflow-studio/studio-nav";
import { useRequireAuth } from "../../../lib/api";
import {
  categoryLabel,
  subjectLabel,
  triggerLabel,
} from "../../../lib/workflow-canvas/labels";
import {
  forkWorkflow,
  listWorkflowTemplates,
  useWorkflowTemplate,
  type TemplateCatalogueView,
  type WorkflowTemplateView,
} from "../../../lib/workflow-canvas/api";

const MODES = ["all", "deterministic", "ai_augmented"] as const;

export default function WorkflowTemplatesPage() {
  const { status } = useRequireAuth();
  const router = useRouter();
  const [data, setData] = useState<TemplateCatalogueView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [category, setCategory] = useState("all");
  const [mode, setMode] = useState<(typeof MODES)[number]>("all");
  const [preview, setPreview] = useState<WorkflowTemplateView | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const previewRef = useRef<HTMLDivElement>(null);
  const actionInFlight = useRef(false);
  useFocusTrap(previewRef, preview !== null, () => setPreview(null));

  useEffect(() => {
    if (status !== "authed") return;
    let cancelled = false;
    listWorkflowTemplates()
      .then((res) => {
        if (!cancelled) setData(res);
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof Error ? e.message : "Could not load templates.");
      });
    return () => {
      cancelled = true;
    };
  }, [status]);

  const categories = useMemo(() => {
    const set = new Set<string>();
    for (const t of data?.templates ?? []) set.add(t.category);
    return ["all", ...[...set].sort()];
  }, [data]);

  const templates = useMemo(() => {
    const q = query.trim().toLowerCase();
    return (data?.templates ?? []).filter((t) => {
      if (category !== "all" && t.category !== category) return false;
      if (mode !== "all" && t.execution_mode !== mode) return false;
      if (!q) return true;
      const hay = `${t.key} ${t.name} ${t.category} ${t.description} ${t.tags.join(" ")} ${t.steps.join(" ")}`.toLowerCase();
      return q.split(/\s+/).every((w) => hay.includes(w));
    });
  }, [data, query, category, mode]);

  const useTemplate = async (template: WorkflowTemplateView) => {
    if (actionInFlight.current) return;
    actionInFlight.current = true;
    setBusyId(template.key);
    setActionError(null);
    try {
      const created = await useWorkflowTemplate(template.key);
      router.push(`/automations/canvas?rule=${encodeURIComponent(created.id)}`);
    } catch (e) {
      setActionError(e instanceof Error ? e.message : "Could not use this template.");
    } finally {
      actionInFlight.current = false;
      setBusyId(null);
    }
  };

  const duplicateTemplate = async (template: WorkflowTemplateView, workflowId: string) => {
    if (actionInFlight.current) return;
    actionInFlight.current = true;
    setBusyId(`fork:${template.key}`);
    setActionError(null);
    try {
      const forked = await forkWorkflow(workflowId);
      router.push(`/automations/canvas?rule=${encodeURIComponent(forked.id)}`);
    } catch (e) {
      setActionError(e instanceof Error ? e.message : "Could not duplicate this workflow.");
    } finally {
      actionInFlight.current = false;
      setBusyId(null);
    }
  };

  if (status === "loading") {
    return (
      <div style={{ padding: 32 }}>
        <Spinner />
      </div>
    );
  }

  return (
    <PageFrame>
      <div style={{ display: "grid", gap: 16, paddingTop: 20 }}>
        <SurfaceHeader
          title="Workflow templates & examples"
          actions={
            <Button variant="primary" size="sm" asChild>
              <Link href="/automations/canvas?ai=1">Build with AI</Link>
            </Button>
          }
        />
        <WorkflowStudioNav />
        <p style={{ margin: 0, color: "var(--m-text-secondary)", fontSize: 13 }}>
          Start from a shipped template or a small example. Every template creates an editable
          workflow draft; side-effecting workflows stay paused until you confirm setup.
        </p>
        <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
          <input
            aria-label="Search templates"
            placeholder="Search templates, categories, steps…"
            className="wf-fi"
            style={{
              flex: "1 1 220px",
              minWidth: 0,
              maxWidth: 360,
              height: 34,
              border: "1px solid var(--m-input)",
              borderRadius: 8,
              background: "var(--m-surface)",
              color: "var(--m-text)",
              padding: "0 10px",
            }}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          <select
            aria-label="Filter by category"
            value={category}
            onChange={(e) => setCategory(e.target.value)}
            style={{ height: 34, padding: "0 12px", border: "1px solid var(--m-input)", borderRadius: 8, background: "var(--m-surface)", color: "var(--m-text)" }}
          >
            {categories.map((c) => (
              <option key={c} value={c}>
                {c === "all" ? "All categories" : c}
              </option>
            ))}
          </select>
          <select
            aria-label="Filter by mode"
            value={mode}
            onChange={(e) => setMode(e.target.value as (typeof MODES)[number])}
            style={{ height: 34, padding: "0 12px", border: "1px solid var(--m-input)", borderRadius: 8, background: "var(--m-surface)", color: "var(--m-text)" }}
          >
            <option value="all">Deterministic &amp; AI</option>
            <option value="deterministic">Deterministic</option>
            <option value="ai_augmented">AI-augmented</option>
          </select>
        </div>
        {error ? <p role="alert" style={{ color: "var(--m-danger)" }}>{error}</p> : null}
        {actionError ? <p role="alert" style={{ color: "var(--m-danger)" }}>{actionError}</p> : null}
        {!data && !error ? <Spinner /> : null}
        {data && templates.length === 0 ? (
          <EmptyState message="No templates match these filters. Clear the search or choose another category." />
        ) : null}
        <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill, minmax(min(100%, 320px), 1fr))", gap: 12 }}>
          {templates.map((t) => (
            <article
              key={t.key}
              data-testid={`template-card-${t.key}`}
              style={{
                border: "1px solid var(--m-border)",
                borderRadius: 12,
                background: "var(--m-surface)",
                padding: 14,
                display: "grid",
                gap: 8,
                alignContent: "start",
              }}
            >
              <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                <strong style={{ fontSize: 15 }}>{t.name}</strong>
                <Badge tone={t.execution_mode === "ai_augmented" ? "warning" : "neutral"}>
                  {t.execution_mode === "ai_augmented" ? "AI-assisted" : "Deterministic"}
                </Badge>
                {t.install_by_default ? <Badge tone="neutral">Default</Badge> : null}
              </div>
              <p style={{ margin: 0, fontSize: 13, color: "var(--m-text-secondary)" }}>{t.description}</p>
              <dl style={{ margin: 0, display: "flex", flexWrap: "wrap", gap: "4px 14px", fontSize: 12 }}>
                {[
                  ["Category", categoryLabel(t.category)],
                  ["Trigger", triggerLabel(t.trigger_event ?? t.trigger_kind)],
                  ["Applies to", subjectLabel(t.subject_kind)],
                  ["Version", `v${t.version}`],
                ].map(([label, value]) => (
                  <div key={label} style={{ display: "flex", gap: 4 }}>
                    <dt style={{ color: "var(--m-text-muted)" }}>{label}:</dt>
                    <dd style={{ margin: 0, color: "var(--m-text-secondary)" }}>{value}</dd>
                  </div>
                ))}
              </dl>
              {t.required_setup.length > 0 ? (
                <div style={{ fontSize: 12, color: "var(--m-text-muted)" }}>
                  Needs setup: {t.required_setup.join(", ")}
                </div>
              ) : null}
              {t.installed.length > 0 ? (
                <div style={{ fontSize: 12, color: "var(--m-text-secondary)" }}>
                  Installed: {t.installed.map((i) => `${i.name} (${i.lifecycle_state})`).join(", ")}
                </div>
              ) : null}
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                <Button
                  variant="primary"
                  size="sm"
                  data-testid={`template-use-${t.key}`}
                  disabled={busyId !== null}
                  onClick={() => void useTemplate(t)}
                >
                  {busyId === t.key ? "Creating…" : "Use template"}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  data-testid={`template-preview-${t.key}`}
                  onClick={() => setPreview(t)}
                >
                  Preview
                </Button>
                <Button
                  variant="ghost"
                  size="sm"
                  data-testid={`template-customize-${t.key}`}
                  disabled={busyId !== null}
                  onClick={() => void useTemplate(t)}
                >
                  Customize
                </Button>
                {t.installed.length > 0 ? (
                  <Button
                    variant="ghost"
                    size="sm"
                    data-testid={`template-duplicate-${t.key}`}
                    disabled={busyId !== null}
                    onClick={() => void duplicateTemplate(t, t.installed[0]!.workflow_id)}
                  >
                    {busyId === `fork:${t.key}` ? "Duplicating…" : "Duplicate"}
                  </Button>
                ) : null}
              </div>
            </article>
          ))}
        </div>
      </div>

      {preview ? (
        <div
          role="dialog"
          aria-modal="true"
          aria-label={`Preview ${preview.name}`}
          data-testid="template-preview-dialog"
          style={{
            position: "fixed",
            inset: 0,
            background: "var(--m-scrim)",
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            zIndex: 60,
            padding: 20,
          }}
          onClick={(e) => e.target === e.currentTarget && setPreview(null)}
        >
          <div
            ref={previewRef}
            tabIndex={-1}
            style={{
              width: "min(680px, 100%)",
              maxHeight: "85vh",
              overflow: "auto",
              background: "var(--m-surface)",
              border: "1px solid var(--m-border)",
              borderRadius: 14,
              padding: 18,
              display: "grid",
              gap: 10,
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <h2 style={{ margin: 0, fontSize: 18 }}>{preview.name}</h2>
              <span style={{ flex: 1 }} />
              <Button variant="ghost" size="sm" onClick={() => setPreview(null)}>
                Close
              </Button>
            </div>
            <p style={{ margin: 0, fontSize: 13 }}>{preview.description}</p>
            {actionError ? (
              <p role="alert" style={{ margin: 0, color: "var(--m-danger)", fontSize: 13 }}>
                {actionError}
              </p>
            ) : null}
            <dl style={{ margin: 0, display: "flex", flexWrap: "wrap", gap: "4px 14px", fontSize: 12 }}>
              {[
                ["Mode", preview.execution_mode === "ai_augmented" ? "AI-augmented" : "Deterministic"],
                ["Trigger", triggerLabel(preview.trigger_event ?? preview.trigger_kind)],
                ["Applies to", subjectLabel(preview.subject_kind)],
                ["Version", `v${preview.version}`],
              ].map(([label, value]) => (
                <div key={label} style={{ display: "flex", gap: 4 }}>
                  <dt style={{ color: "var(--m-text-muted)" }}>{label}:</dt>
                  <dd style={{ margin: 0, color: "var(--m-text-secondary)" }}>{value}</dd>
                </div>
              ))}
            </dl>
            {preview.ai_requirements.length > 0 ? (
              <div style={{ fontSize: 12 }}>AI needs: {preview.ai_requirements.join(", ")}</div>
            ) : null}
            {preview.deterministic_fallback ? (
              <div style={{ fontSize: 12 }}>Deterministic fallback: {preview.deterministic_fallback}</div>
            ) : null}
            <h3 style={{ margin: "6px 0 0", fontSize: 14 }}>Steps</h3>
            <ol style={{ margin: 0, paddingLeft: 20, fontSize: 13 }}>
              {preview.steps.map((step, i) => (
                <li key={i}>{step}</li>
              ))}
            </ol>
            <h3 style={{ margin: "6px 0 0", fontSize: 14 }}>Example document</h3>
            <pre
              style={{
                margin: 0,
                padding: 10,
                background: "var(--m-surface-2)",
                borderRadius: 8,
                fontSize: 11,
                overflow: "auto",
                maxHeight: 220,
              }}
            >
              {JSON.stringify(preview.document, null, 2)}
            </pre>
            <div style={{ display: "flex", gap: 8 }}>
              <Button
                variant="primary"
                size="sm"
                data-testid="template-preview-use"
                disabled={busyId !== null}
                onClick={() => void useTemplate(preview)}
              >
                Use template
              </Button>
            </div>
            {preview.version_notes ? (
              <p style={{ margin: 0, fontSize: 12, color: "var(--m-text-muted)" }}>
                Version notes: {preview.version_notes}
              </p>
            ) : null}
          </div>
        </div>
      ) : null}
    </PageFrame>
  );
}
