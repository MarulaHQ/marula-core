// /kb/articles/[id] — one published runbook, as a page.
//
// Purpose: the ticket workspace reads runbooks from two places — the
// Documentation list in the context panel and the evidence rows in the agent
// panel. Those rows linked `/kb/{id}`, a route this app never had, so the
// production build prefetched a 404 for each documentation row. This is the
// reader the links always promised: the title, its publish state, and the
// sanitized body.
//
// Non-purpose: no editing and no second content model. The ledger's drawer
// owns authoring, and the body stays the server-side sanitized render
// (ADR 0007), never user HTML.
"use client";

import type { components } from "@marula-core/sdk";
import { Badge, KbProse, SurfaceHeader } from "@marula-core/ui";
import Link from "next/link";
import { useParams } from "next/navigation";
import { useCallback, useEffect, useRef, useState } from "react";

import {
  ErrorNote,
  PageFrame,
  SkeletonRows,
} from "../../../../components/knowledge/ledger";
import { LocalTime } from "../../../../components/local-time";
import { api, useRequireAuth } from "../../../../lib/api";

type ArticleDetail = components["schemas"]["ArticleDetail"];
type KbArticleStatus = components["schemas"]["KbArticleStatus"];

const STATUS_TONE: Record<KbArticleStatus, "success" | "warning" | "neutral"> = {
  published: "success",
  draft: "warning",
  archived: "neutral",
};

/** A rendered body can be non-empty markup that carries no text (`<p></p>`,
 *  `<p><br></p>`). That is an empty article to a reader, so the page says so
 *  instead of drawing a blank card. */
function hasReadableContent(html: string | null | undefined): html is string {
  if (html === null || html === undefined) return false;
  return html
    .replace(/<[^>]*>/g, " ")
    .replace(/&nbsp;/g, " ")
    .trim() !== "";
}

export default function KbArticlePage() {
  const auth = useRequireAuth();
  const params = useParams<{ id: string }>();
  const articleId = params?.id ?? "";
  const [article, setArticle] = useState<ArticleDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  // Drops an answer for the article we navigated away from.
  const requestId = useRef(0);

  const load = useCallback(async () => {
    if (articleId === "") return;
    const token = requestId.current + 1;
    requestId.current = token;
    setError(null);
    try {
      const { data, error: apiError } = await api.api.GET("/api/v1/kb/articles/{id}", {
        params: { path: { id: articleId } },
      });
      if (requestId.current !== token) return;
      if (apiError !== undefined || data === undefined) {
        setError("The article did not load. It may have been removed, or you may not have access to it.");
        return;
      }
      setArticle(data);
    } catch {
      if (requestId.current !== token) return;
      setError("The article did not load. Check the connection and try again.");
    }
  }, [articleId]);

  useEffect(() => {
    // A hard load reaches this page before the auth provider has restored the
    // cookie session; fetching here would send no bearer token and the reader
    // would report a failed read for an article that exists.
    if (auth.status !== "authed") return;
    // Reset first: another article's body must not render under this id.
    setArticle(null);
    void load();
  }, [auth.status, load, reloadKey]);

  if (auth.status !== "authed") return null;

  return (
    <PageFrame>
      <div className="flex flex-col gap-3 pb-4 pt-5">
        <nav aria-label="Breadcrumb" className="flex items-center gap-1.5 text-sm">
          <Link href="/kb" className="underline underline-offset-2" style={{ color: "var(--m-text-secondary)" }}>
            Knowledge
          </Link>
          <span aria-hidden="true" style={{ color: "var(--m-text-muted)" }}>
            /
          </span>
          <Link
            href="/kb/articles"
            className="underline underline-offset-2"
            style={{ color: "var(--m-text-secondary)" }}
          >
            Articles
          </Link>
          <span aria-hidden="true" style={{ color: "var(--m-text-muted)" }}>
            /
          </span>
          <span className="truncate font-semibold">{article?.title ?? "Article"}</span>
        </nav>

        {error !== null ? (
          <ErrorNote
            title="The article did not render."
            onRetry={() => setReloadKey((key) => key + 1)}
          >
            {error}
          </ErrorNote>
        ) : article === null ? (
          <SkeletonRows rows={8} sentence="Loading the article" columns={3} />
        ) : (
          <article
            data-testid="kb-article-page"
            className="rounded-card px-6 py-5"
            style={{ border: "1px solid var(--m-border)", background: "var(--m-surface)" }}
          >
            <SurfaceHeader
              title={article.title}
              description={
                <>
                  /{article.slug} · updated <LocalTime value={article.updated_at} kind="date" />
                </>
              }
              meta={
                <>
                  <Badge tone={STATUS_TONE[article.status]}>{article.status}</Badge>
                  {article.client_visible ? <Badge tone="neutral">client-facing</Badge> : null}
                </>
              }
            />
            <div className="pt-4">
              {hasReadableContent(article.content_html) ? (
                <KbProse html={article.content_html} />
              ) : (
                <p className="text-sm" style={{ color: "var(--m-text-secondary)" }}>
                  This article&apos;s canonical content is empty — open the editor to write the first
                  paragraph.
                </p>
              )}
            </div>
          </article>
        )}
      </div>
    </PageFrame>
  );
}
