import { ArrowLeft } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./back-button.css";

/** Studio's back affordance: a compact ghost icon button, its label as the tooltip and accessible name. `flush` sets
 * its arrow on the content's start edge, in line with the title, while keeping the button's hit area. */
export function BackButton({ label, onClick, flush = false, disabled = false }: { label: string; onClick: () => void; flush?: boolean; disabled?: boolean }) {
  return <Button type="button" variant="ghost" size="icon-sm" disabled={disabled} className={flush ? "back-button-flush" : undefined}
    title={label} aria-label={label} onClick={onClick}>
    <ArrowLeft aria-hidden="true" />
  </Button>;
}
