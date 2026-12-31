"use client";

import { Button, Spinner } from "@marula-core/ui";
import { Icon, Segmented, SegmentedItem } from "@marula-core/ui/kit";
import Link from "next/link";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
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
import { subjectLabel, triggerLabel } from "../../../lib/workflow-canvas/labels";
import {
  localSpeechRecognitionCtor,
  type SpeechRecognitionCtor,
} from "../../../lib/workflow-canvas/speech";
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

function clock(seconds: number): string {
  const mins = Math.floor(seconds / 60)
    .toString()
    .padStart(2, "0");
  const secs = (seconds % 60).toString().padStart(2, "0");
  return `${mins}:${secs}`;
}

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
  onAccept: (draft: AuthorDraft, mode: "new" | "refine") => void;
}) {
  const [prompt, setPrompt] = useState("");
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<AuthorOutcome | null>(null);
  const [refine, setRefine] = useState(false);
  const [talking, setTalking] = useState(false);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const [reading, setReading] = useState(false);
  const fileInput = useRef<HTMLInputElement | null>(null);

  const appendTranscript = useCallback(
    (transcript: string) => {
      setTalking(false);
      const spoken = transcript.trim();
      if (spoken === "") return;
      setPrompt((current) => (current.trim() === "" ? spoken : `${current.trim()}\n\n${spoken}`));
    },
    [],
  );

  const addNotes = useCallback(async (files: FileList | File[]) => {
    setUploadError(null);
    setReading(true);
    try {
      const chunks: string[] = [];
      for (const file of Array.from(files)) {
        if (file.size > 256 * 1024) {
          setUploadError(`${file.name} is larger than 256 KB. Paste the relevant notes instead.`);
          continue;
        }
        const text = (await file.text()).trim();
        if (text === "") continue;
        chunks.push(text);
      }
      if (chunks.length > 0) {
        const appended = chunks.join("\n\n");
        setPrompt((current) => (current.trim() === "" ? appended : `${current.trim()}\n\n${appended}`));
      }
    } catch {
      setUploadError("The notes could not be read. Check the file and try again.");
    } finally {
      setReading(false);
    }
  }, []);

  if (!open) return null;

  const submit = async () => {
    if (!prompt.trim() || busy) return;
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
  const failure = outcome && !outcome.ok ? outcome.message : null;

  return (
    <aside
      className="wf-ai-panel"
      aria-label="Build a workflow with AI"
      data-testid="workflow-ai-panel"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.stopPropagation();
          onClose();
        }
      }}
    >
      <div className="wf-ai-head">
        <span className="wf-ai-mark" aria-hidden="true">
          <Icon name="spark" size={17} />
        </span>
        <div className="wf-ai-head-copy">
          <h2>{draft ? "Check the draft" : "Build with AI"}</h2>
          <span className="wf-ai-head-sub">
            {draft
              ? "Review what I understood. Nothing is saved or enabled until you use the draft."
              : "Describe the workflow in plain language. I show you what I understood before I build a draft."}
          </span>
        </div>
        <Button variant="ghost" size="sm" aria-label="Close panel" onClick={onClose}>
          <Icon name="x" size={16} />
        </Button>
      </div>

      <div className="wf-ai-body">
        {draft ? (
          <>
            <div className="wf-ai-understanding">
              <span className="wf-ai-lab">Here is what I understood</span>
              <p className="wf-ai-sentence">
                {draft.name?.trim() || "A workflow from the words you gave me"}
              </p>
              {draft.explanation ? <p>{draft.explanation}</p> : null}
              <dl className="wf-ai-facts">
                <dt>Trigger</dt>
                <dd>{triggerLabel(draft.trigger_event ?? triggerEvent)}</dd>
                <dt>Applies to</dt>
                <dd>{subjectLabel(subjectKind)}</dd>
                <dt>Status</dt>
                <dd>{draft.valid ? "Checks out against the step catalogue" : "Needs fixes before use"}</dd>
                {draft.people_channels && draft.people_channels.length > 0 ? (
                  <>
                    <dt>People</dt>
                    <dd>{draft.people_channels.join(", ")}</dd>
                  </>
                ) : null}
              </dl>
            </div>

            {draft.assumptions && draft.assumptions.length > 0 ? (
              <div className="wf-ai-section">
                <span className="wf-ai-lab">I assumed, {draft.assumptions.length}</span>
                <div className="wf-ai-assumptions">
                  {draft.assumptions.map((assumption, index) => (
                    <div className="wf-ai-assumption" key={index}>
                      <Icon name="alert" size={15} />
                      <span>{assumption}</span>
                    </div>
                  ))}
                </div>
              </div>
            ) : null}

            {draft.clarification_questions && draft.clarification_questions.length > 0 ? (
              <div className="wf-ai-section" role="status">
                <span className="wf-ai-lab">
                  Needs your answer, {draft.clarification_questions.length}
                </span>
                <div className="wf-ai-questions">
                  {draft.clarification_questions.map((question, index) => (
                    <div className="wf-ai-question" key={index}>
                      <span>{question}</span>
                    </div>
                  ))}
                </div>
              </div>
            ) : null}

            {draft.setup_requirements && draft.setup_requirements.length > 0 ? (
              <div className="wf-ai-section">
                <span className="wf-ai-lab">Setup</span>
                <div className="wf-ai-chips">
                  {draft.setup_requirements.map((item, index) => (
                    <span
                      className={`wf-ai-chip ${item.available ? "ok" : "gold"}`}
                      key={index}
                    >
                      <Icon name={item.available ? "check" : "alert"} size={13} />
                      {item.capability}: {item.available ? "ready" : "needs setup"}
                    </span>
                  ))}
                </div>
              </div>
            ) : null}

            {draft.issues.length > 0 ? (
              <div className="wf-ai-section">
                <span className="wf-ai-lab">
                  {draft.issues.length} thing{draft.issues.length === 1 ? "" : "s"} to fix
                </span>
                <ul className="wf-ai-issues" aria-label="Draft validation issues">
                  {draft.issues.map((issue, index) => (
                    <li key={index}>{issue.message}</li>
                  ))}
                </ul>
              </div>
            ) : null}

            {draft.diff.length > 0 ? (
              <details className="wf-ai-diff">
                <summary>Review changes ({draft.diff.length})</summary>
                <ul>
                  {draft.diff.map((d, index) => (
                    <li key={index}>
                      {d.op} {d.path}
                    </li>
                  ))}
                </ul>
              </details>
            ) : null}

            {draft.skill_version ? (
              <span className="wf-ai-hint">Authoring skill v{draft.skill_version}</span>
            ) : null}
          </>
        ) : (
          <>
            {currentDoc ? (
              <Segmented
                type="single"
                value={refine ? "refine" : "new"}
                onValueChange={(value) => setRefine(value === "refine")}
                aria-label="What to build"
              >
                <SegmentedItem value="new">New workflow</SegmentedItem>
                <SegmentedItem value="refine">Refine current workflow</SegmentedItem>
              </Segmented>
            ) : null}

            <div className="wf-ai-field">
              <span className="wf-ai-lab">Using</span>
              <div className="wf-ai-chips">
                <span className="wf-ai-chip neutral">
                  <Icon name="bolt" size={13} />
                  {triggerLabel(triggerEvent)}
                </span>
                <span className="wf-ai-chip neutral">
                  <Icon name="layers" size={13} />
                  {subjectLabel(subjectKind)}
                </span>
                {refine && currentDoc ? (
                  <span className="wf-ai-chip gold">
                    <Icon name="spark" size={13} />
                    Current canvas draft
                  </span>
                ) : null}
              </div>
            </div>

            {talking ? (
              <WorkflowTalkCard onStop={appendTranscript} onCancel={() => setTalking(false)} />
            ) : (
              <div className="wf-ai-composer">
                <label className="sr-only" htmlFor="workflow-ai-prompt-input">
                  Describe the workflow
                </label>
                <textarea
                  id="workflow-ai-prompt-input"
                  className="wf-ai-textarea"
                  data-testid="workflow-ai-prompt"
                  value={prompt}
                  onChange={(event) => {
                    setPrompt(event.target.value);
                    if (failure !== null) setOutcome(null);
                  }}
                  placeholder="When a new ticket arrives, notify the team and ask someone to review it…"
                />
                <div className="wf-ai-composer-bar">
                  <Button
                    size="sm"
                    variant="secondary"
                    onClick={() => setTalking(true)}
                    data-testid="workflow-ai-talk"
                  >
                    <Icon name="mic" size={15} /> Talk
                  </Button>
                  <Button
                    size="sm"
                    variant="secondary"
                    onClick={() => fileInput.current?.click()}
                    data-testid="workflow-ai-upload"
                  >
                    <Icon name="paperclip" size={15} /> Upload notes
                  </Button>
                  <span className="wf-ai-sp" />
                  <span className="wf-ai-hint">Paste works too</span>
                </div>
              </div>
            )}

            <input
              ref={fileInput}
              type="file"
              multiple
              accept=".txt,.md,.csv,.vtt,.srt,.json,.log,text/plain,text/csv,text/vtt,text/markdown"
              className="sr-only"
              aria-label="Upload notes"
              onChange={(event) => {
                if (event.target.files !== null && event.target.files.length > 0) {
                  void addNotes(event.target.files);
                }
                event.target.value = "";
              }}
            />
            {reading ? <p className="wf-ai-hint">Reading the notes…</p> : null}
            {uploadError !== null ? (
              <div className="wf-ai-failure" role="alert">
                <Icon name="alert" size={16} />
                <span>{uploadError}</span>
              </div>
            ) : null}

            {failure !== null ? (
              <div className="wf-ai-failure" role="alert">
                <Icon name="alert" size={16} />
                <div>
                  <strong>AI could not build this draft</strong>
                  <p>{failure}</p>
                  <Link href="/settings/ai">Open Settings → AI</Link>
                </div>
              </div>
            ) : null}

            {prompt.trim() === "" && !talking ? (
              <div className="wf-ai-section">
                <span className="wf-ai-lab">Or start from</span>
                <div className="wf-ai-examples">
                  {EXAMPLE_PROMPTS.map((example) => (
                    <button
                      key={example}
                      type="button"
                      className="wf-ai-example"
                      onClick={() => setPrompt(example)}
                    >
                      <Icon name="spark" size={15} />
                      <span>{example}</span>
                    </button>
                  ))}
                </div>
              </div>
            ) : null}
          </>
        )}
      </div>

      <div className="wf-ai-foot">
        {draft ? (
          <>
            <span className="wf-ai-foot-hint">Nothing is saved until you use the draft.</span>
            <Button variant="secondary" size="sm" onClick={() => setOutcome(null)}>
              Discard
            </Button>
            <Button
              variant="primary"
              size="sm"
              data-testid="workflow-ai-accept"
              disabled={!draft.draft || !draft.valid}
              onClick={() => onAccept(draft, refine ? "refine" : "new")}
            >
              <Icon name="spark" size={15} /> Use draft on canvas
            </Button>
          </>
        ) : (
          <>
            <span className="wf-ai-foot-hint">
              {talking
                ? "Stop and review to put the words in the box."
                : "I show you what I understood before I build a draft."}
            </span>
            <Button
              variant="primary"
              size="sm"
              data-testid="workflow-ai-generate"
              onClick={() => void submit()}
              disabled={busy || !prompt.trim() || talking}
            >
              <Icon name="spark" size={15} /> {busy ? "Building draft…" : "Draft it"}
            </Button>
          </>
        )}
      </div>
    </aside>
  );
}

