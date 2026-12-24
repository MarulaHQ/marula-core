"use client";

// One org-scoped weight unit per mounted surface. The registry default is `g`
// and the server always resolves reads/writes to canonical nanograms, so the
// unit only governs labels and entry; a failed settings read stays on `g`
// rather than blocking the page.

import { useEffect, useState } from "react";
import { api } from "./api";
import { DEFAULT_MASS_UNIT, weightUnitFromSettings, type WeightUnit } from "./mass";

export function useOrgWeightUnit(active = true): WeightUnit {
  const [unit, setUnit] = useState<WeightUnit>(DEFAULT_MASS_UNIT);
  useEffect(() => {
    if (!active) return;
    let live = true;
    void (async () => {
      try {
        const res = await api.api.GET("/api/v1/settings/org");
        if (live && res.data !== undefined) setUnit(weightUnitFromSettings(res.data));
      } catch {
        // The default is the honest fallback; every value stays canonical.
      }
    })();
    return () => {
      live = false;
    };
  }, [active]);
  return unit;
}
