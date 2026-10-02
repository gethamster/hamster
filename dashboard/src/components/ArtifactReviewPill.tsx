import { Popover } from "@base-ui/react/popover";
import { useState } from "react";
import { Check, X } from "lucide-react";
import { Button } from "@/components/ui/button";

export type ArtifactReview = {
  reviewerId: string;
  status: string;
  comment?: string;
};

type Props = {
  review: ArtifactReview;
  name: string;
  own: boolean;
  editable: boolean;
  cancellable?: boolean;
  onDecision: (status: "approved" | "changes_requested" | "pending", comment: string) => void;
  onCancel: () => void;
};

export function ArtifactReviewPill({ review, name, own, editable, cancellable = true, onDecision, onCancel }: Props) {
  const [open, setOpen] = useState(false);
  const [comment, setComment] = useState(review.comment || "");
  const decision = review.status === "approved" ? "Approved" : review.status === "changes_requested" ? "Changes requested" : "Awaiting review";
  const hasActions = editable && (own || (cancellable && review.status === "pending"));
  const content = <>{review.status === "approved" && <Check size={13} aria-hidden="true"/>}{review.status === "changes_requested" && <X size={13} aria-hidden="true"/>}{name}</>;
  if (!hasActions && !review.comment?.trim()) return <span className="artifact-reviewer-badge artifact-reviewer-static" aria-label={`${name}: ${decision}`}>{content}</span>;
  return <Popover.Root open={open} onOpenChange={(next) => {
    setOpen(next);
    if (next) setComment(review.comment || "");
  }}>
    <Popover.Trigger render={<Button variant="ghost" size="sm" className="artifact-reviewer-badge" />}
      aria-label={`${name}: ${decision}`}>
      {review.status === "approved" && <Check size={13} />}
      {review.status === "changes_requested" && <X size={13} />}
      {name}
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Positioner sideOffset={6} align="end" className="artifact-approver-positioner">
        <Popover.Popup className="artifact-review-details">
          {own && editable ? <>
            <textarea aria-label="Review comment" placeholder="Add a comment…" maxLength={5000}
              value={comment} onChange={(event) => setComment(event.target.value)} />
            <div className="artifact-review-actions">
              <Button size="sm" onClick={() => { onDecision("approved", comment); setOpen(false); }}><Check size={14} />Approve</Button>
              <Button size="sm" variant="secondary" onClick={() => { onDecision("changes_requested", comment); setOpen(false); }}><X size={14} />Request changes</Button>
            </div>
          </> : review.comment ? <p>{review.comment}</p> : null}
          {editable && own && review.status !== "pending" && <Button size="sm" variant="ghost"
            onClick={() => { onDecision("pending", ""); setOpen(false); }}>Withdraw review</Button>}
          {cancellable && editable && review.status === "pending" && <Button size="sm" variant="ghost"
            onClick={() => { onCancel(); setOpen(false); }}>Cancel request</Button>}
        </Popover.Popup>
      </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}
