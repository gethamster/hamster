import { PillPicker } from "./components/PillPicker";
import type { Session } from "./api";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { ChatComposer } from "./components/ChatComposer";
import { PageContent } from "./components/PageContent";
import { Button } from "./components/ui/button";
import { matchingThreadCommands, threadCommands } from "./thread-command.mjs";

export function NewThreadPage({ value, onChange, onSubmit, disabled = false, projects, projectId, onProjectChange }: {
  value: string; onChange: (value: string) => void; onSubmit: () => void; disabled?: boolean; projects:Session["projects"];projectId:string;onProjectChange:(id:string)=>void;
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
      onSubmit={onSubmit} disabled={disabled} textareaRef={input}
      controls={projects.length>0&&<PillPicker ariaLabel="Project" value={projectId} onChange={onProjectChange} options={projects.map(project=>({value:project.id,label:project.name}))}/>}
      actions={threadCommands.map(option => ({ label: option.command, onSelect: () => choose(option.command) }))}
      suggestions={options.length > 0 && <div id={id} role="listbox" aria-label="Thread commands" className="new-thread-commands">
        {options.map((option, index) => <Button key={option.command} id={`${id}-${index}`} type="button"
          role="option" aria-selected={index === active} variant={index === active ? "secondary" : "ghost"} size="sm"
          onMouseDown={event => event.preventDefault()} onClick={() => choose(option.command)}>{option.command}</Button>)}
      </div>}
      textareaProps={{ autoFocus: true, placeholder: "What do you want to work on? Type / for commands",
        role: "combobox", "aria-autocomplete": "list", "aria-expanded": options.length > 0,
        "aria-controls": options.length ? id : undefined,
        "aria-activedescendant": options.length ? `${id}-${active}` : undefined,
        onChange: event => { onChange(event.target.value); setActive(0); setDismissed(false); },
        onKeyDown: event => {
          if (!options.length || event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return;
          if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            event.preventDefault(); setActive((active + (event.key === "ArrowDown" ? 1 : -1) + options.length) % options.length);
          } else if (!event.shiftKey && (event.key === "Enter" || event.key === "Tab")) {
            event.preventDefault(); choose(options[active].command);
          } else if (event.key === "Escape") { event.preventDefault(); setDismissed(true); }
        },
      }} />
  </PageContent>;
}
