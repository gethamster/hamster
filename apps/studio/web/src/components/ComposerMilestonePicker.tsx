import { Menu } from "@base-ui/react/menu";
import { Check, Flag } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "cn";
import { ActionMenuContent } from "./ActionMenuContent";
import { milestoneDotClass } from "./MilestoneBadge";
import type { MilestoneStatus } from "../thread-milestones.mjs";

export type ExplicitCommentMilestone = "proposed_ux" | "as_built_ux" | "review" | "decision";

type MilestoneOption = {
  value: ExplicitCommentMilestone | null;
  label: string;
  status?: MilestoneStatus;
};

const OPTIONS: MilestoneOption[] = [
  { value: null, label: "None" },
  { value: "proposed_ux", label: "Proposed UX", status: "open" },
  { value: "as_built_ux", label: "As-built UX", status: "done" },
  { value: "review", label: "Review", status: "done" },
  { value: "decision", label: "Decision", status: "done" },
];

/**
 * Unobtrusive optional milestone selector chip in the thread comment composer.
 * Lets a member explicitly tag a comment as a key event (Proposed UX, As-built UX,
 * Review, or Decision) without adding clutter to routine comments.
 */
export function ComposerMilestonePicker({
  value,
  onChange,
  disabled = false,
}: {
  value: ExplicitCommentMilestone | null;
  onChange: (next: ExplicitCommentMilestone | null) => void;
  disabled?: boolean;
}) {
  const active = OPTIONS.find(option => option.value === value) ?? OPTIONS[0];
  const isTagged = value !== null;

  return (
    <Menu.Root modal={false}>
      <Menu.Trigger
        render={
          <Button
            type="button"
            variant="ghost"
            size="sm"
            data-milestone-picker=""
            data-milestone-value={value ?? "none"}
            className={cn(
              "h-8 shrink-0 gap-1.5 rounded-pill border px-2.5 text-xs font-medium",
              !isTagged && "@max-md/composer:w-8 @max-md/composer:px-0",
              isTagged
                ? "border-stroke-hover bg-surface-subtle text-foreground"
                : "border-transparent text-muted-foreground hover:border-border hover:bg-surface-subtle hover:text-foreground",
            )}
          />
        }
        disabled={disabled}
        title={isTagged ? `Key event: ${active.label}` : "Mark as key event"}
        aria-label={isTagged ? `Key event: ${active.label}` : "Mark as key event"}
      >
        {isTagged && active.status ? (
          <span
            className={cn("size-1.5 shrink-0 rounded-full", milestoneDotClass(active.status))}
            aria-hidden="true"
          />
        ) : (
          <Flag size={14} aria-hidden="true" />
        )}
        <span className={cn("truncate", !isTagged && "@max-md/composer:sr-only")}>{isTagged ? active.label : "Key event"}</span>
      </Menu.Trigger>
      <ActionMenuContent label="Mark as key event">
        {OPTIONS.map(option => {
          const selected = option.value === value;
          return (
            <Menu.Item
              key={option.value ?? "none"}
              className="action-menu-item justify-between gap-3"
              data-milestone-option={option.value ?? "none"}
              onClick={() => onChange(option.value)}
            >
              <span className="flex items-center gap-2">
                {option.status ? (
                  <span
                    className={cn("size-1.5 shrink-0 rounded-full", milestoneDotClass(option.status))}
                    aria-hidden="true"
                  />
                ) : (
                  <span className="size-1.5 shrink-0" aria-hidden="true" />
                )}
                <span>{option.label}</span>
              </span>
              {selected && <Check size={14} aria-hidden="true" />}
            </Menu.Item>
          );
        })}
      </ActionMenuContent>
    </Menu.Root>
  );
}
