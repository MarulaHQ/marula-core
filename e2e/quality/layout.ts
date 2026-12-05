// Layout collector: pure DOM math, no screenshots, no per-OS baseline.
//
// Everything here runs inside the page and returns plain findings. The
// tolerances are 1px, and any element can opt out with
// `[data-quality-ignore]` — including a descendant, because `closest` is used.
//
// Scope is the biggest false-positive lever, so the sweep does not walk `*`:
// it looks at the surfaces a person actually uses (main, nav, header, dialogs,
// forms, tables) and at interactive controls. A decorative div that overflows
// its own box is not a bug worth a reviewer's morning.
import type { Page } from "@playwright/test";
import type { Finding } from "./findings";

export interface Viewport {
  width: number;
  height: number;
}

const INTERACTIVE =
  "a[href],button,[role=button],[role=tab],[role=link],[role=checkbox],[role=switch],summary,input:not([type=hidden]),select,textarea,[tabindex]:not([tabindex='-1'])";
const SCOPES = "main,nav,header,[role=dialog],form,table,[role=grid],[role=table]";

/**
 * Collect layout findings at the current viewport. Call after the page has
 * settled; the collector measures whatever is rendered right now.
 */
export async function collectLayout(page: Page, viewport: Viewport): Promise<Finding[]> {
  return (await page.evaluate(collector, {
    width: viewport.width,
    height: viewport.height,
    interactive: INTERACTIVE,
    scopes: SCOPES,
  })) as Finding[];
}

/**
 * The page-side function. It must be self-contained: Playwright serialises it,
 * so it cannot close over module scope.
 */
