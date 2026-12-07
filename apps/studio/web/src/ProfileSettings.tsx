import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { ExternalLink } from "lucide-react";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { useAuth } from "./auth/AuthBoundary";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { Button } from "./components/ui/button";
import { Input } from "./components/ui/input";
import { toast } from "./components/ui/sonner";
import { PRODUCT_NAME } from "./product-name.mjs";
import { MAX_DISPLAY_NAME_CHARS, safeAccountProfileUrl, validateDisplayName } from "./profile-validation.mjs";

export function ProfileSettings() {
  const { session, refresh } = useAuth();
  const [name, setName] = useState(session.user.name);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const lastSessionName = useRef(session.user.name);
  const alive = useRef(true);
  const id = useId();
  const inputId = `${id}-display-name`;
  const errorId = `${id}-display-name-error`;

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  useEffect(() => {
    if (session.user.name !== lastSessionName.current) {
      setName(current => (current.trim() === lastSessionName.current.trim() ? session.user.name : current));
      lastSessionName.current = session.user.name;
    }
  }, [session.user.name]);

  const trimmed = name.trim();
  const unchanged = trimmed === session.user.name.trim();
  const inlineError = error || (trimmed ? validateDisplayName(name) ?? "" : "");
  const canSave = !busy && Boolean(trimmed) && !unchanged && !validateDisplayName(name);
  const accountSiteProfileUrl = safeAccountProfileUrl(session.accountSiteProfileUrl);
  const hostedAccount = Boolean(session.hostedAccount || accountSiteProfileUrl);

  async function save(event: FormEvent) {
    event.preventDefault();
    const validationError = validateDisplayName(name);
    if (validationError) {
      setError(validationError);
      return;
    }
    if (busy || unchanged) return;
    setBusy(true);
    setError("");
    try {
      const updated = await request<{ name: string }>("/api/v1/identity/me/profile", {
        method: "PATCH",
        body: JSON.stringify({ name: trimmed }),
      });
      await refresh();
      if (!alive.current) return;
      lastSessionName.current = updated.name;
      setName(updated.name);
      toast.success("Display name saved.", { id: "settings:profile" });
    } catch (failure) {
      if (alive.current) {
        setError(userMessage(failure, "Your display name couldn’t be saved. Try again."));
      }
    } finally {
      if (alive.current) setBusy(false);
    }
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
                    maxLength={MAX_DISPLAY_NAME_CHARS + 1}
                    autoComplete="name"
                    disabled={busy}
                    aria-invalid={inlineError ? true : undefined}
                    aria-describedby={inlineError ? errorId : undefined}
                    onChange={event => {
                      setName(event.target.value);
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
                  {session.user.email || "No email address"}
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
