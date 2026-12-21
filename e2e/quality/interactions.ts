// Interaction sweep: "does every button do something?"
//
// It enumerates the controls on one surface, refuses the destructive ones by
// accessible name, clicks the rest once, and classifies the effect. A control
// that stays enabled and changes nothing (no navigation, no dialog, no DOM
// change, no request, no focus move) is a dead-control finding.
//
// This layer mutates. It is report-only unless QUALITY_INTERACTIONS_GATE=1 is
// set, and it belongs on its own stack run, never the read-only sweep's.
// The runner enforces the second half with QUALITY_INTERACTIONS=1 plus
// QUALITY_MUTATING_STACK=1; the spec refuses to run otherwise.
//
// What it cannot do: prove a control does the RIGHT thing. Flow tests and page
// tests own that.
//
// Known blind spots: the signature is count-, text- and attribute-based. It
// watches `aria-expanded` with the controlled element's `data-open`, `inert`
// and height; a navigation-only link to the page already open is not
// enumerated, and a state-bearing one is clicked so a working fold is measured
// as state. When that disclosure is open, a click that changes nothing is a
// dead control, not a nav item. The active option of a single-choice group (a
// radio/checked segment or the only pressed button in a role=group) is
// classified as a by-design no-op, but only that option, so an inactive one
// with a broken handler still reports a dead control. A row reorder whose
// visible change lands outside the clicked control's parent still reads as
// nothing.
import type { Page } from "@playwright/test";
import type { Finding } from "./findings";
import { MAX_SELECTOR } from "./findings";

/** A control whose effect is dangerous to trigger outside its own flow. */
const DESTRUCTIVE =
  /\b(delete|remove|archive|purge|revoke|reset|sign out|log out|disconnect|pay|charge|send|approve|reject)\b/i;

const CONTROL_SELECTOR =
  "a[href],button,[role=button],[role=tab],summary,label[for],[data-quality-control]";

/** Controls one enumeration may return. The sweep declares its own cap here. */
export const CONTROL_LIMIT = 40;

export interface ControlDescriptor {
  index: number;
  selector: string;
  label: string;
  tag: string;
  href: string;
  /** True when the control lives inside the page's main landmark. */
  fromMain: boolean;
  /** True when the control lives inside the navigation rail. */
  fromRail: boolean;
  /** True when the control needed scrolling to reach at enumeration time. */
  revealed: boolean;
}

export interface ControlResult {
  selector: string;
  label: string;
  effect: "url" | "dialog" | "dom" | "network" | "focus" | "state" | "nothing" | "unreachable";
  /** Which comparison produced the effect: the clicked control's parent text,
   *  or the wider main-landmark region. `none` when nothing changed. */
  region: "parent" | "main" | "none";
  urlBefore: string;
  urlAfter: string;
  requests: number;
}

export interface InteractionReport {
  controls: ControlResult[];
  findings: Finding[];
}

