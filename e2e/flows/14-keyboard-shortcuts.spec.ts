// Flow 14 — keyboard shortcuts (Wave 29 lane 1 `p29-keyboard-shortcuts`).
//
// The hold-Alt overlay (render while held, dismiss on release, per-surface
// inventory), the ?-cheat sheet (full registry), and the core command
// paths (nav jumps, palette, new-record click parity).
import { expect, test } from "../helpers/harness";
import { authedFetch } from "../helpers/api";

test("hold-Alt overlay renders while held and dismisses on release @surface:keyboard", async ({ authedPage }) => {
  await authedPage.goto("/tickets");
  await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();

  const overlay = authedPage.getByTestId("shortcut-overlay");
  await expect(overlay).toHaveCount(0);
  await authedPage.keyboard.down("Alt");
  await expect(overlay).toBeVisible();
  // Rows carry typed labels + keys + scope badges.
  await expect(authedPage.getByTestId("shortcut-overlay-rows")).toContainText("Search & commands");
  await expect(authedPage.getByTestId("shortcut-overlay-rows")).toContainText("Go to Clients");
  await authedPage.keyboard.up("Alt");
  await expect(overlay).toHaveCount(0);
});

test("overlay inventory changes with the surface (new rows on /clients, none on /reports) @surface:keyboard", async ({
  authedPage,
}) => {
  await authedPage.goto("/clients");
  await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();
  await authedPage.keyboard.down("Alt");
  await expect(authedPage.getByTestId("shortcut-overlay")).toBeVisible();
  await expect(authedPage.getByTestId("shortcut-overlay")).toContainText("New client");
  await authedPage.keyboard.up("Alt");
  await expect(authedPage.getByTestId("shortcut-overlay")).toHaveCount(0);

  await authedPage.goto("/reports");
  await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();
  await authedPage.keyboard.down("Alt");
  await expect(authedPage.getByTestId("shortcut-overlay")).toBeVisible();
  await expect(authedPage.getByTestId("shortcut-overlay")).not.toContainText("New client");
  await authedPage.keyboard.up("Alt");
});

test("? opens the full cheat-sheet dialog; Escape closes @surface:keyboard", async ({ authedPage }) => {
  await authedPage.goto("/tickets");
  await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();
  await authedPage.keyboard.press("?");
  await expect(authedPage.getByTestId("shortcut-cheatsheet")).toBeVisible();
  // The full registry: global commands AND per-surface commands listed.
  await expect(authedPage.getByTestId("shortcut-cheatsheet")).toContainText("New client");
  await expect(authedPage.getByTestId("shortcut-cheatsheet")).toContainText("Copy link");
  await expect(authedPage.getByTestId("shortcut-cheatsheet")).toContainText("Search & commands");
  await authedPage.keyboard.press("Escape");
  await expect(authedPage.getByTestId("shortcut-cheatsheet")).toHaveCount(0);
});

test("nav jump Alt+1 and Alt+2 follow the rail order @surface:keyboard", async ({ authedPage }) => {
  await authedPage.goto("/tickets");
  await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();
  await authedPage.keyboard.press("Alt+2");
  await expect(authedPage).toHaveURL(/\/clients(\?.*)?$/);
  await authedPage.keyboard.press("Alt+1");
  await expect(authedPage).toHaveURL(/\/tickets(\?.*)?$/);
});

test("palette chord Cmd/Ctrl+K opens the unified search overlay @surface:keyboard", async ({ authedPage }) => {
  await authedPage.goto("/tickets");
  await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();
  await authedPage.keyboard.press("ControlOrMeta+k");
  // K01 changed what the chord does: the palette opens over the page instead
  // of navigating to /search. The full-page surface is still reachable from
  // the palette's footer, so both halves of the old expectation are covered.
  const palette = authedPage.getByRole("dialog");
  await expect(palette.getByRole("combobox")).toBeVisible({ timeout: 10_000 });
  await palette.getByRole("link", { name: "Full search page" }).click();
  await expect(authedPage).toHaveURL(/\/search(\?.*)?$/);
});

test("Alt+N on /clients opens the new-client dialog exactly like the button @surface:keyboard @surface:sweep", async ({ authedPage }) => {
  await authedPage.goto("/clients");
  await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();
  // The create control must exist before the chord can click it — the
  // "no command does what a click cannot" rule in test form. `new-record` is
  // the registry's shared click-parity target (lib/commands/registry.ts:24),
  // so the chord and the button reach the SAME dialog.
  await expect(authedPage.getByTestId("new-record")).toBeAttached();
  await authedPage.keyboard.press("Alt+n");
  const dialog = authedPage.getByRole("dialog");
  await expect(dialog).toBeVisible({ timeout: 10_000 });
  await expect(dialog.getByText("New client", { exact: true })).toBeVisible();
});

test("all_off profile silences chords and the overlay; ? reference still works @surface:keyboard", async ({
  authedPage,
  ownerTokens,
}) => {
  const fetcher = authedFetch(ownerTokens.access_token);
  await fetcher("/settings/user", { method: "PUT", body: { key: "shortcuts.profile", value: "all_off" } });

  try {
    await authedPage.goto("/tickets");
    await expect(authedPage.getByTestId("top-bar")).toBeVisible({ timeout: 30_000 });
  // The profile read settles before any chord expectation.
  await expect(authedPage.getByTestId("shortcut-profile-ready")).toBeAttached();
    // The profile read settles before any chord expectation.
    await expect(authedPage.getByTestId("shortcut-profile-ready")).toHaveAttribute("data-profile", "all_off");
    await authedPage.keyboard.down("Alt");
    await expect(authedPage.getByTestId("shortcut-overlay")).toHaveCount(0);
    await authedPage.keyboard.up("Alt");
    // Nav chords are off too.
    await authedPage.keyboard.press("Alt+2");
    await expect(authedPage).not.toHaveURL(/\/clients(?!\/)/);
    // The cheat sheet stays reachable — read-only reference.
    await authedPage.keyboard.press("?");
    await expect(authedPage.getByTestId("shortcut-cheatsheet")).toBeVisible();
    await authedPage.keyboard.press("Escape");
  } finally {
    await fetcher("/settings/user", { method: "PUT", body: { key: "shortcuts.profile", value: "default" } });
  }
});
