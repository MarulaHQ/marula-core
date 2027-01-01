"use client";
/**
 * The dashboard "Describe it" door. The reports entry keeps its single-report
 * panel; this one hosts the multi-card proposal and lands accepted cards on
 * the current dashboard through the existing definition and setting routes.
 */
import { Button, Dialog, DialogContent, DialogTrigger } from "@marula-core/ui";
import { useState } from "react";
import type { CreatedDashboardCard, DashboardAcceptMode } from "../../lib/dashboard-authoring";
import type { components } from "@marula-core/sdk";
import type { CardVocabulary, WidgetPlacement } from "../../lib/dashboards";
import {
  DashboardDraftPanel,
  type DashboardDraftRecovery,
} from "./dashboard-draft-panel";

export interface DescribeDashboardEntryProps {
  vocabulary: CardVocabulary;
  builderCatalog?: components["schemas"]["CatalogView"][] | null;
  currentPlacementCount: number;
  onAccepted: (result: {
    cards: CreatedDashboardCard[];
    placements: WidgetPlacement[];
    mode: DashboardAcceptMode;
  }) => void;
  onOpenReports?: () => void;
  disabled?: boolean;
  disabledReason?: string;
  testId?: string;
}

export function DescribeDashboardEntry({
  vocabulary,
  builderCatalog = null,
  currentPlacementCount,
  onAccepted,
  onOpenReports,
  disabled = false,
  disabledReason,
  testId = "dashboard-describe-entry",
}: DescribeDashboardEntryProps): React.JSX.Element {
  const [open, setOpen] = useState(false);
  const [run, setRun] = useState(0);
  const [recovery, setRecovery] = useState<DashboardDraftRecovery | null>(null);

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (next) setRun((value) => value + 1);
      }}
    >
      <DialogTrigger asChild>
        <Button
          variant="secondary"
          size="sm"
          data-testid={testId}
          disabled={disabled}
          title={disabled ? disabledReason : undefined}
        >
          Describe a dashboard
        </Button>
      </DialogTrigger>
      <DialogContent
        title="Describe a dashboard"
        description="Say what the dashboard should show. The draft is checked card by card against the same registry and real data path the builders use, and nothing is stored until you accept it."
        width={1040}
      >
        <div className="max-h-[min(78vh,760px)] overflow-y-auto p-4">
          <DashboardDraftPanel
            key={run}
            vocabulary={vocabulary}
            builderCatalog={builderCatalog}
            currentPlacementCount={currentPlacementCount}
            onAccepted={onAccepted}
            initialRecovery={recovery}
            onRecoveryChange={setRecovery}
            onOpenDashboard={() => setOpen(false)}
            onOpenReports={
              onOpenReports === undefined
                ? undefined
                : () => {
                    setOpen(false);
                    onOpenReports();
                  }
            }
          />
        </div>
      </DialogContent>
    </Dialog>
  );
}