/** Mark and return the clickable, non-destructive controls on this page. */
export async function enumerateControls(page: Page, limit = CONTROL_LIMIT): Promise<ControlDescriptor[]> {
  return (await page.evaluate(
    ({ selector, destructiveSource, limit }) => {
      const destructive = new RegExp(destructiveSource, "i");
      const out: {
        index: number;
        selector: string;
        label: string;
        tag: string;
        href: string;
        fromMain: boolean;
        fromRail: boolean;
        revealed: boolean;
      }[] = [];

      function labelOf(el: Element): string {
        const aria = el.getAttribute("aria-label");
        if (aria) return aria.trim();
        const labelled = el.getAttribute("aria-labelledby");
        if (labelled) {
          const target = document.getElementById(labelled);
          if (target?.textContent) return target.textContent.trim();
        }
        const text = (el.textContent ?? "").replace(/\s+/g, " ").trim();
        if (text) return text.slice(0, 80);
        const title = el.getAttribute("title");
        return title ? title.trim() : "";
      }

      function pathOf(el: Element): string {
        const parts: string[] = [];
        let node: Element | null = el;
        let depth = 0;
        while (node && depth < 5) {
          depth += 1;
          let part = node.tagName.toLowerCase();
          if (node.id) {
            parts.unshift(`${part}#${node.id}`);
            break;
          }
          const testid = node.getAttribute("data-testid");
          if (testid) {
            parts.unshift(`${part}[data-testid="${testid}"]`);
            break;
          }
          const classes = Array.from(node.classList).slice(0, 2);
          if (classes.length) part += `.${classes.join(".")}`;
          const parent: Element | null = node.parentElement;
          if (parent) {
            const same = Array.from(parent.children).filter((c: Element) => c.tagName === node!.tagName);
            if (same.length > 1) part += `:nth-of-type(${same.indexOf(node) + 1})`;
          }
          parts.unshift(part);
          node = parent;
        }
        return parts.join(" > ").slice(0, 180);
      }

      function visible(el: Element): boolean {
        if (el.closest("[data-quality-ignore]")) return false;
        if (el.closest("[aria-hidden='true'],[hidden]")) return false;
        // A closed rail section keeps its pages mounted so the fold can animate.
        // They sit under `inert`, so they are not focusable, not in the a11y
        // tree, and not controls a user can act on.
        if (el.closest("[inert]")) return false;
        const s = getComputedStyle(el);
        if (s.display === "none" || s.visibility === "hidden" || parseFloat(s.opacity || "1") === 0) return false;
        const r = el.getBoundingClientRect();
        if (r.width < 2 || r.height < 2) return false;
        // A control outside a clipping ancestor is still reachable when that
        // ancestor can scroll: the sweep scrolls each control into view before
        // clicking it. Only a clip with no scroll range is genuinely hidden.
        for (let node = el.parentElement; node; node = node.parentElement) {
          const style = getComputedStyle(node);
          const overflow = `${style.overflowX}${style.overflowY}`;
          if (!/(hidden|clip|auto|scroll)/.test(overflow)) continue;
          const box = node.getBoundingClientRect();
          const outside = r.bottom <= box.top || r.top >= box.bottom || r.right <= box.left || r.left >= box.right;
          if (!outside) continue;
          const scrollRange =
            node.scrollHeight > node.clientHeight + 1 || node.scrollWidth > node.clientWidth + 1;
          if (/(auto|scroll)/.test(overflow) || scrollRange) continue;
          return false;
        }
        return true;
      }

      /** Would this control need scrolling before a pointer could reach it? */
      function needsScroll(el: Element): boolean {
        const r = el.getBoundingClientRect();
        if (r.bottom <= 0 || r.top >= innerHeight || r.right <= 0 || r.left >= innerWidth) return true;
        for (let node = el.parentElement; node; node = node.parentElement) {
          const style = getComputedStyle(node);
          if (!/(hidden|clip|auto|scroll)/.test(`${style.overflowX}${style.overflowY}`)) continue;
          const box = node.getBoundingClientRect();
          if (r.bottom <= box.top || r.top >= box.bottom || r.right <= box.left || r.left >= box.right) return true;
        }
        return false;
      }

      /** A link whose only effect can be navigation: no state it can toggle. */
      function navigationOnly(el: Element): boolean {
        return (
          !el.hasAttribute("aria-expanded") &&
          !el.hasAttribute("aria-controls") &&
          !el.hasAttribute("aria-pressed") &&
          !el.hasAttribute("aria-checked") &&
          !el.hasAttribute("data-state") &&
          !el.hasAttribute("data-section-active") &&
          !el.hasAttribute("data-open")
        );
      }

      // The rail precedes `main` in the DOM and, expanded, can spend the whole
      // limit on navigation before a single page control is reached. Filter to
      // eligible controls first, then keep a fixed share of *eligible* rail
      // controls, then every page control, then the rest of the rail. Inert
      // rail links cannot eat the reserve.
      const RAIL_RESERVE = 20;
      const main = document.querySelector("main, [role=main]");
      const rail = document.querySelector('[data-testid="nav-rail"], nav[aria-label="Main"]');
      const inMain = (el: Element) => main !== null && main.contains(el);
      const inRail = (el: Element) => rail !== null && rail.contains(el);

      function eligible(el: Element): boolean {
        if (!(el instanceof HTMLElement)) return false;
        if (el.hasAttribute("disabled") || el.getAttribute("aria-disabled") === "true") return false;
        // A control that is already selected (an active tab, a current nav
        // item) is a no-op by design. Clicking it and calling the silence dead
        // is the single biggest false positive this layer can produce.
        // A pressed/checked toggle is different: `aria-pressed="true"` flips
        // back on the next click, and the fresh staff shell renders its rail
        // toggle pressed. The signature measures `selected`, so they stay
        // eligible.
        const active =
          el.getAttribute("aria-selected") === "true" ||
          el.hasAttribute("aria-current") ||
          el.getAttribute("data-state") === "active" ||
          el.getAttribute("data-active") === "true" ||
          el.classList.contains("active") ||
          el.classList.contains("is-active");
        if (active) return false;
        // A <button> with no `type` reflects "submit" even when it has no form
        // owner and cannot submit anything. Only a form-owned submit is skipped.
        const button = el as HTMLButtonElement;
        if (el.tagName === "BUTTON" && button.type === "submit" && button.form !== null) return false;
        if (!visible(el)) return false;
        const label = labelOf(el);
        if (!label || destructive.test(label)) return false;
        const href = el.getAttribute("href") ?? "";
        const nonNavigable = /^(?:mailto|tel|javascript|data|vbscript):/i;
        if (nonNavigable.test(href)) return false;
        if (href && !href.startsWith("/") && !href.startsWith("#")) {
          try {
            const url = new URL(href, location.origin);
            if (url.origin !== location.origin) return false;
          } catch {
            return false;
          }
        }
        // A link that resolves to the page already open is a current-page nav
        // item, and a navigation-only one cannot do anything when clicked. It
        // is exempt. A current-page link that also carries state (the rail's
        // section row folds a disclosure) stays enumerated, so the click and
        // the fold signature decide instead of the href. A query or fragment
        // variant always stays eligible, because it changes the URL.
        if (href) {
          try {
            const url = new URL(href, location.origin);
            const here = location.pathname.replace(/\/+$/, "") || "/";
            const there = url.pathname.replace(/\/+$/, "") || "/";
            const samePage = there === here && url.search === location.search && url.hash === "";
            if (samePage && navigationOnly(el)) return false;
          } catch {
            // An unparseable href was refused by the origin check above.
          }
        }
        return true;
      }

      const candidates = Array.from(document.querySelectorAll(selector)).filter(eligible);
      const railControls = candidates.filter(inRail);
      const mainControls = candidates.filter(inMain);
      const other = candidates.filter((el) => !inRail(el) && !inMain(el));
      const ordered = [
        ...railControls.slice(0, RAIL_RESERVE),
        ...mainControls,
        ...other,
        ...railControls.slice(RAIL_RESERVE),
      ];

      for (const el of ordered) {
        if (out.length >= limit) break;
        const label = labelOf(el);
        const href = el.getAttribute("href") ?? "";
        const index = out.length;
        el.setAttribute("data-quality-control", String(index));
        out.push({
          index,
          selector: pathOf(el).slice(0, 180),
          label,
          tag: el.tagName.toLowerCase(),
          href,
          fromMain: inMain(el),
          fromRail: inRail(el),
          revealed: needsScroll(el),
        });
      }
      return out;
    },
    { selector: CONTROL_SELECTOR, destructiveSource: DESTRUCTIVE.source, limit },
  )) as ControlDescriptor[];
}

