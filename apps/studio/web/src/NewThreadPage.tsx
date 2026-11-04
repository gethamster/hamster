import { useId, useLayoutEffect, useRef, useState } from "react";
import type { AttachmentTarget } from "./api";
import { ChatComposer } from "./components/ChatComposer";
import { ComposerAttachments, useComposerAttachments } from "./components/ComposerAttachments";
import { PageContent } from "./components/PageContent";
import { handleListboxKey } from "./components/listbox-keys";
import { matchingThreadCommands } from "./thread-command.mjs";

/** "+" attaches files, as on every composer; thread commands are typed with "/". Files
 * upload to the organization and join the thread's opening message when it is created. */
export function NewThreadPage({ value, onChange, onSubmit, disabled = false, error, target }: {
  value: string; onChange: (value: string) => void; onSubmit: (attachmentIds: string[]) => void; disabled?: boolean; error?: string;
  target: AttachmentTarget | null;
}) {
  const [active, setActive] = useState(0);
  const [dismissed, setDismissed] = useState(false);
  const input = useRef<HTMLTextAreaElement>(null);
  const id = useId();
  const files = useComposerAttachments(target);
  useLayoutEffect(() => { const field = input.current; if (field) field.setSelectionRange(field.value.length, field.value.length); }, []);
  const options = dismissed ? [] : matchingThreadCommands(value);
  const choose = (command: string) => {
    const idea = value.startsWith("/") ? value.replace(/^\/\S*\s*/, "") : value;
    onChange(`${command} ${idea}`); setActive(0); input.current?.focus();
  };
  return <PageContent aria-label="Start a thread" width="conversation" centered className="new-thread-page">
    <h1 className="sr-only">Start a thread</h1>
    <ChatComposer value={value} label="What do you want to work on?" submitLabel="Start thread"
      onSubmit={() => onSubmit(files.ids)} disabled={disabled} error={error} textareaRef={input}
      onFiles={files.attach} submitDisabled={files.busy}
      attachments={<ComposerAttachments items={files.items} onRemove={files.remove} />}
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
