import { useId, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { DividedList } from "./components/DividedList";
import { LoadingPulse } from "./components/LoadingPulse";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { Switch } from "./components/ui/switch";
import { toast } from "./components/ui/sonner";
import { runAction } from "./run-action";

type ExternalSharingSetting = {
  orgId: string;
  enabled: boolean;
  canManage: boolean;
};

export function ExternalPrototypeSharingSettings({ orgId }: { orgId: string }) {
  const switchId = useId();
  const queryClient = useQueryClient();
  const [busy, setBusy] = useState(false);
  const path = `/api/v1/admin/organizations/${encodeURIComponent(orgId)}/media/external-sharing`;
  const queryKey = ["org-external-prototype-sharing", orgId] as const;

  const query = useQuery<ExternalSharingSetting>({
    queryKey,
    retry: false,
    queryFn: ({ signal }) => request<ExternalSharingSetting>(path, { signal }),
  });

  async function toggle(next: boolean) {
    if (busy || !query.data?.canManage) return;
    setBusy(true);
    try {
      const outcome = await runAction(
        async () => {
          const updated = await request<ExternalSharingSetting>(path, {
            method: "PUT",
            body: JSON.stringify({ enabled: next }),
          });
          queryClient.setQueryData(queryKey, updated);
        },
        {
          toastId: "org:external-prototype-sharing",
          describe: (failure) =>
            userMessage(
              failure,
              "External prototype sharing could not be updated. Refresh the page.",
            ),
        },
      );
      if (outcome === "ok") {
        toast.success(
          next
            ? "External prototype share links enabled."
            : "External prototype share links disabled. Active links are invalidated.",
          { id: "org:external-prototype-sharing" },
        );
      }
    } finally {
      setBusy(false);
    }
  }

  return (
    <SettingsSection
      label="External prototype share links"
      description="All prototypes are private to your workspace by default. To create a publicly shareable link, the prototype's creator must explicitly opt in per prototype (7 days by default, 1–30 days, revocable anytime)."
    >
      {query.isLoading && <LoadingPulse label="Loading external sharing setting…" />}
      {query.error && !query.data && (
        <p role="alert" className="px-(--card-inset) text-sm text-destructive">
          {userMessage(
            query.error,
            "External prototype sharing setting could not be loaded.",
          )}
        </p>
      )}
      {query.data && (
        <DividedList as="div" card>
          <SettingsRow
            htmlFor={switchId}
            controlLayout="inline"
            label="Allow publicly shareable prototype links"
            description="Organization admin kill-switch. Turning this off blocks all new publicly shareable links and immediately invalidates every active external share link in this organization."
            control={
              <Switch
                id={switchId}
                checked={query.data.enabled}
                disabled={busy || !query.data.canManage}
                onCheckedChange={(checked) => void toggle(checked)}
              />
            }
          />
        </DividedList>
      )}
    </SettingsSection>
  );
}