interface Signature {
  url: string;
  nodes: number;
  dialogs: number;
  focused: string;
  /** The clicked control, if it is the one holding focus. */
  focusedControl: string;
  /** Identity of the selected/pressed controls. A tab switch keeps the count
   *  identical, so the identity is what changes. */
  selected: string;
  /** Open disclosure elements. Opening one changes no count or value. */
  open: number;
  /** Hash of input/select/textarea values. A stepper changes only this. */
  values: number;
  /** Expand/collapse state: every `aria-expanded` control, the element it
   *  controls, and that element's rendered height. A disclosure whose page
   *  children stay mounted folds by CSS only, so the count, the text and the
   *  URL are all unchanged while the block visibly opens or closes. */
  folds: string;
  /** Hash of the page's text. A label that flips from "Expand" to "Collapse"
   *  keeps the node count identical, and a one- or two-node change is below
   *  any reliable count threshold. */
  text: number;
  /** Hash of the main landmark's text with live regions, <time> and leaves
   *  whose text moves on its own removed. It catches a visible change that
   *  lands outside the clicked control's parent (a date label, a panel). */
  region: number;
}

async function signature(page: Page, controlIndex?: number): Promise<Signature> {
  // `page.evaluate` serialises the callback and runs it in the page: a Node
  // variable in its body is not there when it runs. The index therefore
  // travels as the argument, and -1 means "no control" (hash the body).
  return (await page.evaluate((index) => ({
    // The fragment is part of the URL an anchor can change on its own.
    url: location.pathname + location.search + location.hash,
    nodes: document.querySelectorAll("*").length,
    dialogs: document.querySelectorAll("[role=dialog]:not([hidden]),dialog[open]").length,
    focused: document.activeElement
      ? `${document.activeElement.tagName.toLowerCase()}${document.activeElement.id ? `#${document.activeElement.id}` : ""}`
      : "",
    focusedControl: document.activeElement?.getAttribute("data-quality-control") ?? "",
    selected: Array.from(
      document.querySelectorAll(
        '[aria-pressed="true"],[aria-selected="true"],[aria-checked="true"],[data-state="active"],[data-state="on"]',
      ),
    )
      // `||`, not `??`: an absent id is "", which would otherwise stop the
      // chain before the text fallback and collapse differently labelled
      // controls into one identity.
      .map((el) => el.getAttribute("aria-controls") || el.id || (el.textContent ?? "").trim().slice(0, 24))
      .join("|")
      .slice(0, 2000),
    open: document.querySelectorAll("details[open]").length,
    folds: Array.from(document.querySelectorAll("[aria-expanded]"))
      .map((el) => {
        const controls = el.getAttribute("aria-controls");
        const target = controls ? document.getElementById(controls) : null;
        return [
          controls ?? el.id ?? "",
          el.getAttribute("aria-expanded"),
          target?.getAttribute("data-open") ?? "",
          target?.hasAttribute("inert") ? "1" : "0",
          Math.round(target?.getBoundingClientRect().height ?? 0),
        ].join(":");
      })
      .join("|")
      .slice(0, 2000),
    values: (() => {
      let hash = 0;
      for (const field of Array.from(document.querySelectorAll("input,select,textarea"))) {
        const value = `${(field as HTMLInputElement).value}|${(field as HTMLInputElement).checked}`;
        for (let i = 0; i < value.length; i += 1) hash = (hash * 31 + value.charCodeAt(i)) | 0;
      }
      return hash;
    })(),
    text: (() => {
      // Scope to the clicked control's neighbourhood: a page-wide body hash
      // would treat a live SLA timer as the effect of every click and hide the
      // dead controls this sweep exists to find.
      const marked =
        index < 0
          ? null
          : document.querySelector(`[data-quality-control="${index}"]`);
      const text = (marked?.parentElement ?? document.body)?.textContent ?? "";
      let hash = 0;
      for (let i = 0; i < text.length; i += 1) hash = (hash * 31 + text.charCodeAt(i)) | 0;
      return hash;
    })(),
    region: (() => {
      // The wider net: the main landmark, minus anything that moves without a
      // click. `markVolatileLeaves` flags leaves whose text changed between two
      // idle samples, `[aria-live]` and <time> cover announced and semantic
      // clocks, and `[data-quality-ignore]` is already the sweep's own opt-out.
      const root = document.querySelector("main, [role=main]") ?? document.body;
      const SKIP = "[aria-live],time,[data-quality-volatile],[data-quality-ignore]";
      const text: string[] = [];
      const walk = (node: Node): void => {
        if (node.nodeType === Node.TEXT_NODE) {
          text.push(node.textContent ?? "");
          return;
        }
        if (node.nodeType !== Node.ELEMENT_NODE) return;
        const el = node as Element;
        if (el.matches(SKIP)) return;
        for (const child of Array.from(el.childNodes)) walk(child);
      };
      walk(root);
      const flat = text.join(" ").replace(/\s+/g, " ").trim();
      let hash = 0;
      for (let i = 0; i < flat.length; i += 1) hash = (hash * 31 + flat.charCodeAt(i)) | 0;
      return hash;
    })(),
  }), controlIndex ?? -1)) as Signature;
}

