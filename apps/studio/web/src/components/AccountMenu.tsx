import { useState } from "react";
import { Menu } from "@base-ui/react/menu";
import { Check, LogOut, Settings } from "lucide-react";
import { useAuth } from "../auth/AuthBoundary";
import { Button } from "./ui/button";
import { ActionMenuContent } from "./ActionMenuContent";
import { initials as initialsOf } from "../initials.mjs";
import "./account-menu.css";
import { userMessage } from "../api-errors.mjs";
import { runAction } from "../run-action";

export function AccountMenu({ orgId, onOrganizationChange, onSettings }: {
  orgId: string;
  onOrganizationChange: (id: string) => void;
  onSettings: () => void;
}) {
  const { session, logout } = useAuth();
  const [open, setOpen] = useState(false);
  const [pending, setPending] = useState(false);
  const name = session.user.name || session.user.email || "Account";
  const initials = initialsOf(name);

  // A failure toasts under the id the other sign-out buttons use, with the menu left open to try again.
  // Signing out again is safe, so an outcome that may have gone through is told like any failure.
  async function signOut() {
    setPending(true);
    const signedOut = await runAction(logout, {
      toastId: "auth:sign-out",
      describe: failure => userMessage(failure, "Could not sign out. Try again."),
    });
    if (!signedOut) setPending(false);
  }

  return <div className="account-menu-anchor">
    <Menu.Root open={open} onOpenChange={next => { if (!pending) setOpen(next); }}>
      <Menu.Trigger render={<Button variant="ghost" size="icon" className="account-menu-trigger" />}
        aria-label={`Account menu for ${name}`} title={name}>
        <span className="account-avatar" aria-hidden="true">{initials}</span>
      </Menu.Trigger>
      <ActionMenuContent label="Account" className="account-menu">
        <div className="account-menu-identity">
          <strong>{name}</strong>
          {session.user.email && <span>{session.user.email}</span>}
        </div>
        {session.organizations.length > 1 && <>
          <Menu.Separator className="action-menu-separator" />
          <Menu.RadioGroup aria-label="Organization" value={orgId} disabled={pending}
            onValueChange={id => { if (id !== orgId) onOrganizationChange(id); }}>
            {session.organizations.map(org => <Menu.RadioItem key={org.id} value={org.id}
              className="action-menu-item" closeOnClick>
              <span className="overlay-item-check">
                <Menu.RadioItemIndicator><Check size={16} aria-hidden="true" /></Menu.RadioItemIndicator>
              </span>
              <span className="overlay-item-label">{org.name}</span>
            </Menu.RadioItem>)}
          </Menu.RadioGroup>
        </>}
        <Menu.Separator className="action-menu-separator" />
        <Menu.Item className="action-menu-item" disabled={pending} onClick={onSettings}>
          <Settings size={16} aria-hidden="true" />Settings
        </Menu.Item>
        <Menu.Item className="action-menu-item" disabled={pending} closeOnClick={false} onClick={() => void signOut()}>
          <LogOut size={16} aria-hidden="true" />{pending ? "Signing out…" : "Sign out"}
        </Menu.Item>
      </ActionMenuContent>
    </Menu.Root>
  </div>;
}
