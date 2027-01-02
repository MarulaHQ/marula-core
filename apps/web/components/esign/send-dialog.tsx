// Send-for-signature dialog (issue 406).
//
// Purpose: collect the connection, the immutable PDF snapshot source, the
// ordered recipients and the message, then POST one idempotent signature
// request. Works on a document (named PDF attachment or a scanned temp
// upload), a quote, a contract or a client record.
//
// Typed states the dialog renders instead of guessing: no provider, no
// connection, disabled or untested connection, invalid recipient, scan
// rejection on upload, send unavailable, and pending submit. Every control
// does something; a control the server would refuse is disabled with the
// reason in words.
//
// Idempotency: one key per dialog open. A retry after a network failure sends
// the same key, so a request that actually committed returns the existing row
// instead of creating a second envelope. The key rotates after success.

"use client";

import { Badge, Button, FieldHint, Input, Label, Spinner } from "@marula-core/ui";
import Link from "next/link";
import { useEffect, useMemo, useRef, useState } from "react";
import { useDialogA11y } from "../../lib/a11y/use-dialog-a11y";
import { useRequireAuth } from "../../lib/api";
import {
  ESIGN_LIMITS,
  esignApi,
  esignStatusCopy,
  newEsignKey,
  type EsignConnectionView,
  type EsignCreateRequest,
  type EsignProviderView,
  type EsignRecipientInput,
  type EsignRequestDetail,
  type EsignTempUploadView,
} from "../../lib/esign";

export interface EsignDocumentAttachmentOption {
  id: string;
  filename: string;
  content_type: string;
  size_bytes?: number;
}

interface RecipientDraft {
  key: string;
  name: string;
  email: string;
  role: "signer" | "cc";
}

function clampChars(value: string, max: number): string {
  const chars = Array.from(value);
  return chars.length <= max ? value : chars.slice(0, max).join("");
}

function charCount(value: string): number {
  return Array.from(value).length;
}

