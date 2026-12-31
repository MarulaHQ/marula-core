"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";

const TABS = [
  { href: "/automations", label: "Workflows" },
  { href: "/automations/templates", label: "Templates & examples" },
  { href: "/automations/runs", label: "Runs" },
  { href: "/automations/tasks", label: "My tasks" },
];

/** Shared tab row for the unified Workflow Studio surfaces (issue 539). */
export function WorkflowStudioNav() {
  const pathname = usePathname();
  return (
    <nav aria-label="Workflow studio" style={{ display: "flex", gap: 16, alignItems: "center", flexWrap: "wrap" }}>
      {TABS.map((tab) => {
        const active =
          tab.href === "/automations"
            ? pathname === "/automations" || pathname?.startsWith("/automations/canvas")
            : pathname?.startsWith(tab.href);
        return (
          <Link
            key={tab.href}
            href={tab.href}
            aria-current={active ? "page" : undefined}
            style={{
              fontSize: 13,
              fontWeight: active ? 600 : 500,
              color: active ? "var(--m-text)" : "var(--m-text-secondary)",
              padding: "10px 2px",
              borderBottom: active ? "2px solid var(--m-primary)" : "2px solid transparent",
              textDecoration: "none",
            }}
          >
            {tab.label}
          </Link>
        );
      })}
    </nav>
  );
}
