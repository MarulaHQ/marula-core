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
}

export interface ControlResult {
  selector: string;
  label: string;
  effect: "url" | "dialog" | "dom" | "network" | "focus" | "state" | "nothing" | "unreachable";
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
        // A control clipped out of a scroll container is not clickable either.
        // The rail's closed page list is the case that matters: it keeps its
        // children mounted at full size inside a zero-height overflow clip.
        for (let node = el.parentElement; node; node = node.parentElement) {
          const style = getComputedStyle(node);
          if (!/(hidden|auto|scroll|clip)/.test(`${style.overflow}${style.overflowX}${style.overflowY}`)) continue;
          const box = node.getBoundingClientRect();
          if (r.bottom <= box.top || r.top >= box.bottom || r.right <= box.left || r.left >= box.right) return false;
        }
        return true;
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
      // limit on navigation before a single page control is reached. Keep a
      // fixed rail share, then every page control, then the rest of the rail.
      // A capped rail can no longer starve the page, and the page's own volume
      // cannot hide the rail's disclosures either.
      const RAIL_RESERVE = 20;
      const main = document.querySelector("main, [role=main]");
      const rail = document.querySelector('[data-testid="nav-rail"], nav[aria-label="Main"]');
      const inMain = (el: Element) => main !== null && main.contains(el);
      const inRail = (el: Element) => rail !== null && rail.contains(el);
      const candidates = Array.from(document.querySelectorAll(selector));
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
        if (!(el instanceof HTMLElement)) continue;
        if (el.hasAttribute("disabled") || el.getAttribute("aria-disabled") === "true") continue;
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
        if (active) continue;
        // A <button> with no `type` reflects "submit" even when it has no form
        // owner and cannot submit anything. Only a form-owned submit is skipped.
        const button = el as HTMLButtonElement;
        if (el.tagName === "BUTTON" && button.type === "submit" && button.form !== null) continue;
        if (!visible(el)) continue;
        const label = labelOf(el);
        if (!label || destructive.test(label)) continue;
        const href = el.getAttribute("href") ?? "";
        if (href.startsWith("mailto:") || href.startsWith("tel:") || href.startsWith("javascript:")) continue;
        if (href && !href.startsWith("/") && !href.startsWith("#")) {
          try {
            const url = new URL(href, location.origin);
            if (url.origin !== location.origin) continue;
          } catch {
            continue;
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
            if (samePage && navigationOnly(el)) continue;
          } catch {
            // An unparseable href was refused by the origin check above.
          }
        }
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
  }), controlIndex ?? -1)) as Signature;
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
    const before = await signature(page, control.index);

    let requests = 0;
    const onRequest = () => {
      requests += 1;
    };
    page.on("request", onRequest);

    const errors: string[] = [];
    const onPageError = (error: Error) => errors.push(`uncaught ${error.name}: ${error.message}`);
    const onConsole = (msg: { type: () => string; text: () => string }) => {
      if (msg.type() === "error") errors.push(msg.text());
    };
    page.on("pageerror", onPageError);
    page.on("console", onConsole as never);

    let clicked = true;
    try {
      await locator.click({ timeout: 2_000, noWaitAfter: true });
    } catch {
      clicked = false;
    }
    await page.waitForTimeout(300);

    page.off("request", onRequest);
    page.off("pageerror", onPageError);
    page.off("console", onConsole as never);

    if (!clicked) {
      results.push({
        selector: control.selector,
        label: control.label,
        effect: "unreachable",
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

    results.push({
      selector: control.selector,
      label: control.label,
      effect,
      urlBefore: before.url,
      urlAfter: page.url(),
      requests,
    });

    if (errors.length > 0) {
      findings.push({
        check: "control-crashed",
        severity: "error",
        selector: control.selector,
        message: `"${control.label}" produced ${errors[0]}`.slice(0, MAX_SELECTOR),
        detail: { errors: errors.slice(0, 3) },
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
      if (stillEnabled && !activeChoice && !currentPageNoAction) {
        findings.push({
          check: "dead-control",
          severity: "error",
          selector: control.selector,
          message: `"${control.label}" stayed enabled and changed nothing`,
          detail: { label: control.label, url: before.url },
        });
      }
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
