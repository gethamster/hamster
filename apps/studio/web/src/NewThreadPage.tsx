import { PillPicker } from "./components/PillPicker";
import type { Session } from "./api";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { ChatComposer } from "./components/ChatComposer";
import { PageContent } from "./components/PageContent";
import { handleListboxKey } from "./components/listbox-keys";
import { matchingThreadCommands, threadCommands } from "./thread-command.mjs";

export function NewThreadPage({ value, onChange, onSubmit, disabled = false, error, projects, projectId, onProjectChange }: {
  value: string; onChange: (value: string) => void; onSubmit: () => void; disabled?: boolean; error?: string; projects:Session["projects"];projectId:string;onProjectChange:(id:string)=>void;
}) {
  const [active, setActive] = useState(0);
  const [dismissed, setDismissed] = useState(false);
  const input = useRef<HTMLTextAreaElement>(null);
  const id = useId();
  useLayoutEffect(() => { const field = input.current; if (field) field.setSelectionRange(field.value.length, field.value.length); }, []);
  const options = dismissed ? [] : matchingThreadCommands(value);
  const choose = (command: string) => {
    const idea = value.startsWith("/") ? value.replace(/^\/\S*\s*/, "") : value;
    onChange(`${command} ${idea}`); setActive(0); input.current?.focus();
  };
  return <PageContent aria-label="Start a thread" width="conversation" centered className="new-thread-page">
    <h1 className="sr-only">Start a thread</h1>
    <ChatComposer value={value} label="What do you want to work on?" submitLabel="Start thread"
      onSubmit={onSubmit} disabled={disabled} error={error} textareaRef={input}
      controls={projects.length>0&&<PillPicker ariaLabel="Project" value={projectId} onChange={onProjectChange} options={projects.map(project=>({value:project.id,label:project.name}))}/>}
      actions={threadCommands.map(option => ({ label: option.command, onSelect: () => choose(option.command) }))}
      suggestions={options.length > 0 && <div id={id} role="listbox" aria-label="Thread commands" className="overlay-surface new-thread-commands">
        {options.map((option, index) => <button key={option.command} id={`${id}-${index}`} type="button"
          role="option" aria-selected={index === active} className="overlay-item"
          onMouseDown={event => event.preventDefault()} onClick={() => choose(option.command)}>{option.command}</button>)}
      </div>}
      textareaProps={{ autoFocus: true, placeholder: "What do you want to work on? Type / for commands",
        role: "combobox", "aria-autocomplete": "list", "aria-expanded": options.length > 0,
        "aria-controls": options.length ? id : undefined,
        "aria-activedescendant": options.length ? `${id}-${active}` : undefined,
        onChange: event => { onChange(event.target.value); setActive(0); setDismissed(false); },
        onKeyDown: event => handleListboxKey(event, { count: options.length, active, onActive: setActive,
          onChoose: index => choose(options[index].command), onDismiss: () => setDismissed(true), chooseOnTab: true }),
      }} />
  </PageContent>;
}
