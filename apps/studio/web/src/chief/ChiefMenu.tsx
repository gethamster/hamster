// Everything about Chief itself sits behind one labelled menu, not a page: its model and
// notifications, and connecting your own agent.
import { Bot, Ellipsis, Settings2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";

export function ChiefMenu({ onOpenModels, onConnectAgent }: { onOpenModels: () => void; onConnectAgent: () => void }) {
  return <DropdownMenu>
    <DropdownMenuTrigger render={<Button type="button" variant="ghost" size="icon-sm" aria-label="More about Chief" />}><Ellipsis /></DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="min-w-56">
      <DropdownMenuItem onClick={onOpenModels}><Settings2 />Chief's model</DropdownMenuItem>
      <DropdownMenuItem onClick={onConnectAgent}><Bot />Connect your agent</DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>;
}
