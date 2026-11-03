import type { LucideIcon } from "lucide-react";
import { Menu } from "@base-ui/react/menu";
import { Button } from "@/components/ui/button";
import { ActionMenuContent } from "./ActionMenuContent";

export function PanelActionMenu({ label, icon: Icon, disabled, items }: {
  label: string;
  icon: LucideIcon;
  disabled?: boolean;
  items: { label: string; icon: LucideIcon; onSelect: () => void }[];
}) {
  return <Menu.Root modal={false}>
    <Menu.Trigger render={<Button type="button" size="icon-sm" variant="ghost" />}
      title={label} aria-label={label} disabled={disabled}>
      <Icon size={17} aria-hidden="true" />
    </Menu.Trigger>
    <ActionMenuContent label={label} side="bottom" align="end">
      {items.map(({ label, icon: ItemIcon, onSelect }) =>
        <Menu.Item key={label} className="action-menu-item" onClick={onSelect}>
          <ItemIcon size={16} aria-hidden="true" /><span>{label}</span>
        </Menu.Item>)}
    </ActionMenuContent>
  </Menu.Root>;
}