/** Flag text leaves that change on their own between two idle samples, so the
 *  wider region hash ignores live counters rather than treating them as the
 *  effect of every click. */
async function markVolatileLeaves(page: Page): Promise<void> {
  await page.evaluate(async () => {
    for (const el of document.querySelectorAll("[data-quality-volatile]")) {
      el.removeAttribute("data-quality-volatile");
    }
    const leaves = Array.from(document.querySelectorAll("main *, header *, body > div *")).filter(
      (el) => el.children.length === 0 && !el.closest("[aria-live],time"),
    );
    const before = leaves.map((el) => el.textContent ?? "");
    await new Promise((resolve) => setTimeout(resolve, 120));
    leaves.forEach((el, i) => {
      if ((el.textContent ?? "") !== before[i]) el.setAttribute("data-quality-volatile", "");
    });
  });
}

/** Click each control once and classify the effect. Leaves the page wherever
 *  the last click left it; the caller navigates afresh per surface. */
export async function sweepInteractions(
  page: Page,
  route: string,
  controls: ControlDescriptor[],
): Promise<InteractionReport> {
  const results: ControlResult[] = [];
  const findings: Finding[] = [];
  /** One warning per unique background failure, so an SSE reconnect does not
   *  fill the record with the same URL. */
  const backgroundSeen = new Set<string>();
  const done = new Set<string>();
  const keyOf = (control: ControlDescriptor) => `${control.label}|${control.selector}`;
  let queue = controls;
  let index = 0;

  while (index < queue.length) {
    const control = queue[index]!;
    index += 1;
    if (done.has(keyOf(control))) continue;
    done.add(keyOf(control));

    const locator = page.locator(`[data-quality-control="${control.index}"]`).first();
    if ((await locator.count()) === 0) continue;

    await locator.scrollIntoViewIfNeeded({ timeout: 1_000 }).catch(() => {});
    await markVolatileLeaves(page);
    // Mark the status/live regions already on screen. A toast that is still
    // visible would otherwise swallow a second identical message, making a
    // working control look dead.
    await page.evaluate(() => {
      for (const el of document.querySelectorAll('[role="status"],[aria-live]')) {
        el.setAttribute("data-quality-status-pre", "");
      }
    });
    const before = await signature(page, control.index);

    // Requests the click itself starts. A background request already in flight
    // is not the action's, even when its failure surfaces in this window.
    const actionRequests = new Set<unknown>();
    const actionFailures: { url: string; status: number }[] = [];
    const backgroundFailures: { url: string; status: number }[] = [];
    let requests = 0;
    const onRequest = (request: unknown) => {
      requests += 1;
      actionRequests.add(request);
    };
    const onResponse = (response: {
      status: () => number;
      url: () => string;
      request: () => unknown;
    }) => {
      if (response.status() < 400) return;
      const entry = { url: response.url(), status: response.status() };
      if (actionRequests.has(response.request())) actionFailures.push(entry);
      else backgroundFailures.push(entry);
    };
    const onRequestFailed = (request: { url: () => string }) => {
      const entry = { url: request.url(), status: 0 };
      if (actionRequests.has(request)) actionFailures.push(entry);
      else backgroundFailures.push(entry);
    };
    const pageErrors: string[] = [];
    const consoleErrors: string[] = [];
    const onPageError = (error: Error) => pageErrors.push(`uncaught ${error.name}: ${error.message}`);
    const onConsole = (msg: { type: () => string; text: () => string }) => {
      if (msg.type() !== "error") return;
      // A resource failure is judged from the request/response pair above,
      // which knows whether the click started the request.
      if (msg.text().startsWith("Failed to load resource")) return;
      consoleErrors.push(msg.text());
    };
    page.on("request", onRequest as never);
    page.on("response", onResponse as never);
    page.on("requestfailed", onRequestFailed as never);
    page.on("pageerror", onPageError);
    page.on("console", onConsole as never);

    let clicked = true;
    try {
      await locator.click({ timeout: 2_000, noWaitAfter: true });
    } catch {
      clicked = false;
    }
    await page.waitForTimeout(300);

    page.off("request", onRequest as never);
    page.off("response", onResponse as never);
    page.off("requestfailed", onRequestFailed as never);
    page.off("pageerror", onPageError);
    page.off("console", onConsole as never);

    const transientStatus = await page
      .evaluate(() => {
        const fresh = Array.from(
          document.querySelectorAll('[role="status"]:not([data-quality-status-pre]),[aria-live]:not([data-quality-status-pre])'),
        ).find((el) => (el.textContent ?? "").trim());
        return fresh ? (fresh.textContent ?? "").trim().slice(0, 40) : null;
      })
      .catch(() => null);

    if (!clicked) {
      results.push({
        selector: control.selector,
        label: control.label,
        effect: "unreachable",
        region: "none",
        urlBefore: before.url,
        urlAfter: page.url(),
        requests,
      });
      continue;
    }

    const after = await signature(page, control.index);
    let effect: ControlResult["effect"] = "nothing";
    if (after.url !== before.url) effect = "url";
    else if (after.dialogs > before.dialogs) effect = "dialog";
    else if (requests > 0) effect = "network";
    else if (after.nodes !== before.nodes || after.text !== before.text) effect = "dom";
    else if (
      after.selected !== before.selected ||
      after.values !== before.values ||
      after.open !== before.open ||
      after.folds !== before.folds
    ) {
      effect = "state";
    }
    // Focus landing on the clicked control itself is the browser's default, not
    // an application effect. Only a move to another element counts.
    else if (after.focused !== before.focused && after.focusedControl !== String(control.index)) effect = "focus";
    // The wider region is the last resort: a working control whose change lands
    // outside its parent (a date label, an opened panel) still counts.
    else if (after.region !== before.region) effect = "dom";

    const region: ControlResult["region"] =
      after.region !== before.region ? "main" : after.text !== before.text ? "parent" : "none";

    results.push({
      selector: control.selector,
      label: control.label,
      effect,
      region,
      urlBefore: before.url,
      urlAfter: page.url(),
      requests,
    });

    // A navigation hands the page to the destination: its requests and errors
    // belong to that page, not to the link that opened it. Only a click that
    // stays on the page can crash on its own action.
    // `before.url` is the signature's short form, so the comparison has to use
    // the after signature's short form too. Comparing it to `page.url()`
    // (absolute) made every click look like a navigation.
    const navigated = after.url !== before.url;
    const actionErrors = navigated ? [] : actionFailures;
    const consoleIssues = navigated ? [] : consoleErrors;
    const pageIssues = navigated ? [] : pageErrors;
    const background = navigated ? [...backgroundFailures, ...actionFailures] : backgroundFailures;

    // A background failure is recorded and never fails the gate. It is not the
    // control's action, but hiding it in the log would lose a real 401.
    for (const failure of background) {
      let path = failure.url;
      try {
        path = new URL(failure.url).pathname;
      } catch {
        // Keep the raw string when it is not a URL.
      }
      const key = `${failure.status} ${path}`;
      if (backgroundSeen.has(key)) continue;
      backgroundSeen.add(key);
      findings.push({
        check: "background-error",
        severity: "warn",
        selector: control.selector,
        message: `background request failed during "${control.label}": ${failure.status} ${failure.url}`.slice(0, MAX_SELECTOR),
        detail: { failures: background.slice(0, 3) },
      });
    }
    if (navigated && (pageErrors.length > 0 || consoleErrors.length > 0)) {
      const note = pageErrors[0] ?? consoleErrors[0]!;
      const key = `nav ${note}`;
      if (!backgroundSeen.has(key)) {
        backgroundSeen.add(key);
        findings.push({
          check: "background-error",
          severity: "warn",
          selector: control.selector,
          message: `destination error after "${control.label}": ${note}`.slice(0, MAX_SELECTOR),
        });
      }
    }

    if (pageIssues.length > 0 || actionErrors.length > 0 || consoleIssues.length > 0) {
      const error =
        pageIssues[0] ??
        (actionErrors[0]
          ? `${actionErrors[0].status} ${actionErrors[0].url}`
          : consoleIssues[0]!);
      findings.push({
        check: "control-crashed",
        severity: "error",
        selector: control.selector,
        message: `"${control.label}" produced ${error}`.slice(0, MAX_SELECTOR),
        detail: {
          errors: [...pageIssues, ...consoleIssues].slice(0, 3),
          requests: actionErrors.slice(0, 3),
        },
      });
    } else if (effect === "nothing") {
      const stillEnabled = await page
        .locator(`[data-quality-control="${control.index}"]`)
        .first()
        .isEnabled()
        .catch(() => false);
      // The active option of a single-choice group cannot be deselected, so
      // clicking it is a no-op by design. Two shapes carry that meaning here:
      // a radio/`data-state=on` segment, and a pressed button that is the only
      // pressed one in a `role=group` (the calendar's view switch is this
      // shape). Only the active option is exempt: an inactive one whose
      // handler is broken still reports a dead control.
      const activeChoice = await page
        .evaluate((index) => {
          const el = document.querySelector(`[data-quality-control="${index}"]`);
          if (!(el instanceof HTMLElement)) return false;
          const segment = el.closest('[role="radiogroup"],[data-slot="segmented"]');
          if (segment) {
            return el.getAttribute("aria-checked") === "true" || el.getAttribute("data-state") === "on";
          }
          const group = el.closest('[role="group"]');
          if (!group || el.getAttribute("aria-pressed") !== "true") return false;
          const pressed = group.querySelectorAll('[aria-pressed="true"]').length;
          const options = group.querySelectorAll('button,[role="button"]').length;
          return pressed === 1 && options > 1;
        }, control.index)
        .catch(() => false);
      // A current-page link is exempt only when no action is expected: it is a
      // plain navigation link, or it carries a state affordance whose
      // disclosure is closed (nothing rendered to fold). With the disclosure
      // open, a click that changes nothing is a dead control, not a nav item.
      const currentPageNoAction = await page
        .evaluate((index) => {
          const el = document.querySelector(`[data-quality-control="${index}"]`);
          if (!(el instanceof HTMLAnchorElement)) return false;
          const href = el.getAttribute("href");
          if (!href) return false;
          try {
            const url = new URL(href, location.origin);
            const here = location.pathname.replace(/\/+$/, "") || "/";
            const there = url.pathname.replace(/\/+$/, "") || "/";
            if (
              url.origin !== location.origin ||
              there !== here ||
              url.search !== location.search ||
              url.hash !== ""
            ) {
              return false;
            }
          } catch {
            return false;
          }
          const stateBearing = [
            "aria-expanded",
            "aria-controls",
            "aria-pressed",
            "aria-checked",
            "data-state",
            "data-section-active",
            "data-open",
          ].some((attribute) => el.hasAttribute(attribute));
          if (!stateBearing) return true;
          return !el.parentElement?.querySelector('[aria-expanded="true"]');
        }, control.index)
        .catch(() => false);
      // A control that declares the route it opens is a same-page navigation
      // shortcut when that route is already open. The marker is explicit
      // (`data-nav-href`), never inferred from a word in the label: a rail
      // disclosure's label also names its section, and it is a fold, not a
      // navigation.
      const samePageNavigation = await page
        .evaluate((index) => {
          const el = document.querySelector(`[data-quality-control="${index}"]`);
          if (!(el instanceof HTMLElement)) return false;
          const target = el.getAttribute("data-nav-href");
          if (!target) return false;
          try {
            const url = new URL(target, location.origin);
            const here = location.pathname.replace(/\/+$/, "") || "/";
            const there = url.pathname.replace(/\/+$/, "") || "/";
            return url.origin === location.origin && there === here && url.search === "" && url.hash === "";
          } catch {
            return false;
          }
        }, control.index)
        .catch(() => false);
      if (stillEnabled && !activeChoice && !currentPageNoAction && !samePageNavigation) {
        findings.push({
          check: "dead-control",
          severity: "error",
          selector: control.selector,
          message: `"${control.label}" stayed enabled and changed nothing`,
          detail: { label: control.label, url: before.url },
        });
      }
    }

    // Let a newly shown status message clear before the next click. Two stub
    // buttons that raise the same toast would otherwise look identical to one
    // click and a dead button.
    if (transientStatus) {
      await page
        .waitForFunction(
          () =>
            !Array.from(
              document.querySelectorAll(
                '[role="status"]:not([data-quality-status-pre]),[aria-live]:not([data-quality-status-pre])',
              ),
            ).some((el) => (el.textContent ?? "").trim()),
          undefined,
          { timeout: 3_500 },
        )
        .catch(() => {});
    }

    // A dialog would cover every later control; close it before continuing.
    if (effect === "dialog") {
      await page.keyboard.press("Escape").catch(() => {});
      await page.waitForTimeout(150);
    }

    // A navigation invalidates the marked controls. Return to the surface,
    // re-enumerate, and continue with whatever has not been clicked yet.
    if (effect === "url") {
      await page.goto(route, { waitUntil: "domcontentloaded", timeout: 20_000 }).catch(() => {});
      await page.waitForTimeout(250);
      const remaining = await enumerateControls(page);
      queue = remaining.filter((candidate) => !done.has(keyOf(candidate)));
      index = 0;
    }
  }

  return { controls: results, findings };
}
