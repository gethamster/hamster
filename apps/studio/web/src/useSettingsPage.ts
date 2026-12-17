import { useQuery, useQueryClient } from "@tanstack/react-query";
import { request } from "./api";
import { useAuth } from "./auth/AuthBoundary";
import { settingsQueryKey } from "./workspace-query-keys.mjs";

type Scope = "personal" | "instance" | "organization" | "project";
type SafeValue = null | string | boolean | { present: boolean };
type ValueKind =
  | { type: "text"; maxChars?: number }
  | { type: "address"; maxBytes: number }
  | { type: "choice"; options: string[] }
  | { type: "boolean" | "secret" };

export type SettingEntry = {
  scope: Scope;
  key: string;
  label: string;
  validValues: ValueKind;
} & (
  | { state: "readable" | "changeable"; value: SafeValue }
  | { state: "needs_person"; value: SafeValue; reason: string; url: string }
  | { state: "name_only"; value?: never; reason: string }
);

type SettingsPage = { entries: SettingEntry[] };

export function useSettingsPage(scope: Scope, target: string, page: string) {
  const { session } = useAuth();
  const queryClient = useQueryClient();
  const queryKey = settingsQueryKey("", "", session.user.id, "settings-page", scope, target, page);
  const route = [scope, target, page].map(encodeURIComponent).join("/");
  const query = useQuery({
    queryKey,
    queryFn: ({ signal }) => request<SettingsPage>(`/api/v1/settings/${route}`, { signal }),
  });
  const replaceValue = async (key: string, value: SafeValue) => {
    await queryClient.cancelQueries({ queryKey, exact: true });
    queryClient.setQueryData<SettingsPage>(queryKey, (current) => current && ({
      entries: current.entries.map(entry => entry.key === key && entry.state !== "name_only"
        ? { ...entry, value }
        : entry),
    }));
  };

  return { query, replaceValue };
}
