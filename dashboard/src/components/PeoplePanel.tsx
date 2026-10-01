import { useState } from "react";
import { PanelAddAction } from "./PanelAddAction";
import { AtSign } from "lucide-react";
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
  onMention,
  initiallyAdding = false,
}: {
  members: Member[];
  secondApprover: string;
  name: string;
  onNameChange: (name: string) => void;
  onAdd: () => boolean;
  onMention: (member: Member) => void;
  initiallyAdding?: boolean;
}) {
  const [adding, setAdding] = useState(initiallyAdding);
  return (
    <section className="people-directory" aria-label="Thread participants">
      <PanelAddAction
        label="Add person"
        open={adding}
        onToggle={() => setAdding(!adding)}
      />
      {adding && (
        <form
          className="people-add-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (onAdd()) setAdding(false);
          }}
        >
          <label htmlFor="member-name">Name</label>
          <div>
            <Input
              id="member-name"
              autoFocus
              placeholder="Name"
              maxLength={80}
              value={name}
              onChange={(event) => onNameChange(event.target.value)}
              required
            />
            <Button type="submit" disabled={!name.trim()}>
              Add
            </Button>
          </div>
        </form>
      )}
      <ul className="people-directory-list">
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
                    : "Member"}
                {secondApprover === member.id && " · Second approver"}
              </span>
            </div>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={`Mention ${member.name}`}
              title={`Mention ${member.name}`}
              onClick={() => onMention(member)}
            >
              <AtSign size={16} />
            </Button>
          </li>
        ))}
      </ul>
    </section>
  );
}
