// Runtime collector: what the browser complained about while a surface was up.
//
// Attach before navigation, read after the page settles, reset between
// surfaces. Findings are baselined like layout findings, so a known console
// warning does not hide a new one.
//
// Three deliberate allowances, each with a reason:
//   - Aborted requests are navigation, not failure. The app cancels in-flight
//     fetches on route change; counting those would make every sweep red.
//   - React's development banner and preload warnings are noise the app cannot
//     remove from a production build either.
//   - A 401/403 is only a finding when the role should have reached the
//     surface. The sweep runs as the demo owner, so anything the owner cannot
//     reach is a real defect; Phase 2 re-runs this per role with its own
//     expectation.
import type { Page, Request, Response } from "@playwright/test";
import type { Finding } from "./findings";

const CONSOLE_ALLOWLIST: RegExp[] = [
  /Download the React DevTools/i,
  /was preloaded using link preload but not used/i,
  /ResizeObserver loop (limit exceeded|completed with undelivered notifications)/i,
];

const ABORT_PATTERN = /ERR_ABORTED|NS_BINDING_ABORTED|net::ERR_CANCELED|cancelled/i;

function shortUrl(raw: string): string {
  try {
    const url = new URL(raw);
    return `${url.pathname}${url.search}`.slice(0, 120);
  } catch {
    return raw.slice(0, 120);
  }
}

export class RuntimeCollector {
  private findings: Finding[] = [];
  private detach: Array<() => void> = [];
  /** 401/403 probes that later succeeded on the same method+path. */
  private probes = new Map<string, Finding>();
  private recovered = 0;

  constructor(
    private readonly page: Page,
    private readonly options: { expectAuth: boolean } = { expectAuth: true },
  ) {}

  start(): void {
    const onPageError = (error: Error) => {
      this.findings.push({
        check: "runtime-pageerror",
        severity: "error",
        selector: `window:${error.name}:${error.message.slice(0, 120)}`,
        message: `uncaught ${error.name}: ${error.message}`.slice(0, 300),
      });
    };

    const onConsole = (msg: { type: () => string; text: () => string }) => {
      const type = msg.type();
      // Playwright reports `console.warn` as "warning", not "warn".
      if (type !== "error" && type !== "warn" && type !== "warning") return;
      const text = msg.text();
      if (CONSOLE_ALLOWLIST.some((re) => re.test(text))) return;
      // A public surface has no session to refresh, so the browser's
      // "resource 401" line is the expected probe, not a defect.
      if (!this.options.expectAuth && /status of 40[13]/.test(text)) return;
      this.findings.push({
        check: type === "error" ? "console-error" : "console-warn",
        severity: type === "error" ? "error" : "warn",
        selector: `console:${text.slice(0, 120)}`,
        message: text.slice(0, 300),
      });
    };

    const onRequestFailed = (request: Request) => {
      const failure = request.failure()?.errorText ?? "";
      if (ABORT_PATTERN.test(failure)) return;
      const url = request.url();
      if (url.startsWith("data:") || url.startsWith("blob:")) return;
      this.findings.push({
        check: "request-failed",
        severity: "error",
        selector: `network:${request.method()} ${shortUrl(url).split("?")[0]}`,
        message: `${request.method()} ${shortUrl(url)} — ${failure || "failed"}`,
      });
    };

    const onResponse = (response: Response) => {
      const status = response.status();
      if (status < 400) {
        // A probe that succeeds later in the same visit is a startup sequence,
        // not a surface the owner cannot reach.
        const key = `${response.request().method()} ${shortUrl(response.url()).split("?")[0]}`;
        if (this.probes.delete(key)) this.recovered += 1;
        return;
      }
      if (status >= 500) {
        this.findings.push({
          check: "server-error",
          severity: "error",
          selector: `network:${status} ${response.request().method()} ${shortUrl(response.url()).split("?")[0]}`,
          message: `${status} ${response.request().method()} ${shortUrl(response.url())}`,
          detail: { status },
        });
        return;
      }
      if (status === 401 || status === 403) {
        // A public surface has no session to refresh; its 401 is expected.
        if (!this.options.expectAuth) return;
        const key = `${response.request().method()} ${shortUrl(response.url()).split("?")[0]}`;
        if (!this.probes.has(key)) {
          this.probes.set(key, {
            check: "forbidden",
            severity: "error",
            selector: `network:${status} ${response.request().method()} ${shortUrl(response.url()).split("?")[0]}`,
            message: `${status} ${response.request().method()} ${shortUrl(response.url())} — the owner should reach this`,
            detail: { status, recoveredIfRetried: true },
          });
        }
      }
    };

    this.page.on("pageerror", onPageError);
    this.page.on("console", onConsole);
    this.page.on("requestfailed", onRequestFailed);
    this.page.on("response", onResponse);
    this.detach = [
      () => this.page.off("pageerror", onPageError),
      () => this.page.off("console", onConsole as never),
      () => this.page.off("requestfailed", onRequestFailed),
      () => this.page.off("response", onResponse),
    ];
  }

  /** Findings since the last reset. */
  collect(): Finding[] {
    let found = [...this.findings, ...this.probes.values()];
    if (this.recovered > 0) {
      // The console reports the same probe as "Failed to load resource: 401".
      found = found.filter(
        (finding) => !(finding.check === "console-error" && /status of 40[13]/.test(finding.message)),
      );
    }
    this.findings = [];
    this.probes.clear();
    this.recovered = 0;
    return found;
  }

  reset(): void {
    this.findings = [];
    this.probes.clear();
    this.recovered = 0;
  }

  stop(): void {
    for (const off of this.detach) off();
    this.detach = [];
  }
}
