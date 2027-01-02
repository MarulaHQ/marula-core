// Signature-request status and timeline panel (issue 406).
//
// Purpose: the one component mounted on a document, quote, contract or client
// record. It lists the e-signature requests attached to that record, opens one
// request's recipients/timeline, and offers only the actions the server will
// accept for its current status: retry send (created), sync, resend, void,
// and authenticated file downloads.
//
// Typed states: no permission (hidden), loading, empty, send not configured,
// copy pending / held for review, action errors verbatim. A late async answer
// from a previous record or request is dropped by a sequence guard.

"use client";

import { Badge, Button, Card, FieldHint, Spinner } from "@marula-core/ui";
import { useCallback, useEffect, useRef, useState } from "react";
import { useRequireAuth } from "../../lib/api";
import {
  esignApi,
  esignStatusCopy,
  esignStatusLabel,
  type EsignRequestDetail,
  type EsignRequestSummary,
} from "../../lib/esign";
import { LocalTime } from "../local-time";
import {
  EsignSendDialog,
  type EsignDocumentAttachmentOption,
} from "./send-dialog";

const READ = "esign:read";
const MANAGE = "esign:manage";

function statusTone(status: string): "neutral" | "success" | "warning" | "danger" {
  switch (status) {
    case "signed":
      return "success";
    case "sent":
    case "viewed":
    case "created":
      return "neutral";
    case "submission_uncertain":
    case "declined":
    case "expired":
      return "warning";
    case "error":
      return "danger";
    case "voided":
      return "neutral";
    default:
      return "neutral";
  }
}

function fileSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

export interface EsignStatusPanelProps {
  documentId?: string;
  quoteId?: string;
  contractId?: string;
  clientId?: string;
  documentAttachments?: EsignDocumentAttachmentOption[];
}

