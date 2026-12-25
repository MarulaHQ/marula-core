"use client";

// One org-scoped weight unit per mounted surface. The registry default is `g`
// and the server always resolves reads/writes to canonical nanograms, so the
// unit only governs labels and entry. Entry surfaces wait for this read (or
// use the unit already carried by a server MassView) and surface a failed read
// instead of silently treating kg/lb values as grams.

import { useEffect, useState } from "react";
import { api } from "./api";
import { DEFAULT_MASS_UNIT, weightUnitFromSettings, type WeightUnit } from "./mass";

export type OrgWeightUnitStatus = "loading" | "ready" | "error";

export interface OrgWeightUnitState {
  unit: WeightUnit;
  status: OrgWeightUnitStatus;
}

export function useOrgWeightUnit(active = true): OrgWeightUnitState {
  const [state, setState] = useState<OrgWeightUnitState>({
    unit: DEFAULT_MASS_UNIT,
    status: "loading",
  });
  useEffect(() => {
    if (!active) {
      setState({ unit: DEFAULT_MASS_UNIT, status: "loading" });
      return;
    }
    let live = true;
    setState((cur) =>
      cur.status === "ready" ? cur : { unit: DEFAULT_MASS_UNIT, status: "loading" },
    );
    void (async () => {
      try {
        const res = await api.api.GET("/api/v1/settings/org");
        if (!live) return;
        if (res.data === undefined) {
          setState({ unit: DEFAULT_MASS_UNIT, status: "error" });
          return;
        }
        setState({ unit: weightUnitFromSettings(res.data), status: "ready" });
      } catch {
        if (live) setState({ unit: DEFAULT_MASS_UNIT, status: "error" });
      }
    })();
    return () => {
      live = false;
    };
  }, [active]);
  return state;
}
