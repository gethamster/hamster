import { useId, useRef, useState, type FormEvent } from "react";
import { ExternalLink } from "lucide-react";
import { request } from "./api";
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { useAuth } from "./auth/AuthBoundary";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { Button } from "./components/ui/button";
import { Input } from "./components/ui/input";
import { toast } from "./components/ui/sonner";
import { useMountEffect } from "./hooks/useMountEffect";
import { useSettingsPage } from "./useSettingsPage";
import { PRODUCT_NAME } from "./product-name.mjs";
import { safeAccountProfileUrl, validateDisplayName } from "./profile-validation.mjs";

const profilePath = "/api/v1/identity/me/profile";
export function ProfileSettings() {
  const { session, refresh } = useAuth();
  const { query: profile, replaceValue } = useSettingsPage("personal", "me", "profile");
  const [draft, setDraft] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const alive = useRef(true);
  const id = useId();
  const inputId = `${id}-display-name`;
  const errorId = `${id}-display-name-error`;

  useMountEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  });

  const refused = profile.isError && isAccessRefusal(profile.error);
  const entries = profile.data?.entries;
  const setting = entries?.find(entry => entry.key === "profile/display-name");
  const current = typeof setting?.value === "string" ? setting.value : session.user.name;
  const name = draft ?? current;
  const trimmed = name.trim();
  const maxChars = setting?.validValues.type === "text" ? setting.validValues.maxChars : undefined;
  const validationError = validateDisplayName(name, maxChars);
  const unchanged = trimmed === current.trim();
  const writable = entries ? setting?.state === "changeable" : true;
  const inlineError = error || (trimmed ? validationError ?? "" : "");
  const canSave = writable && !busy && Boolean(trimmed) && !unchanged && !validationError;
  const emailSetting = entries?.find(entry => entry.key === "profile/email");
  const email = emailSetting ? emailSetting.value : session.user.email;
  const accountSiteProfileUrl = safeAccountProfileUrl(session.accountSiteProfileUrl);
  const hostedAccount = Boolean(session.hostedAccount || accountSiteProfileUrl);

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!writable || busy || unchanged) return;
    if (validationError) {
      setError(validationError);
      return;
    }
    setBusy(true);
    setError("");
    try {
      const updated = await request<{ name: string }>(profilePath, {
        method: "PATCH",
        body: JSON.stringify({ name: trimmed }),
      });
      await replaceValue("profile/display-name", updated.name);
      await refresh();
      if (!alive.current) return;
      setDraft(null);
      toast.success("Display name saved.", { id: "settings:profile" });
    } catch (failure) {
      if (alive.current) {
        setError(userMessage(failure, "Your display name couldn’t be saved. Try again."));
      }
    } finally {
      if (alive.current) setBusy(false);
    }
  }

  if (refused) {
    return (
      <section className="grid w-full min-w-0 gap-6">
        <PanelContentHeader title="Profile" />
        <p role="alert" className="text-sm text-destructive">{userMessage(profile.error)}</p>
      </section>
    );
  }

  return (
    <section className="grid w-full min-w-0 gap-6">
      <PanelContentHeader title="Profile" />
      <SettingsSection>
        <form onSubmit={save} noValidate>
          <DividedList as="div" card>
            <SettingsRow
              label="Display name"
              description={
                hostedAccount
                  ? "Shown across threads, comments, and commits in this workspace."
                  : "Shown across threads, comments, and commits."
              }
              htmlFor={inputId}
              control={
                <div className="flex w-full min-w-0 flex-wrap items-center justify-end gap-2 sm:w-auto sm:flex-nowrap">
                  <Input
                    id={inputId}
                    name="displayName"
                    type="text"
                    value={name}
                    maxLength={maxChars === undefined ? undefined : maxChars + 1}
                    autoComplete="name"
                    disabled={busy || !writable}
                    aria-invalid={inlineError ? true : undefined}
                    aria-describedby={inlineError ? errorId : undefined}
                    onChange={event => {
                      setDraft(event.target.value);
                      if (error) setError("");
                    }}
                    className="w-full min-w-0 sm:w-64"
                  />
                  <Button type="submit" size="sm" disabled={!canSave}>
                    {busy ? "Saving…" : "Save"}
                  </Button>
                </div>
              }
            >
              {inlineError && (
                <p id={errorId} role="alert" className="text-sm text-destructive">
                  {inlineError}
                </p>
              )}
            </SettingsRow>
            <SettingsRow
              label="Email"
              control={
                <span className="text-sm text-muted-foreground">
                  {(typeof email === "string" && email) || "No email address"}
                </span>
              }
            />
            {hostedAccount && (
              <SettingsRow
                label={`${PRODUCT_NAME} account`}
                description={`Your sign-in name and account emails are managed on your ${PRODUCT_NAME} account.`}
                control={
                  accountSiteProfileUrl ? (
                    <Button
                      variant="outline"
                      size="sm"
                      nativeButton={false}
                      render={<a href={accountSiteProfileUrl} target="_blank" rel="noopener noreferrer" />}
                    >
                      Manage account
                      <ExternalLink aria-hidden="true" />
                    </Button>
                  ) : undefined
                }
              />
            )}
          </DividedList>
        </form>
      </SettingsSection>
    </section>
  );
}