function WorkflowTalkCard({
  onStop,
  onCancel,
}: {
  onStop: (transcript: string) => void;
  onCancel: () => void;
}) {
  const ctor = useMemo<SpeechRecognitionCtor | null>(() => localSpeechRecognitionCtor(), []);
  const [finalText, setFinalText] = useState("");
  const [interim, setInterim] = useState("");
  const [paused, setPaused] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [seconds, setSeconds] = useState(0);
  const [failure, setFailure] = useState<string | null>(() =>
    ctor === null
      ? "Voice input needs a browser with on-device speech recognition. Type the workflow instead — nothing you said left this browser."
      : null,
  );
  const finalRef = useRef("");
  const finishRef = useRef(false);
  const handedOverRef = useRef(false);
  const cancelledRef = useRef(false);
  const endedRef = useRef(false);
  const onStopRef = useRef(onStop);
  const recognitionRef = useRef<InstanceType<SpeechRecognitionCtor> | null>(null);

  useEffect(() => {
    onStopRef.current = onStop;
  }, [onStop]);

  const handOver = useCallback((transcript: string) => {
    if (handedOverRef.current) return;
    handedOverRef.current = true;
    onStopRef.current(transcript);
  }, []);

  useEffect(() => {
    if (failure !== null) return;
    const timer = window.setInterval(() => setSeconds((value) => value + 1), 1000);
    return () => window.clearInterval(timer);
  }, [failure]);

  useEffect(() => {
    if (ctor === null) return;
    const recognition = new ctor();
    recognition.lang = typeof navigator === "undefined" ? "en-US" : navigator.language;
    recognition.continuous = true;
    recognition.interimResults = true;
    recognition.processLocally = true;
    recognition.onresult = (event) => {
      let settled = finalRef.current;
      let pending = "";
      for (let index = event.resultIndex; index < event.results.length; index += 1) {
        const result = event.results[index];
        if (result === undefined) continue;
        const words = result[0]?.transcript ?? "";
        if (result.isFinal) settled += `${words.trim()} `;
        else pending += words;
      }
      finalRef.current = settled;
      setFinalText(settled);
      setInterim(pending);
    };
    recognition.onerror = (event) => {
      setInterim("");
      setFailure(
        event?.error === "language-not-supported" || event?.error === "language-unavailable"
          ? "This browser has no on-device speech pack for your language yet. Type the workflow instead."
          : "The microphone stopped. Type the workflow instead — nothing you said left this browser.",
      );
    };
    recognition.onend = () => {
      endedRef.current = true;
      setInterim("");
      if (finishRef.current) {
        finishRef.current = false;
        handOver(finalRef.current);
      }
    };
    recognitionRef.current = recognition;
    if (!paused) {
      try {
        endedRef.current = false;
        recognition.start();
      } catch {
        // The failure path reports a refused microphone; typing stays available.
      }
    }
    return () => {
      recognition.abort();
      recognitionRef.current = null;
      const settled = finalRef.current.trim();
      if (!cancelledRef.current && settled !== "") handOver(finalRef.current);
    };
    // The recogniser is created once; pause is handled by the effect below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const recognition = recognitionRef.current;
    if (recognition === null || failure !== null) return;
    if (paused) {
      recognition.stop();
    } else {
      try {
        endedRef.current = false;
        recognition.start();
      } catch {
        // Already running.
      }
    }
  }, [paused, failure]);

  const finish = useCallback(() => {
    const recognition = recognitionRef.current;
    if (recognition === null || endedRef.current) {
      handOver(finalRef.current);
      return;
    }
    finishRef.current = true;
    setStopping(true);
    try {
      recognition.stop();
    } catch {
      finishRef.current = false;
      setStopping(false);
      handOver(finalRef.current);
    }
  }, [handOver]);

  return (
    <div className="wf-ai-talk" data-testid="workflow-ai-talk-card">
      <div className="wf-ai-talk-head">
        <span className={`wf-ai-chip ${failure === null ? "gold" : "neutral"}`}>
          <Icon name="mic" size={13} />{" "}
          {failure !== null ? "Not listening" : paused ? "Paused" : "Listening"}
        </span>
        <span className="wf-ai-hint">Audio is turned into text, then discarded</span>
        <span className="wf-ai-clock">{clock(seconds)}</span>
      </div>
      {failure === null ? (
        <div className="wf-ai-wave" aria-hidden="true">
          {Array.from({ length: 12 }, (_, index) => (
            <i key={index} />
          ))}
        </div>
      ) : null}
      <p className="wf-ai-transcript" aria-live="polite" data-testid="workflow-ai-transcript">
        {failure !== null ? (
          <span className="wf-ai-hint">Nothing is recording. Your words stay on your device.</span>
        ) : (
          <>
            {finalText}
            <span className="wf-ai-dim">{interim}</span>
            {finalText === "" && interim === "" ? (
              <span className="wf-ai-dim">
                Say the trigger, the people involved, and the steps.
              </span>
            ) : null}
          </>
        )}
      </p>
      {failure !== null ? (
        <p className="wf-ai-hint" role="alert" data-testid="workflow-ai-talk-failure">
          {failure}
        </p>
      ) : (
        <p className="wf-ai-hint">
          You can fix any word before I draft. Say the trigger, who is involved, and what should
          happen.
        </p>
      )}
      <div className="wf-ai-talk-actions">
        {failure !== null ? (
          <Button size="sm" variant="secondary" onClick={onCancel}>
            Back to typing
          </Button>
        ) : (
          <>
            <Button size="sm" variant="secondary" onClick={() => setPaused((value) => !value)}>
              <Icon name={paused ? "play" : "pause"} size={15} /> {paused ? "Resume" : "Pause"}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                cancelledRef.current = true;
                onCancel();
              }}
            >
              Cancel
            </Button>
            <span className="wf-ai-sp" />
            <Button
              size="sm"
              variant="primary"
              onClick={finish}
              disabled={stopping}
              data-testid="workflow-ai-stop"
            >
              <Icon name="stop" size={15} /> {stopping ? "Finishing the words…" : "Stop and review"}
            </Button>
          </>
        )}
      </div>
    </div>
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
        width: "min(360px, calc(100vw - 32px))",
        maxWidth: "calc(100vw - 32px)",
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
          {preview.merge_error ? (
            <p role="alert" style={{ margin: 0, color: "var(--m-danger)", fontSize: 12.5 }}>
              Apply is unavailable: {preview.merge_error}. Reset to default or keep your copy.
            </p>
          ) : null}
          <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            <Button
              variant="primary"
              size="sm"
              data-testid="workflow-update-apply"
              disabled={busy || Boolean(preview.merge_error)}
              title={preview.merge_error ? "This merge does not validate; reset or keep yours." : undefined}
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
