import { useState } from "react";
import { LogOut, Settings } from "lucide-react";
import { useAuth } from "../auth/AuthBoundary";
import { Avatar, AvatarFallback } from "./ui/avatar";
import { Button } from "./ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuLabel, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSeparator, DropdownMenuTrigger } from "./ui/dropdown-menu";
import { initials as initialsOf } from "../initials.mjs";
import { signOut } from "../auth/sign-out";

/** Menu rows: the sidebar's 32px row height and 8px inline padding, so the identity text and every row share one edge. */
const row = "min-h-(--height-control) gap-2 px-2";

export function AccountMenu({ orgId, onOrganizationChange, onSettings }: {
  orgId: string;
  onOrganizationChange: (id: string) => void;
  onSettings: () => void;
}) {
  const { session, logout } = useAuth();
  const [open, setOpen] = useState(false);
  const [pending, setPending] = useState(false);
  const name = session.user.name || session.user.email || "Account";

  // A failed sign-out leaves the menu open to try again.
  async function leave() {
    setPending(true);
    if (!await signOut(logout)) setPending(false);
  }

  return <div className="mt-auto shrink-0 self-start pt-4">
    <DropdownMenu open={open} onOpenChange={next => { if (!pending) setOpen(next); }}>
      {/* The 40px trigger keeps a 2px ring of hit area around the 36px avatar. */}
      <DropdownMenuTrigger render={<Button variant="ghost" size="icon" className="size-10 rounded-full p-0.5" />}
        aria-label={`Account menu for ${name}`} title={name}>
        <Avatar className="size-full after:hidden" aria-hidden="true">
          <AvatarFallback className="bg-secondary text-xs font-semibold text-foreground">{initialsOf(name)}</AvatarFallback>
        </Avatar>
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" aria-label="Account" className="w-56 p-1" positionerClassName="z-110">
        <DropdownMenuGroup>
          <DropdownMenuLabel className="grid gap-0.5 px-2 py-1.5 text-sm font-normal text-foreground wrap-anywhere">
            <span className="font-medium">{name}</span>
            {session.user.email && <span className="text-xs text-muted-foreground">{session.user.email}</span>}
          </DropdownMenuLabel>
        </DropdownMenuGroup>
        {session.organizations.length > 1 && <>
          <DropdownMenuSeparator />
          <DropdownMenuRadioGroup aria-label="Organization" value={orgId} disabled={pending}
            onValueChange={id => { if (id !== orgId) onOrganizationChange(id); }}>
            {session.organizations.map(org => <DropdownMenuRadioItem key={org.id} value={org.id} closeOnClick className={`${row} items-start py-1.5 pr-8`}>
              <span className="min-w-0 wrap-anywhere">{org.name}</span>
            </DropdownMenuRadioItem>)}
          </DropdownMenuRadioGroup>
        </>}
        <DropdownMenuSeparator />
        <DropdownMenuItem className={row} disabled={pending} onClick={onSettings}>
          <Settings aria-hidden="true" />Settings
        </DropdownMenuItem>
        <DropdownMenuItem className={row} disabled={pending} closeOnClick={false} onClick={() => void leave()}>
          <LogOut aria-hidden="true" />{pending ? "Signing out…" : "Sign out"}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  </div>;
}
