import { useLocalDraft } from "./useLocalDraft";
import { FieldShell, useFieldError } from "./FieldShell";
import { Popover } from "@base-ui/react/popover";
import { useState } from "react";
import { Check, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { overlayPositioning } from "./overlay";
import { runAction } from "../run-action";

export type ArtifactReview = {
  reviewerId: string;
  status: string;
  comment?: string;
};

type Props = {
  draftIdentity: string[];
  review: ArtifactReview;
  name: string;
  own: boolean;
  editable: boolean;
  cancellable?: boolean;
  /** Resolves once the decision is saved; a rejection's sentence shows in the popover, linked to the comment. */
  onDecision: (status: "approved" | "changes_requested" | "pending", comment: string) => Promise<void>;
  onCancel: () => void;
};

export function ArtifactReviewPill({ draftIdentity, review, name, own, editable, cancellable = true, onDecision, onCancel }: Props) {
  const [open, setOpen] = useState(false);
  const [comment, setComment, clearComment] = useLocalDraft(draftIdentity,review.comment || "");
  const [error, setError] = useState("");
  const [deciding, setDeciding] = useState(false);
  const fieldError = useFieldError(error);
  async function decide(status: "approved" | "changes_requested" | "pending", text: string) {
    // One decision at a time, and none from the closing popover, which fades out with the keyboard still in it.
    if (!open || deciding) return;
    setError("");
    setDeciding(true);
    const outcome = await runAction(() => onDecision(status,text), { onFormError: setError });
    setDeciding(false);
    if (outcome === 'ok') { clearComment(); setOpen(false); }
  }
  const decision = review.status === "approved" ? "Approved" : review.status === "changes_requested" ? "Changes requested" : "Awaiting review";
  const hasActions = editable && (own || (cancellable && review.status === "pending"));
  const content = <>{review.status === "approved" && <Check size={13} aria-hidden="true"/>}{review.status === "changes_requested" && <X size={13} aria-hidden="true"/>}<span className="min-w-0 truncate" title={name}>{name}</span></>;
  if (!hasActions && !review.comment?.trim()) return <span className="artifact-reviewer-badge artifact-reviewer-static">{content}<span className="sr-only">: {decision}</span></span>;
  return <Popover.Root open={open} onOpenChange={setOpen}>
    <Popover.Trigger render={<Button variant="ghost" size="sm" className="artifact-reviewer-badge" />}
      aria-label={`${name}: ${decision}`}>
      {review.status === "approved" && <Check size={13} />}
      {review.status === "changes_requested" && <X size={13} />}
      <span className="min-w-0 truncate" title={name}>{name}</span>
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Positioner {...overlayPositioning} align="end" className="artifact-approver-positioner">
        <Popover.Popup className="overlay-surface artifact-review-details">
          {own && editable ? <>
            <FieldShell><textarea aria-label="Review comment" placeholder="Add a comment…" maxLength={5000}
              aria-describedby={fieldError.describedBy()}
              value={comment} onChange={(event) => setComment(event.target.value)} /></FieldShell>
            {fieldError.alert}
            <div className="artifact-review-actions">
              <Button size="sm" onClick={() => { decide("approved", comment); }}><Check size={14} />Approve</Button>
              <Button size="sm" variant="secondary" onClick={() => { decide("changes_requested", comment); }}><X size={14} />Request changes</Button>
            </div>
          </> : review.comment ? <p>{review.comment}</p> : null}
          {editable && own && review.status !== "pending" && <Button size="sm" variant="ghost"
            onClick={() => { decide("pending", ""); }}>Withdraw review</Button>}
          {cancellable && editable && review.status === "pending" && <Button size="sm" variant="ghost"
            onClick={() => { onCancel(); setOpen(false); }}>Cancel request</Button>}
        </Popover.Popup>
      </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