function validEmail(email: string): string | null {
  const trimmed = email.trim();
  if (trimmed.length === 0) return "Enter an email address.";
  if (charCount(trimmed) > ESIGN_LIMITS.emailChars) {
    return `Email must be at most ${ESIGN_LIMITS.emailChars} characters.`;
  }
  if (/[\s\u0000-\u001f\u007f]/.test(trimmed)) {
    return "Email must not contain spaces or control characters.";
  }
  const parts = trimmed.split("@");
  if (parts.length !== 2) return "Email must contain exactly one @.";
  const [local = "", domain = ""] = parts;
  const localOk =
    local.length > 0 &&
    local.length <= 64 &&
    !local.startsWith(".") &&
    !local.endsWith(".") &&
    !local.includes("..") &&
    /^[A-Za-z0-9!#$%&'*+\-/=?^_`{|}~.]+$/.test(local);
  const domainOk =
    domain.length > 0 &&
    domain.length <= 255 &&
    domain.includes(".") &&
    domain
      .split(".")
      .every(
        (label) =>
          label.length > 0 &&
          label.length <= 63 &&
          /^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?$/.test(label),
      );
  if (!localOk || !domainOk) {
    return "That email address is not valid.";
  }
  return null;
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

export function EsignSendDialog({
  open,
  onClose,
  onCreated,
  documentId,
  quoteId,
  contractId,
  clientId,
  documentAttachments = [],
}: {
  open: boolean;
  onClose: () => void;
  onCreated: (detail: EsignRequestDetail) => void;
  documentId?: string;
  quoteId?: string;
  contractId?: string;
  clientId?: string;
  documentAttachments?: EsignDocumentAttachmentOption[];
}) {
  const auth = useRequireAuth();
  const permissions = auth.me?.permissions ?? [];
  const canManage = permissions.includes("esign:manage");
  const submittingRef = useRef(false);
  const [submitting, setSubmitting] = useState(false);
  submittingRef.current = submitting;
  const requestClose = () => {
    // Escape/backdrop/close must not dismiss a pending create: reopening
    // would start a second submission with a different idempotency key.
    if (!submittingRef.current) onClose();
  };
  const dialogRef = useDialogA11y<HTMLDivElement>(open, requestClose);

  const [providers, setProviders] = useState<EsignProviderView[] | null>(null);
  const [connections, setConnections] = useState<EsignConnectionView[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);

  const [connectionId, setConnectionId] = useState("");
  const [sourceMode, setSourceMode] = useState<"document_attachment" | "temp_upload">(
    "document_attachment",
  );
  const [attachmentId, setAttachmentId] = useState("");
  const [uploading, setUploading] = useState(false);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const [tempUpload, setTempUpload] = useState<EsignTempUploadView | null>(null);

  const [subject, setSubject] = useState("");
  const [message, setMessage] = useState("");
  const [recipients, setRecipients] = useState<RecipientDraft[]>([
    { key: "r0", name: "", email: "", role: "signer" },
  ]);
  const [formError, setFormError] = useState<string | null>(null);
  const [idempotencyKey, setIdempotencyKey] = useState("");

  const recordKey = `${documentId ?? ""}|${quoteId ?? ""}|${contractId ?? ""}|${clientId ?? ""}`;
  const loadSeq = useRef(0);
  const uploadSeq = useRef(0);
  const submitSeq = useRef(0);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const pdfAttachments = useMemo(
    () => documentAttachments.filter((a) => a.content_type.toLowerCase() === "application/pdf"),
    [documentAttachments],
  );

  useEffect(() => {
    // Every open/close starts a new upload session; a completion from an
    // earlier session (e.g. closed while uploading) is rejected.
    uploadSeq.current += 1;
    submitSeq.current += 1;
    if (!open) return;
    // Fresh dialog: one idempotency key for every retry of this open.
    setIdempotencyKey(newEsignKey());
    setSubject("");
    setMessage("");
    setRecipients([
      {
        key: `r-${Date.now()}`,
        name: "",
        email: "",
        role: "signer",
      },
    ]);
    setFormError(null);
    setUploadError(null);
    setTempUpload(null);
    setUploading(false);
    setSubmitting(false);
    setAttachmentId(pdfAttachments[0]?.id ?? "");
    setSourceMode(pdfAttachments.length > 0 ? "document_attachment" : "temp_upload");
    // A fresh open OR a change of the mounted record resets the form and
    // rotates the key so record A's upload can never submit under record B.
  }, [open, recordKey]);

  useEffect(() => {
    if (!open) return;
    // Attachments can change while the dialog is open. Keep a valid source
    // selection, or fall back to the upload path without resetting the rest
    // of the form or its idempotency key.
    if (pdfAttachments.length === 0) {
      if (sourceMode === "document_attachment") setSourceMode("temp_upload");
      if (attachmentId !== "") setAttachmentId("");
      return;
    }
    if (!pdfAttachments.some((attachment) => attachment.id === attachmentId)) {
      setAttachmentId(pdfAttachments[0]?.id ?? "");
    }
  }, [open, pdfAttachments, attachmentId, sourceMode]);

  useEffect(() => {
    if (!open) return;
    const seq = ++loadSeq.current;
    setLoading(true);
    setLoadError(null);
    setProviders(null);
    setConnections(null);
    void (async () => {
      const [providerResult, connectionResult] = await Promise.all([
        esignApi.listProviders(),
        esignApi.listConnections(),
      ]);
      if (loadSeq.current !== seq) return;
      if (!providerResult.ok) {
        setLoadError(providerResult.message);
        setLoading(false);
        return;
      }
      if (!connectionResult.ok) {
        setLoadError(connectionResult.message);
        setLoading(false);
        return;
      }
      setProviders(providerResult.data.providers);
      setConnections(connectionResult.data);
      const ready = connectionResult.data.find(
        (c) => c.enabled && c.status === "connected" && !c.retest_required,
      );
      const first = ready ?? connectionResult.data[0];
      setConnectionId(first?.id ?? "");
      setLoading(false);
    })();
    return () => {
      loadSeq.current += 1;
    };
  }, [open, reloadKey]);

  useEffect(() => {
    return () => {
      uploadSeq.current += 1;
    };
  }, []);

  const selectedConnection = (connections ?? []).find((c) => c.id === connectionId) ?? null;
  const connectionReady =
    selectedConnection !== null &&
    selectedConnection.enabled &&
    selectedConnection.status === "connected" &&
    !selectedConnection.retest_required;

  const signerCount = recipients.filter((r) => r.role === "signer").length;

  async function uploadFile(file: File) {
    const seq = ++uploadSeq.current;
    setUploadError(null);
    setTempUpload(null);
    if (!file.name.toLowerCase().endsWith(".pdf")) {
      setUploadError("Only a PDF can be sent for signature. Choose a .pdf file.");
      return;
    }
    if (file.size > ESIGN_LIMITS.snapshotBytes) {
      setUploadError(
        `That PDF is ${Math.ceil(file.size / (1024 * 1024))} MiB; the limit is ${ESIGN_LIMITS.snapshotBytes / (1024 * 1024)} MiB.`,
      );
      return;
    }
    if (charCount(file.name) > ESIGN_LIMITS.filenameChars) {
      setUploadError(`The filename must be at most ${ESIGN_LIMITS.filenameChars} characters.`);
      return;
    }
    setUploading(true);
    const result = await esignApi.uploadTempPdf(file);
    if (uploadSeq.current !== seq) return;
    setUploading(false);
    if (!result.ok) {
      setUploadError(result.message);
      return;
    }
    setTempUpload(result.data);
  }

  function validate(): string | null {
    if (selectedConnection === null) return "Choose an e-signature connection.";
    if (!connectionReady) {
      return "This connection is disabled or needs a successful test before sending. Ask an admin to test it in Settings → E-signature.";
    }
    if (sourceMode === "document_attachment") {
      if (attachmentId === "") return "Choose a PDF attachment from this document.";
    } else if (tempUpload === null) {
      return "Upload a PDF to send for signature.";
    }
    const trimmedSubject = subject.trim();
    if (trimmedSubject.length === 0) return "Add a subject line.";
    if (charCount(trimmedSubject) > ESIGN_LIMITS.subjectChars) {
      return `Subject must be at most ${ESIGN_LIMITS.subjectChars} characters.`;
    }
    if (charCount(message) > ESIGN_LIMITS.messageChars) {
      return `Message must be at most ${ESIGN_LIMITS.messageChars} characters.`;
    }
    if (recipients.length === 0) return "Add at least one recipient.";
    if (recipients.length > ESIGN_LIMITS.maxRecipients) {
      return `A signature request may carry at most ${ESIGN_LIMITS.maxRecipients} recipients.`;
    }
    if (signerCount === 0) return "At least one recipient must be a signer.";
    const seen = new Set<string>();
    for (const recipient of recipients) {
      const name = recipient.name.trim();
      if (name.length === 0) return "Every recipient needs a name.";
      if (charCount(name) > ESIGN_LIMITS.recipientNameChars) {
        return `Recipient names must be at most ${ESIGN_LIMITS.recipientNameChars} characters.`;
      }
      const emailProblem = validEmail(recipient.email);
      if (emailProblem !== null) {
        return `${recipient.name.trim() || "A recipient"}: ${emailProblem}`;
      }
      const key = recipient.email.trim().toLowerCase();
      if (seen.has(key)) return `Recipient email ${recipient.email.trim()} is listed twice.`;
      seen.add(key);
    }
    return null;
  }

  async function submit() {
    if (submitting || !canManage || !connectionReady) return;
    const problem = validate();
    if (problem !== null) {
      setFormError(problem);
      return;
    }
    if (selectedConnection === null) return;
    setFormError(null);
    setSubmitting(true);
    const signerOrder = new Map<string, number>();
    let order = 0;
    for (const recipient of recipients) {
      if (recipient.role === "signer") {
        order += 1;
        signerOrder.set(recipient.key, order);
      } else {
        signerOrder.set(recipient.key, 0);
      }
    }
    const payloadRecipients: EsignRecipientInput[] = recipients.map((recipient) => ({
      name: recipient.name.trim(),
      email: recipient.email.trim(),
      role: recipient.role,
      routing_order: signerOrder.get(recipient.key) ?? 0,
    }));
    const body: EsignCreateRequest = {
      connection_id: selectedConnection.id,
      source:
        sourceMode === "document_attachment"
          ? { kind: "document_attachment", document_id: documentId ?? null, attachment_id: attachmentId }
          : {
              kind: "temp_upload",
              document_id: documentId ?? null,
              temp_upload_id: tempUpload?.id ?? null,
            },
      subject: subject.trim(),
      message,
      recipients: payloadRecipients,
      client_id: clientId ?? null,
      quote_id: quoteId ?? null,
      contract_id: contractId ?? null,
      idempotency_key: idempotencyKey || newEsignKey(),
      send_now: true,
    };
    const submitToken = submitSeq.current;
    const result = await esignApi.createRequest(body);
    if (submitSeq.current !== submitToken) return;
    setSubmitting(false);
    if (!result.ok) {
      if (result.status === 409 && result.reason === "idempotency_key_reused") {
        setFormError(
          "This dialog already submitted a different set of details under the same retry key. Close it, reload the record, and check whether a signature request was already created before sending a new one.",
        );
      } else {
        setFormError(result.message);
      }
      return;
    }
    onCreated(result.data);
    onClose();
  }

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 grid place-items-center p-4"
      style={{ background: "var(--m-scrim)" }}
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget && !submitting) onClose();
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label="Send for signature"
        tabIndex={-1}
        data-testid="esign-send-dialog"
        className="max-h-[90vh] w-full max-w-[640px] overflow-y-auto rounded-[var(--m-radius-card)] border p-5"
        style={{ background: "var(--m-overlay-surface)", borderColor: "var(--m-border)", boxShadow: "var(--m-shadow-overlay)" }}
      >
        <div className="mb-4 flex items-start justify-between gap-3">
          <div>
            <h2 className="text-base font-semibold">Send for signature</h2>
            <p className="mt-1 text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
              Marula snapshots the PDF you pick. Later edits or deletions of the source never change
              what the signer receives. Dropbox Sign sends the signing email.
            </p>
          </div>
          <Button variant="ghost" size="sm" onClick={onClose} disabled={submitting} aria-label="Close">
            ✕
          </Button>
        </div>

        {loading ? (
          <div className="grid place-items-center py-10">
            <Spinner aria-label="Loading e-signature providers and connections" />
          </div>
        ) : loadError !== null ? (
          <div role="alert" className="grid gap-2 text-[13px]" style={{ color: "var(--m-status-danger-fg)" }}>
            <p>{loadError}</p>
            <div>
              <Button variant="secondary" size="sm" onClick={() => setReloadKey((key) => key + 1)}>
                Try again
              </Button>
            </div>
          </div>
        ) : (
          <form
            className="grid gap-4"
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              void submit();
            }}
          >
            {(providers ?? []).length === 0 ? (
              <p className="text-[13px]" role="status">
                No e-signature provider is available in this workspace yet. An admin can enable the
                bundled Dropbox Sign plugin in Settings → Plugins.
              </p>
            ) : null}

            {connections !== null && connections.length === 0 ? (
              <div className="grid gap-2 text-[13px]" role="status" data-testid="esign-send-no-connection">
                <p>No e-signature connection is configured yet.</p>
                <p style={{ color: "var(--m-text-secondary)" }}>
                  {canManage ? (
                    <>
                      Add Dropbox Sign credentials in{" "}
                      <Link href="/settings/esign" className="underline">
                        Settings → E-signature
                      </Link>{" "}
                      and run the connection test. Sending stays off until the test succeeds.
                    </>
                  ) : (
                    "Ask an admin to add a connection in Settings → E-signature and run the connection test."
                  )}
                </p>
              </div>
            ) : null}

            {connections !== null && connections.length > 0 ? (
              <>
                <div className="grid gap-2">
                  <Label htmlFor="esign-send-connection">Connection</Label>
                  <FieldSelect
                    id="esign-send-connection"
                    value={connectionId}
                    onChange={setConnectionId}
                    disabled={submitting}
                  >
                    {connections.map((connection) => (
                      <option key={connection.id} value={connection.id}>
                        {connection.provider_name} — {connection.label}
                        {connection.enabled && connection.status === "connected" && !connection.retest_required
                          ? ""
                          : " (not ready)"}
                      </option>
                    ))}
                  </FieldSelect>
                  {selectedConnection !== null && !connectionReady ? (
                    <div
                      role="status"
                      className="grid gap-1 rounded-[var(--m-radius-control)] border p-2 text-[12px]"
                      style={{ borderColor: "var(--m-status-warning-fg)" }}
                    >
                      <p>
                        {selectedConnection.secrets_unreadable
                          ? "The stored credentials cannot be read under the active key. An admin must re-enter them."
                          : selectedConnection.retest_required
                            ? "This connection has an untested configuration. An admin must run the connection test again."
                            : "This connection is disabled or not connected."}
                      </p>
                      <Link href="/settings/esign" className="underline">
                        Open e-signature settings
                      </Link>
                    </div>
                  ) : null}
                </div>

                <div className="grid gap-2">
                  <Label htmlFor="esign-send-attachment">PDF to send</Label>
                  {pdfAttachments.length > 0 ? (
                    <div className="grid gap-1">
                      <label className="flex items-center gap-2 text-[13px]">
                        <input
                          type="radio"
                          name="esign-source"
                          checked={sourceMode === "document_attachment"}
                          onChange={() => setSourceMode("document_attachment")}
                          disabled={submitting || uploading}
                        />
                        A PDF attachment on this document
                      </label>
                      {sourceMode === "document_attachment" ? (
                        <FieldSelect
                          id="esign-send-attachment"
                          value={attachmentId}
                          onChange={setAttachmentId}
                          disabled={submitting || uploading}
                        >
                          {pdfAttachments.map((attachment) => (
                            <option key={attachment.id} value={attachment.id}>
                              {attachment.filename}
                            </option>
                          ))}
                        </FieldSelect>
                      ) : null}
                      <label className="mt-1 flex items-center gap-2 text-[13px]">
                        <input
                          type="radio"
                          name="esign-source"
                          checked={sourceMode === "temp_upload"}
                          onChange={() => setSourceMode("temp_upload")}
                          disabled={submitting || uploading}
                        />
                        Upload a PDF from this computer
                      </label>
                    </div>
                  ) : null}
                  {sourceMode === "temp_upload" ? (
                    <div className="grid gap-2 rounded-[var(--m-radius-control)] border p-3" style={{ borderColor: "var(--m-border)" }}>
                      <div className="flex flex-wrap items-center gap-2">
                        <Button
                          variant="secondary"
                          size="sm"
                          disabled={uploading || submitting}
                          onClick={() => fileInputRef.current?.click()}
                        >
                          {uploading ? "Uploading and scanning…" : "Choose PDF"}
                        </Button>
                        <input
                          ref={fileInputRef}
                          type="file"
                          accept="application/pdf,.pdf"
                          className="sr-only"
                          aria-label="Choose a PDF to upload"
                          disabled={uploading || submitting}
                          onChange={(event) => {
                            const file = event.target.files?.[0];
                            event.target.value = "";
                            if (file !== undefined) void uploadFile(file);
                          }}
                        />
                        {tempUpload !== null ? (
                          <Badge tone="success" data-testid="esign-temp-upload-ready">
                            {tempUpload.filename} · scan {tempUpload.scan_status}
                          </Badge>
                        ) : null}
                      </div>
                      <FieldHint>
                        PDF only, at most {ESIGN_LIMITS.snapshotBytes / (1024 * 1024)} MiB. Uploads are
                        scanned before they can be sent and expire after a day if unused.
                      </FieldHint>
                      {uploadError !== null ? (
                        <p
                          role="alert"
                          className="text-[12px]"
                          data-testid="esign-upload-error"
                          style={{ color: "var(--m-status-danger-fg)" }}
                        >
                          {uploadError}
                        </p>
                      ) : null}
                    </div>
                  ) : null}
                </div>

                <div className="grid gap-2">
                  <Label htmlFor="esign-send-subject">Subject</Label>
                  <Input
                    id="esign-send-subject"
                    value={subject}
                    onChange={(event) =>
                      setSubject(clampChars(event.target.value, ESIGN_LIMITS.subjectChars))
                    }
                    disabled={submitting}
                    aria-describedby="esign-send-subject-count"
                    data-testid="esign-send-subject"
                  />
                  <FieldHint>
                    <span id="esign-send-subject-count" data-testid="esign-send-subject-count">
                      {charCount(subject)}/{ESIGN_LIMITS.subjectChars} characters
                    </span>
                  </FieldHint>
                </div>

                <div className="grid gap-2">
                  <Label htmlFor="esign-send-message">Message (optional)</Label>
                  <textarea
                    id="esign-send-message"
                    value={message}
                    disabled={submitting}
                    onChange={(event) =>
                      setMessage(clampChars(event.target.value, ESIGN_LIMITS.messageChars))
                    }
                    rows={3}
                    className="w-full rounded-[var(--m-radius-control)] border p-2 text-[13px]"
                    style={{
                      borderColor: "var(--m-border)",
                      background: "var(--m-surface)",
                      color: "var(--m-text)",
                    }}
                    data-testid="esign-send-message"
                  />
                  <FieldHint>
                    <span data-testid="esign-send-message-count">
                      {charCount(message)}/{ESIGN_LIMITS.messageChars} characters
                    </span>
                  </FieldHint>
                </div>

                <div className="grid gap-2">
                  <div className="flex items-center justify-between">
                    <Label>Recipients</Label>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={
                        submitting || recipients.length >= ESIGN_LIMITS.maxRecipients
                      }
                      onClick={() =>
                        setRecipients((current) => [
                          ...current,
                          {
                            key: `r-${Date.now()}-${current.length}`,
                            name: "",
                            email: "",
                            role: "signer",
                          },
                        ])
                      }
                      data-testid="esign-send-add-recipient"
                    >
                      Add recipient
                    </Button>
                  </div>
                  <p className="text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                    Signers receive the signing link in order. Copy recipients (CC) get a copy when
                    the envelope completes. Up to {ESIGN_LIMITS.maxRecipients} recipients.
                  </p>
                  <div className="grid gap-2">
                    {recipients.map((recipient, index) => (
                      <div
                        key={recipient.key}
                        className="grid gap-2 rounded-[var(--m-radius-control)] border p-2 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.2fr)_110px_auto]"
                        style={{ borderColor: "var(--m-border)" }}
                        data-testid={`esign-send-recipient-${index}`}
                      >
                        <div className="grid gap-1">
                          <Label htmlFor={`esign-recipient-name-${recipient.key}`}>Name</Label>
                          <Input
                            id={`esign-recipient-name-${recipient.key}`}
                            value={recipient.name}
                            disabled={submitting}
                            onChange={(event) =>
                              setRecipients((current) =>
                                current.map((r) =>
                                  r.key === recipient.key
                                    ? {
                                        ...r,
                                        name: clampChars(
                                          event.target.value,
                                          ESIGN_LIMITS.recipientNameChars,
                                        ),
                                      }
                                    : r,
                                ),
                              )
                            }
                          />
                        </div>
                        <div className="grid gap-1">
                          <Label htmlFor={`esign-recipient-email-${recipient.key}`}>Email</Label>
                          <Input
                            id={`esign-recipient-email-${recipient.key}`}
                            type="email"
                            value={recipient.email}
                            disabled={submitting}
                            onChange={(event) =>
                              setRecipients((current) =>
                                current.map((r) =>
                                  r.key === recipient.key
                                    ? {
                                        ...r,
                                        email: clampChars(
                                          event.target.value,
                                          ESIGN_LIMITS.emailChars,
                                        ),
                                      }
                                    : r,
                                ),
                              )
                            }
                          />
                        </div>
                        <div className="grid gap-1">
                          <Label htmlFor={`esign-recipient-role-${recipient.key}`}>Role</Label>
                          <FieldSelect
                            id={`esign-recipient-role-${recipient.key}`}
                            value={recipient.role}
                            disabled={submitting}
                            onChange={(value) =>
                              setRecipients((current) =>
                                current.map((r) =>
                                  r.key === recipient.key
                                    ? { ...r, role: value === "cc" ? "cc" : "signer" }
                                    : r,
                                ),
                              )
                            }
                          >
                            <option value="signer">Signer</option>
                            <option value="cc">Copy (CC)</option>
                          </FieldSelect>
                        </div>
                        <div className="flex items-end">
                          <Button
                            variant="ghost"
                            size="sm"
                            disabled={submitting || recipients.length <= 1}
                            onClick={() =>
                              setRecipients((current) =>
                                current.filter((r) => r.key !== recipient.key),
                              )
                            }
                            aria-label={`Remove recipient ${index + 1}`}
                          >
                            Remove
                          </Button>
                        </div>
                      </div>
                    ))}
                  </div>
                </div>

                {formError !== null ? (
                  <p
                    role="alert"
                    data-testid="esign-send-error"
                    className="text-[12px]"
                    style={{ color: "var(--m-status-danger-fg)" }}
                  >
                    {formError}
                  </p>
                ) : null}

                <div className="flex flex-wrap items-center justify-end gap-2">
                  <Button type="button" variant="ghost" onClick={onClose} disabled={submitting}>
                    Cancel
                  </Button>
                  <Button
                    type="submit"
                    disabled={submitting || !canManage || !connectionReady}
                    title={
                      !canManage
                        ? "esign:manage is required to send for signature"
                        : undefined
                    }
                    data-testid="esign-send-submit"
                  >
                    {submitting ? "Sending…" : "Snapshot and send"}
                  </Button>
                </div>
                {!canManage ? (
                  <p className="text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                    You can review requests, but sending needs the esign:manage permission.
                  </p>
                ) : null}
              </>
            ) : null}
          </form>
        )}
      </div>
    </div>
  );
}