function collector(opts: { width: number; height: number; interactive: string; scopes: string }) {
  type Out = {
    check: string;
    severity: "error" | "warn";
    selector: string;
    message: string;
    detail?: Record<string, unknown>;
  };
  const out: Out[] = [];
  const width = opts.width;
  const height = opts.height;
  const PHONE = width <= 768;
  const TAP_MIN = width <= 640 ? 24 : 0;

  const pushed = new Set<string>();
  function push(f: Out) {
    const key = `${f.check}|${f.selector}|${f.message}`;
    if (pushed.has(key)) return;
    pushed.add(key);
    out.push(f);
  }

  function ignored(el: Element): boolean {
    if (el.closest("[data-quality-ignore]")) return true;
    if (el.closest("[aria-hidden='true'],[hidden]")) return true;
    const tag = el.tagName.toLowerCase();
    return tag === "script" || tag === "style" || tag === "template" || tag === "noscript";
  }

  function styleOf(el: Element): CSSStyleDeclaration {
    return getComputedStyle(el);
  }

  function isVisible(el: Element): boolean {
    if (ignored(el)) return false;
    const s = styleOf(el);
    if (s.display === "none" || s.visibility === "hidden" || s.visibility === "collapse") return false;
    if (parseFloat(s.opacity || "1") === 0) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }

  function selectorOf(el: Element): string {
    const parts: string[] = [];
    let node: Element | null = el;
    let depth = 0;
    while (node && node.nodeType === 1 && depth < 5) {
      depth += 1;
      let part = node.tagName.toLowerCase();
      if (node.id) {
        try {
          part = `${part}#${CSS.escape(node.id)}`;
        } catch {
          part = `${part}#${node.id}`;
        }
        parts.unshift(part);
        break;
      }
      const testid = node.getAttribute("data-testid");
      if (testid) {
        parts.unshift(`${part}[data-testid="${testid}"]`);
        break;
      }
      const classes = Array.from(node.classList)
        .filter((c) => !/^(hover|focus|active|group|peer|dark|light)/.test(c))
        .slice(0, 2);
      if (classes.length) part += `.${classes.map((c) => (CSS.escape ? CSS.escape(c) : c)).join(".")}`;
      const parent: Element | null = node.parentElement;
      if (parent) {
        const sameTag = Array.from(parent.children).filter((c: Element) => c.tagName === node!.tagName);
        if (sameTag.length > 1) part += `:nth-of-type(${sameTag.indexOf(node) + 1})`;
      }
      parts.unshift(part);
      node = parent;
    }
    return parts.join(" > ").slice(0, 180);
  }

  function inHorizontalScroller(el: Element): boolean {
    let parent = el.parentElement;
    while (parent) {
      const s = styleOf(parent);
      if (/(auto|scroll)/.test(s.overflowX) && parent.scrollWidth > parent.clientWidth + 1) return true;
      parent = parent.parentElement;
    }
    return false;
  }

  function directText(el: Element): string {
    let text = "";
    for (const node of Array.from(el.childNodes)) {
      if (node.nodeType === 3) text += node.textContent ?? "";
    }
    return text.trim();
  }

  function describe(rect: DOMRectLike): Record<string, number> {
    return {
      x: Math.round(rect.x),
      y: Math.round(rect.y),
      width: Math.round(rect.width),
      height: Math.round(rect.height),
    };
  }
  type DOMRectLike = { x: number; y: number; width: number; height: number };

  // ── 1. The page itself ────────────────────────────────────────────────────
  const doc = document.documentElement;
  const overflowX = Math.round(doc.scrollWidth - doc.clientWidth);
  if (overflowX > 1 && !doc.closest("[data-quality-ignore]")) {
    push({
      check: "page-overflow-x",
      severity: "error",
      selector: "html",
      message: `the page scrolls sideways by ${overflowX}px`,
      detail: { overflowX, scrollWidth: doc.scrollWidth, clientWidth: doc.clientWidth },
    });
  }

  // Scope containers plus every interactive control inside them.
  const scoped = new Set<Element>();
  for (const el of Array.from(document.querySelectorAll(opts.scopes))) scoped.add(el);
  for (const el of Array.from(document.querySelectorAll(opts.interactive))) {
    if (el.closest(opts.scopes) || el.closest("body")) scoped.add(el);
  }
  const elements = Array.from(scoped).filter(isVisible);

  // ── 2. Off-screen content ────────────────────────────────────────────────
  for (const el of elements) {
    if (inHorizontalScroller(el)) continue;
    const r = el.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) continue;
    // A closed drawer is a whole off-canvas subtree, not content that escaped.
    // When the parent is entirely off the same side, this element is parked
    // there on purpose; only report an escape from an otherwise on-screen box.
    const parentRect = el.parentElement?.getBoundingClientRect();
    if (parentRect && (parentRect.right <= 0 || parentRect.left >= width)) continue;
    const pastRight = Math.round(r.right - width);
    const pastLeft = Math.round(-r.left);
    if (pastRight > 1 || pastLeft > 1) {
      push({
        check: "element-past-viewport",
        severity: "error",
        selector: selectorOf(el),
        message:
          pastRight > 1
            ? `extends ${pastRight}px past the right edge at ${width}px`
            : `starts ${pastLeft}px left of the viewport at ${width}px`,
        detail: { rect: describe(r), viewport: { width, height } },
      });
    }
  }

  // ── 3. Clipped text ──────────────────────────────────────────────────────
  for (const el of elements) {
    if (["INPUT", "TEXTAREA", "SELECT", "OPTION"].includes(el.tagName)) continue;
    const s = styleOf(el);
    if (s.overflowX !== "hidden" && s.overflowY !== "hidden") continue;
    const hasEllipsis = s.textOverflow === "ellipsis";
    const clamped = Boolean(s.webkitLineClamp && s.webkitLineClamp !== "none");
    if (hasEllipsis || clamped) continue;
    const text = directText(el);
    if (!text) continue;
    const dx = el.scrollWidth - el.clientWidth;
    const dy = el.scrollHeight - el.clientHeight;
    if (dx > 1 || dy > 1) {
      push({
        check: "clipped-text",
        severity: "warn",
        selector: selectorOf(el),
        message: `text is clipped by ${Math.max(dx, dy)}px without an ellipsis or line clamp`,
        detail: { dx, dy, text: text.slice(0, 80) },
      });
    }
  }

  // ── 4. A flex/grid child that escapes its parent ──────────────────────────
  for (const parent of Array.from(document.querySelectorAll(opts.scopes))) {
    if (!isVisible(parent)) continue;
    const ps = styleOf(parent);
    if (!/flex|grid/.test(ps.display)) continue;
    // Each axis is judged separately: a parent that scrolls vertically is
    // allowed to have content below its box.
    const scrollsX = ps.overflowX === "auto" || ps.overflowX === "scroll";
    const scrollsY = ps.overflowY === "auto" || ps.overflowY === "scroll";
    const pr = parent.getBoundingClientRect();
    for (const child of Array.from(parent.children)) {
      if (!isVisible(child)) continue;
      // An absolutely positioned child (menu, tooltip, popover) escapes its
      // parent on purpose. Only in-flow children are flex/grid blowout.
      const position = styleOf(child).position;
      if (position === "absolute" || position === "fixed") continue;
      const cr = child.getBoundingClientRect();
      if (cr.width < 2 || cr.height < 2) continue;
      const overRight = scrollsX ? 0 : Math.round(cr.right - pr.right);
      const overBottom = scrollsY ? 0 : Math.round(cr.bottom - pr.bottom);
      const overLeft = scrollsX ? 0 : Math.round(pr.left - cr.left);
      const overTop = scrollsY ? 0 : Math.round(pr.top - cr.top);
      if (overRight > 1 || overBottom > 1 || overLeft > 1 || overTop > 1) {
        push({
          check: "child-escapes-parent",
          severity: "error",
          selector: selectorOf(child),
          message: `overflows its ${ps.display} parent by ${Math.max(overRight, overBottom, overLeft, overTop)}px`,
          detail: { overRight, overBottom, overLeft, overTop, parent: selectorOf(parent) },
        });
      }
    }
  }

  // ── 5. Controls with no box ──────────────────────────────────────────────
  // `isVisible` requires a box, which would exclude the very defect this check
  // exists for. Ask whether the element is rendered at all, then measure it.
  const rendered = Array.from(document.querySelectorAll(opts.interactive)).filter((el) => {
    if (ignored(el)) return false;
    const check = (el as HTMLElement & { checkVisibility?: (opts?: object) => boolean }).checkVisibility;
    if (typeof check === "function") {
      return check.call(el, { checkOpacity: true, checkVisibilityCSS: true });
    }
    const s = styleOf(el);
    return s.display !== "none" && s.display !== "contents" && s.visibility !== "hidden";
  });
  const controls = Array.from(document.querySelectorAll(opts.interactive)).filter(isVisible);
  for (const el of rendered) {
    const r = el.getBoundingClientRect();
    if (r.width >= 2 && r.height >= 2) continue;
    // A closed <details> hides its content, but its <summary> stays rendered
    // and is the control that opens it. Skip only the hidden content.
    const closed = el.closest("details:not([open])");
    if (closed) {
      const summary = closed.querySelector(":scope > summary");
      if (!summary || !summary.contains(el)) continue;
    }
    // The sr-only pattern (1×1, clipped) is how a control is hidden from sight
    // while staying available to a screen reader. It is not a collapsed box.
    const cs = styleOf(el);
    const clipped =
      (cs.clip && cs.clip !== "auto" && !/^rect\(auto/.test(cs.clip)) ||
      (cs.clipPath && cs.clipPath !== "none");
    // Only the actual visually-hidden pattern (clip/clip-path) is exempt. A
    // 0×0 or 1×1 control with no clipping evidence is the collapsed control
    // this check exists to find.
    if (clipped) continue;
    push({
      check: "zero-size-control",
      severity: "error",
      selector: selectorOf(el),
      message: `renders at ${Math.round(r.width)}×${Math.round(r.height)}px`,
      detail: { rect: describe(r) },
    });
  }

  // ── 6. Touch targets (phone widths only) ──────────────────────────────────
  if (PHONE && TAP_MIN > 0) {
    for (const el of controls) {
      const s = styleOf(el);
      // A link inside a sentence is text, not a tap target with its own box.
      if (el.tagName === "A" && s.display === "inline") continue;
      const r = el.getBoundingClientRect();
      if (r.width >= TAP_MIN && r.height >= TAP_MIN) continue;
      push({
        check: "touch-target-small",
        severity: "warn",
        selector: selectorOf(el),
        message: `${Math.round(r.width)}×${Math.round(r.height)}px is below the ${TAP_MIN}px minimum at ${width}px`,
        detail: { rect: describe(r), minimum: TAP_MIN },
      });
    }
  }

  // ── 7. Controls hidden behind something else ──────────────────────────────
  for (const el of controls) {
    const r = el.getBoundingClientRect();
    if (r.width < 8 || r.height < 8) continue;
    if (styleOf(el).pointerEvents === "none") continue;
    const cx = r.left + r.width / 2;
    const cy = r.top + r.height / 2;
    if (cx < 0 || cy < 0 || cx > width || cy > height) continue;
    const hit = document.elementFromPoint(cx, cy);
    if (!hit || hit === el || el.contains(hit) || hit.contains(el)) continue;
    push({
      check: "occluded-control",
      severity: "warn",
      selector: selectorOf(el),
      message: `its centre is covered by ${selectorOf(hit)}`,
      detail: { rect: describe(r), coveredBy: selectorOf(hit) },
    });
  }

  // ── 8. Interactive siblings sharing space ─────────────────────────────────
  for (const parent of Array.from(document.querySelectorAll(opts.scopes))) {
    if (!isVisible(parent)) continue;
    const kids = Array.from(parent.querySelectorAll(opts.interactive))
      .filter((el) => isVisible(el) && el.parentElement === parent)
      .slice(0, 60);
    for (let i = 0; i < kids.length; i += 1) {
      for (let j = i + 1; j < kids.length; j += 1) {
        const a = kids[i]!.getBoundingClientRect();
        const b = kids[j]!.getBoundingClientRect();
        const dx = Math.min(a.right, b.right) - Math.max(a.left, b.left);
        const dy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
        if (dx > 4 && dy > 4) {
          push({
            check: "overlapping-siblings",
            severity: "warn",
            selector: `${selectorOf(kids[i]!)} + ${selectorOf(kids[j]!)}`,
            message: `two controls overlap by ${Math.round(dx)}×${Math.round(dy)}px`,
            detail: { overlap: { dx: Math.round(dx), dy: Math.round(dy) } },
          });
        }
      }
    }
  }

  return out;
}

export const LAYOUT_VIEWPORTS: Viewport[] = [
  { width: 1440, height: 900 },
  { width: 1280, height: 800 },
  { width: 1024, height: 768 },
  { width: 768, height: 1024 },
  { width: 640, height: 420 },
  { width: 390, height: 844 },
];

export function viewportKey(v: Viewport): string {
  return `${v.width}x${v.height}`;
}
