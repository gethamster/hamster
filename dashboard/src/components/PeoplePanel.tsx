import { DividedList } from "./DividedList";
import { PanelContentHeader } from "./PanelContentHeader";
import { useState } from "react";
import { PanelAddAction } from "./PanelAddAction";
import { SubmitField } from "./SubmitField";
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
      <PanelAddAction
        label="Add person"
        open={adding}
        onToggle={() => { setAdding(!adding); onNameChange(""); }}
      />
      } />
      {adding && (
        <SubmitField
          label="Person’s name"
          submitLabel="Add person to thread"
          placeholder="Add someone by name…"
          autoFocus
          maxLength={80}
          required
          value={name}
          onChange={onNameChange}
          onSubmit={() => { if (onAdd()) setAdding(false); }}
        />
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
