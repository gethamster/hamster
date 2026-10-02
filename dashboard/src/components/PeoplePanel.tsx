import { DividedList } from "./DividedList";
import { PanelContentHeader } from "./PanelContentHeader";
import { useState } from "react";
import { PanelAddAction } from "./PanelAddAction";
import { UserPlus, Check, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import "./people-panel.css";

type Member = { id: string; name: string; role: string };
export function PeoplePanel({
  members,
  secondApprover,
  name,
  onNameChange,
  onAdd,
  initiallyAdding = false,
}: {
  members: Member[];
  secondApprover: string;
  name: string;
  onNameChange: (name: string) => void;
  onAdd: () => boolean;
  initiallyAdding?: boolean;
}) {
  const [adding, setAdding] = useState(initiallyAdding);
  return (
    <section className="people-directory" aria-label="Thread participants">
      <PanelContentHeader title="People" actions={
      !adding && <PanelAddAction
        label="Add person"
        open={adding}
        onToggle={() => setAdding(!adding)}
      />
      } />
      {adding && (
        <form
          className="people-add-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (onAdd()) setAdding(false);
          }}
        >
          <span className="person-avatar" aria-hidden="true"><UserPlus size={16} /></span>
          <div>
            <Input
              id="member-name"
              autoFocus
              aria-label="Person’s name"
              placeholder="Add someone by name…"
              maxLength={80}
              value={name}
              onChange={(event) => onNameChange(event.target.value)}
              required
            />
            <Button type="submit" size="icon" aria-label="Add person to thread" title="Add person" disabled={!name.trim()}>
              <Check size={16} />
            </Button>
            <Button type="button" variant="ghost" size="icon" aria-label="Cancel adding person" onClick={() => { setAdding(false); onNameChange(""); }}><X size={16} /></Button>
          </div>
        </form>
      )}
      <DividedList className="people-directory-list">
        {members.map((member) => (
          <li key={member.id}>
            <span className="person-avatar" aria-hidden="true">
              {member.name
                .trim()
                .split(/\s+/)
                .slice(0, 2)
                .map((part) => part[0])
                .join("")}
            </span>
            <div className="person-details">
              <strong>{member.name}</strong>
              <span>
                {member.role === "owner"
                  ? "Thread owner"
                  : member.role === "reviewer"
                    ? "Release reviewer"
                    : "Participant"}
                {secondApprover === member.id && " · Second approver"}
              </span>
            </div>

          </li>
        ))}
      </DividedList>
    </section>
  );
}