export function EsignStatusPanel({
  documentId,
  quoteId,
  contractId,
  clientId,
  documentAttachments = [],
}: EsignStatusPanelProps) {
  const auth = useRequireAuth();
  const permissions = auth.me?.permissions ?? [];
  const canRead = permissions.includes(READ) || permissions.includes(MANAGE);
  const canManage = permissions.includes(MANAGE);

  const [requests, setRequests] = useState<EsignRequestSummary[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<EsignRequestDetail | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [downloadBusy, setDownloadBusy] = useState<string | null>(null);
  const [sendOpen, setSendOpen] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [voiding, setVoiding] = useState(false);
  const [voidReason, setVoidReason] = useState("");

  const loadSeq = useRef(0);
  const detailSeq = useRef(0);
  const selectedIdRef = useRef<string | null>(null);

  const targetKey = `${documentId ?? ""}|${quoteId ?? ""}|${contractId ?? ""}|${clientId ?? ""}`;
  const targetKeyRef = useRef(targetKey);
  targetKeyRef.current = targetKey;

  const loadList = useCallback(async (): Promise<EsignRequestSummary[] | null> => {
    const seq = ++loadSeq.current;
    const result = await esignApi.listRequests({
      document_id: documentId,
      quote_id: quoteId,
      contract_id: contractId,
      client_id: clientId,
      limit: 50,
    });
    // null means this response is stale, distinct from a genuine empty list.
    if (loadSeq.current !== seq) return null;
    if (!result.ok) {
      setLoadError(result.message);
      setRequests(null);
      return [];
    }
    setLoadError(null);
    setRequests(result.data.requests);
    return result.data.requests;
  }, [documentId, quoteId, contractId, clientId]);

  const loadDetail = useCallback(async (id: string) => {
    const seq = ++detailSeq.current;
    setDetailLoading(true);
    setDetailError(null);
    const result = await esignApi.getRequest(id);
    if (detailSeq.current !== seq) return;
    setDetailLoading(false);
    if (!result.ok) {
      setDetail(null);
      setDetailError(result.message);
      return;
    }
    setDetail(result.data);
  }, []);

  useEffect(() => {
    if (auth.status !== "authed" || !canRead || targetKey === "|||") return;
    selectedIdRef.current = null;
    setRequests(null);
    setDetail(null);
    setSelectedId(null);
    setActionError(null);
    setNotice(null);
    setVoiding(false);
    setVoidReason("");
    setBusy(null);
    setDownloadBusy(null);
    setSendOpen(false);
    void (async () => {
      const rows = await loadList();
      if (rows === null || loadSeq.current === 0) return;
      const first = rows[0];
      if (first !== undefined) {
        selectedIdRef.current = first.id;
        setSelectedId(first.id);
        void loadDetail(first.id);
      }
    })();
    return () => {
      loadSeq.current += 1;
      detailSeq.current += 1;
      selectedIdRef.current = null;
    };
  }, [auth.status, canRead, targetKey]);

  if (auth.status !== "authed" || !canRead) return null;

  const select = (id: string) => {
    selectedIdRef.current = id;
    setSelectedId(id);
    setVoiding(false);
    setVoidReason("");
    setActionError(null);
    setNotice(null);
    setDetail(null);
    void loadDetail(id);
  };

  const refresh = async () => {
    const rows = await loadList();
    if (rows === null) return;
    const current = selectedIdRef.current;
    if (current !== null && rows.some((row) => row.id === current)) {
      await loadDetail(current);
    } else if (rows[0] !== undefined) {
      selectedIdRef.current = rows[0].id;
      setSelectedId(rows[0].id);
      await loadDetail(rows[0].id);
    } else {
      selectedIdRef.current = null;
      setSelectedId(null);
      setDetail(null);
    }
  };

  async function act(id: string, action: "sync" | "resend" | "void", reason?: string) {
    const recordAtStart = targetKeyRef.current;
    setBusy(action);
    setActionError(null);
    setNotice(null);
    const result =
      action === "sync"
        ? await esignApi.syncRequest(id)
        : action === "resend"
          ? await esignApi.resendRequest(id)
          : await esignApi.voidRequest(id, reason);
    if (targetKeyRef.current !== recordAtStart) {
      // The panel moved to another record while this action ran: discard the
      // completion entirely, including any list reload bound to the old record.
      return;
    }
    setBusy(null);
    const stillSelected = selectedIdRef.current === id;
    if (!result.ok) {
      if (stillSelected) setActionError(result.message);
      return;
    }
    if (!stillSelected) {
      // The user selected another request while this action ran: refresh the
      // list but never replace the newer selection's detail.
      await loadList();
      return;
    }
    setVoiding(false);
    setVoidReason("");
    setNotice(
      action === "sync"
        ? "Status refreshed from the connection."
        : action === "resend"
          ? "The provider was asked to resend the signature request."
          : "The request was voided.",
    );
    await refresh();
  }

  async function download(
    id: string,
    kind: "snapshot" | "signed_pdf" | "certificate",
    filename: string,
  ) {
    const recordAtStart = targetKeyRef.current;
    setDownloadBusy(`${id}-${kind}`);
    setActionError(null);
    try {
      await esignApi.downloadRequestFile(id, kind, filename);
    } catch (error) {
      if (targetKeyRef.current !== recordAtStart || selectedIdRef.current !== id) return;
      setActionError(error instanceof Error ? error.message : "The download did not complete.");
    } finally {
      if (targetKeyRef.current === recordAtStart) setDownloadBusy(null);
    }
  }

  return (
    <Card className="m-entity-rise" data-testid="esign-status-panel">
      <div className="flex flex-wrap items-center justify-between gap-2 p-4 pb-2">
        <h2 className="text-sm font-semibold">Signatures</h2>
        {canManage ? (
          <Button
            size="sm"
            variant="secondary"
            onClick={() => setSendOpen(true)}
            data-testid="esign-open-send"
          >
            Send for signature
          </Button>
        ) : null}
      </div>
      <div className="grid gap-2 px-4 pb-4">
        {loadError !== null ? (
          <div className="grid gap-2">
            <p
              role="alert"
              className="text-[12px]"
              data-testid="esign-panel-error"
              style={{ color: "var(--m-status-danger-fg)" }}
            >
              {loadError}
            </p>
            <div>
              <Button variant="secondary" size="sm" onClick={() => void refresh()}>
                Try again
              </Button>
            </div>
          </div>
        ) : requests === null ? (
          <Spinner aria-label="Loading signature requests" />
        ) : requests.length === 0 ? (
          <p className="text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
            No signature requests yet.
            {canManage
              ? " Snapshot a PDF here when it is ready to be signed."
              : " A staff member with esign:manage can send this record for signature."}
          </p>
        ) : (
          <>
            <ul className="grid gap-2" data-testid="esign-request-list">
              {requests.map((row) => (
                <li key={row.id}>
                  <button
                    type="button"
                    onClick={() => select(row.id)}
                    aria-pressed={selectedId === row.id}
                    className="w-full rounded-[var(--m-radius-control)] border p-2 text-left text-[12px]"
                    style={{
                      borderColor:
                        selectedId === row.id ? "var(--m-accent)" : "var(--m-border)",
                      background: "var(--m-surface)",
                    }}
                    data-testid={`esign-request-row-${row.id}`}
                  >
                    <span className="flex flex-wrap items-center gap-2">
                      <Badge tone={statusTone(row.status)}>{esignStatusLabel(row.status)}</Badge>
                      <span className="truncate font-medium">{row.subject}</span>
                    </span>
                    <span className="mt-1 block truncate" style={{ color: "var(--m-text-muted)" }}>
                      {row.snapshot_filename} ·{" "}
                      <LocalTime value={row.created_at} />
                      {row.error_code !== null ? ` · ${row.error_code}` : ""}
                    </span>
                  </button>
                </li>
              ))}
            </ul>

            {selectedId !== null ? (
              <div
                className="grid gap-3 rounded-[var(--m-radius-control)] border p-3"
                style={{ borderColor: "var(--m-border)" }}
                data-testid="esign-request-detail"
              >
                {detailLoading ? (
                  <div className="grid place-items-center py-4">
                    <Spinner aria-label="Loading request detail" />
                  </div>
                ) : detailError !== null ? (
                  <div className="grid gap-2">
                    <p role="alert" className="text-[12px]" style={{ color: "var(--m-status-danger-fg)" }}>
                      {detailError}
                    </p>
                    <div>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void loadDetail(selectedId)}
                      >
                        Try again
                      </Button>
                    </div>
                  </div>
                ) : detail === null ? null : (
                  <>
                    <div className="grid gap-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <Badge tone={statusTone(detail.status)} data-testid="esign-detail-status">
                          {esignStatusLabel(detail.status)}
                        </Badge>
                        {detail.resend_count > 0 ? (
                          <Badge tone="neutral">resent {detail.resend_count}×</Badge>
                        ) : null}
                      </div>
                      <p className="text-[12px]" data-testid="esign-detail-copy">
                        {esignStatusCopy(detail)}
                      </p>
                      {detail.status === "signed" && !detail.signed_copy_available ? (
                        <p
                          className="text-[12px]"
                          data-testid="esign-copy-pending"
                          style={{ color: "var(--m-status-warning-fg)" }}
                        >
                          {detail.events.some((event) => event.event_type === "signed_copy_held")
                            ? "The signed copy was held by the scan gate. The timeline records the scanner result; the legal signed status stays intact."
                            : "The signed copy is still being fetched or is held for review. Sync again in a moment."}
                        </p>
                      ) : null}
                      {detail.void_reason !== null && detail.void_reason !== "" ? (
                        <FieldHint>Void reason: {detail.void_reason}</FieldHint>
                      ) : null}
                    </div>

                    <div className="grid gap-1">
                      <h3 className="text-[12px] font-semibold">Recipients</h3>
                      <ul className="grid gap-1 text-[12px]">
                        {detail.recipients.map((recipient) => (
                          <li key={recipient.id} className="flex flex-wrap items-center gap-2">
                            <Badge tone={recipient.status === "signed" ? "success" : "neutral"}>
                              {recipient.status}
                            </Badge>
                            <span className="font-medium">{recipient.name}</span>
                            <span style={{ color: "var(--m-text-muted)" }}>
                              {recipient.email} · {recipient.role === "signer" ? "signer" : "copy (CC)"}
                            </span>
                          </li>
                        ))}
                      </ul>
                    </div>

                    <div className="flex flex-wrap gap-2">
                      {detail.status === "created" && canManage ? (
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={busy !== null}
                          onClick={() => void act(detail.id, "sync")}
                          data-testid="esign-action-sync"
                        >
                          {busy === "sync" ? "Retrying…" : "Retry send"}
                        </Button>
                      ) : null}
                      {(detail.status === "sent" ||
                        detail.status === "viewed" ||
                        detail.status === "submission_uncertain" ||
                        (detail.status === "signed" && !detail.signed_copy_available)) &&
                      canManage ? (
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={busy !== null}
                          onClick={() => void act(detail.id, "sync")}
                          data-testid="esign-action-sync"
                        >
                          {busy === "sync" ? "Syncing…" : "Sync status"}
                        </Button>
                      ) : null}
                      {(detail.status === "sent" || detail.status === "viewed") && canManage ? (
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={busy !== null}
                          onClick={() => void act(detail.id, "resend")}
                          data-testid="esign-action-resend"
                        >
                          {busy === "resend" ? "Resending…" : "Resend"}
                        </Button>
                      ) : null}
                      {(detail.status === "created" ||
                        detail.status === "sent" ||
                        detail.status === "viewed") &&
                      canManage ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy !== null}
                          onClick={() => setVoiding((v) => !v)}
                          data-testid="esign-action-void"
                        >
                          Void
                        </Button>
                      ) : null}
                      {detail.files.some((file) => file.kind === "snapshot") ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={downloadBusy !== null}
                          onClick={() => {
                            const file = detail.files.find((f) => f.kind === "snapshot");
                            if (file !== undefined) {
                              void download(detail.id, "snapshot", file.filename);
                            }
                          }}
                        >
                          {downloadBusy === `${detail.id}-snapshot`
                            ? "Downloading…"
                            : "Download snapshot"}
                        </Button>
                      ) : null}
                      {detail.signed_copy_available ? (
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={downloadBusy !== null}
                          onClick={() => {
                            const file = detail.files.find((f) => f.kind === "signed_pdf");
                            if (file !== undefined) {
                              void download(detail.id, "signed_pdf", file.filename);
                            }
                          }}
                          data-testid="esign-download-signed"
                        >
                          {downloadBusy === `${detail.id}-signed_pdf`
                            ? "Downloading…"
                            : "Download signed PDF"}
                        </Button>
                      ) : null}
                      {detail.certificate_available ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={downloadBusy !== null}
                          onClick={() => {
                            const file = detail.files.find((f) => f.kind === "certificate");
                            if (file !== undefined) {
                              void download(detail.id, "certificate", file.filename);
                            }
                          }}
                        >
                          {downloadBusy === `${detail.id}-certificate`
                            ? "Downloading…"
                            : "Download certificate"}
                        </Button>
                      ) : null}
                    </div>

                    {voiding ? (
                      <div className="grid gap-2 rounded-[var(--m-radius-control)] border p-2" style={{ borderColor: "var(--m-border)" }}>
                        <label className="text-[12px]" htmlFor="esign-void-reason">
                          Why are you voiding this request? (optional)
                        </label>
                        <input
                          id="esign-void-reason"
                          value={voidReason}
                          maxLength={500}
                          onChange={(event) => setVoidReason(event.target.value)}
                          className="rounded-[var(--m-radius-control)] border px-2 py-1 text-[12px]"
                          style={{
                            borderColor: "var(--m-border)",
                            background: "var(--m-surface)",
                            color: "var(--m-text)",
                          }}
                        />
                        <div className="flex flex-wrap gap-2">
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={busy !== null}
                            onClick={() =>
                              void act(detail.id, "void", voidReason.trim() || undefined)
                            }
                            data-testid="esign-confirm-void"
                          >
                            {busy === "void" ? "Voiding…" : "Void request"}
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() => setVoiding(false)}
                            disabled={busy !== null}
                          >
                            Cancel
                          </Button>
                        </div>
                        <FieldHint>
                          Voiding cancels the envelope at the provider. A signed, declined or expired
                          request cannot be voided.
                        </FieldHint>
                      </div>
                    ) : null}

                    {actionError !== null ? (
                      <p
                        role="alert"
                        className="text-[12px]"
                        data-testid="esign-action-error"
                        style={{ color: "var(--m-status-danger-fg)" }}
                      >
                        {actionError}
                      </p>
                    ) : null}
                    {notice !== null ? (
                      <p className="text-[12px]" role="status" data-testid="esign-action-notice">
                        {notice}
                      </p>
                    ) : null}

                    <div className="grid gap-1">
                      <h3 className="text-[12px] font-semibold">Files</h3>
                      <ul className="grid gap-1 text-[12px]">
                        {detail.files.map((file) => (
                          <li key={file.id} className="flex flex-wrap items-center gap-2">
                            <Badge tone="neutral">{file.kind.replace("_", " ")}</Badge>
                            <span className="truncate">{file.filename}</span>
                            <span style={{ color: "var(--m-text-muted)" }}>
                              {fileSize(file.size_bytes)} · {file.sha256.slice(0, 12)}…
                            </span>
                          </li>
                        ))}
                      </ul>
                    </div>

                    <div className="grid gap-1">
                      <h3 className="text-[12px] font-semibold">Timeline</h3>
                      {detail.events.length === 0 ? (
                        <p className="text-[12px]" style={{ color: "var(--m-text-secondary)" }}>
                          No timeline events recorded yet.
                        </p>
                      ) : (
                        <ol className="grid gap-1 text-[12px]" data-testid="esign-timeline">
                          {[...detail.events].reverse().map((event) => (
                            <li key={event.id} className="flex flex-wrap items-center gap-2">
                              <LocalTime value={event.occurred_at} />
                              <span className="font-medium">{event.event_type.replace(/_/g, " ")}</span>
                              <span style={{ color: "var(--m-text-muted)" }}>
                                {event.source}
                                {event.status !== null ? ` → ${event.status}` : ""}
                              </span>
                              {event.conflict ? <Badge tone="warning">conflict recorded</Badge> : null}
                            </li>
                          ))}
                        </ol>
                      )}
                    </div>
                  </>
                )}
              </div>
            ) : null}
          </>
        )}
      </div>

      <EsignSendDialog
        open={sendOpen}
        onClose={() => setSendOpen(false)}
        onCreated={(created) => {
          // Invalidate any pending detail read for the prior selection before
          // installing the new request.
          detailSeq.current += 1;
          setDetailLoading(false);
          setDetailError(null);
          selectedIdRef.current = created.id;
          setSelectedId(created.id);
          setDetail(created);
          setVoiding(false);
          setVoidReason("");
          setActionError(null);
          setNotice("Signature request snapshotted and queued for sending.");
          void refresh();
        }}
        documentId={documentId}
        quoteId={quoteId}
        contractId={contractId}
        clientId={clientId}
        documentAttachments={documentAttachments}
      />
    </Card>
  );
}
