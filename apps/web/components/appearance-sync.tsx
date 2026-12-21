"use client";
/**
 * AppearanceSync — Wave 24, extended by Wave 41 lane 2b: applies the
 * account's saved appearance.
 *
 * Three settings ride one request, because they live in one row set and a
 * second fetch would be a second round trip for nothing:
 *
 * 1. `appearance.mode` — the account-saved light/dark mode.
 * 2. `appearance.theme_override` / `appearance.theme` — the effective preset,
 *    user→org precedence, mirroring the sticky ai_model_picks shape. The org
 *    value may name an installed theme pack (`pack:<slug>`), in which case the
 *    pack's coerced manifest is applied as inline styles.
 * 3. `appearance.density` — the D7 step, written to `data-density` so
 *    tokens.css moves every control that reads the density tokens.
 *
 * Non-purpose: light/dark MODE's instant toggle (the pre-paint bootstrap
 * applies the stored value before first paint; this re-applies the ACCOUNT
 * value at session start, after the device toggle has had its say), theme-pack
 * distribution (ADR 0009), and any component styling — tokens.css reacts to
 * the attributes on its own.
 *
 * Every path here is fallible and none of them is allowed to break
 * rendering. An unknown mode, preset or step leaves the Marula baseline in
 * place: the theme-token schema can restyle surfaces and nothing else, and a
 * density step the ladder does not define has no token block to fall back
 * from beyond `comfortable`.
 */
import { useEffect, useRef } from "react";
import { applyPackStyles, setThemePreset } from "@marula-core/ui";
import type { Theme } from "@marula-core/ui";
import { applyTheme, applyDensity, isDensity, DEFAULT_DENSITY } from "@marula-core/ui";
import { api, useAuth } from "../lib/api";

function settingValue(
  rows: { key: string; value: unknown }[] | undefined,
  key: string,
): string | null {
  const row = (rows ?? []).find((v) => v.key === key);
  return typeof row?.value === "string" ? row.value : null;
}

export function AppearanceSync(): null {
  const auth = useAuth();
  const bootstrap = auth.bootstrap;
  // The account mode is a session-start policy, not a value to re-stamp on
  // every bootstrap refresh: a timezone save or counter refresh replaces
  // `bootstrap`, but must not undo a device theme toggle that shares the same
  // session. Apply once per session and again only when the saved mode moves.
  const appliedMode = useRef<{ session: string; saved: "light" | "dark" | null } | null>(null);
  useEffect(() => {
    if (auth.status !== "authed") {
      appliedMode.current = null;
      return;
    }
    let cancelled = false;
    void (async () => {
      try {
        let userValues: { key: string; value: unknown }[] | undefined;
        let orgValues: { key: string; value: unknown }[] | undefined;
        if (bootstrap !== null) {
          // The shell snapshot already carries both effective settings sets;
          // a cold load needs no extra settings requests to paint the mode,
          // density and preset.
          userValues = bootstrap.user_settings;
          orgValues = bootstrap.org_settings;
        } else {
          const [userRes, orgRes] = await Promise.all([
            api.api.GET("/api/v1/settings/user"),
            api.api.GET("/api/v1/settings/org"),
          ]);
          userValues = userRes.data ?? [];
          orgValues = orgRes.data ?? [];
        }
        if (cancelled) return;
        // Account-saved mode re-applies across devices at session start
        // (device toggle keeps instant local persistence).
        const rawMode = settingValue(userValues, "appearance.mode");
        const savedMode: "light" | "dark" | null =
          rawMode === "light" || rawMode === "dark" ? rawMode : null;
        const session = auth.me?.user_id ?? "";
        const applied = appliedMode.current;
        if (applied === null || applied.session !== session || applied.saved !== savedMode) {
          if (savedMode !== null) applyTheme(savedMode as Theme);
          appliedMode.current = { session, saved: savedMode };
        }
        // D7: the account's density step. An unknown value falls back to the
        // Marula default rather than being written through — a step the
        // ladder does not define would leave every control on whatever
        // tokens.css last resolved.
        const savedDensity = settingValue(userValues, "appearance.density");
        applyDensity(isDensity(savedDensity) ? savedDensity : DEFAULT_DENSITY);
        // user → org precedence for the preset.
        const override = settingValue(userValues, "appearance.theme_override");
        const orgTheme = settingValue(orgValues, "appearance.theme");
        const preset = override && override !== "org_default" ? override : orgTheme;
        if (!preset || preset === "org_default") return setThemePreset(null);
        if (preset.startsWith("pack:")) {
          const slug = preset.slice("pack:".length);
          // Off-schema presets can never exist (typed enumeration), so the
          // else branch needs no validation; packs verify against the
          // INSTALLED list and fall back to the baseline otherwise.
          const packs = await api.api.GET("/api/v1/plugins/distribution/theme-packs", {});
          if (cancelled) return;
          const pack = (packs.data?.packs ?? []).find((p) => p.slug === slug);
          if (!pack) return setThemePreset(null);
          const manifest = pack.manifest as {
            light?: Record<string, string>;
            dark?: Record<string, string>;
          };
          applyPackStyles({ slug: pack.slug, light: manifest.light ?? {}, dark: manifest.dark ?? {} });
          setThemePreset(pack.slug);
        } else {
          setThemePreset(preset);
        }
      } catch {
        // Sync failure never breaks rendering — the Marula baseline stands.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [auth.status, auth.me?.user_id, bootstrap]);
  return null;
}
