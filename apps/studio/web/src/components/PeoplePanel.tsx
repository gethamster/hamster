import { request } from "../api";
import { PillPicker } from "./PillPicker";
import { Button } from "./ui/button";
import { DividedList } from "./DividedList";
import { PanelContentHeader } from "./PanelContentHeader";
import { useEffect, useState } from "react";
import { PanelAddAction } from "./PanelAddAction";
import { SubmitField } from "./SubmitField";
import "./people-panel.css";

type Member = { id: string; name: string; role: string };
export function PeoplePanel({
  members,
  orgId,
  secondApprover,
  name,
  onNameChange,
  onAdd,
  initiallyAdding = false,
}: {
  members: Member[];
  orgId: string;
  secondApprover: string;
  name: string;
  onNameChange: (name: string) => void;
  onAdd: () => boolean | Promise<boolean>;
  initiallyAdding?: boolean;
}) {
  const [adding, setAdding] = useState(initiallyAdding);
  const [directory,setDirectory]=useState<{id:string;name:string;email?:string}[]>([]);
  const [error,setError]=useState("");
  useEffect(()=>{if(!adding||!orgId)return;let disposed=false;request(`/api/v1/organizations/${orgId}/users`).then(users=>{if(!disposed)setDirectory(Array.isArray(users)?users:users.users||[]);}).catch(cause=>{if(!disposed)setError((cause as Error).message);});return()=>{disposed=true;};},[adding,orgId]);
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
        <div>
          <PillPicker ariaLabel="Person" value={name} onChange={onNameChange} options={directory.filter(user=>!members.some(member=>member.id===user.id)).map(user=>({value:user.id,label:user.name||user.email||user.id}))}/>
          <Button size="sm" disabled={!name} onClick={async()=>{if(await onAdd())setAdding(false);}}>Add person to thread</Button>
          {error&&<p role="alert">{error}</p>}
        </div>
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
