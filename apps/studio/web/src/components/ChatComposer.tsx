import {
  useCallback,
  useId,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
  type Ref,
  type TextareaHTMLAttributes,
} from "react";
import { TEXT_LIMIT_BYTES } from "../text-limit.mjs";
import { ATTACHMENT_ACCEPT } from "../attachments.mjs";
import { ActionMenuContent } from "./ActionMenuContent";
import { Menu } from "@base-ui/react/menu";
import { Plus, Upload } from "lucide-react";
import { ConfirmPopover } from "./ConfirmPopover";
import { Button } from "@/components/ui/button";
import { shouldSubmitOnEnter } from "../composer-keyboard.mjs";
import { FieldSubmit, useFieldError } from "./FieldShell";
import { InputGroup, InputGroupAddon, InputGroupTextarea } from "@/components/ui/input-group";
import { cn } from "cn";
import { liftToastsAbove } from "./toast-lift";

type ComposerAction = { label: string; icon?: ReactNode; onSelect: () => void };
type ChatComposerProps = {
  value: string;
  label: string;
  onSubmit: () => void;
  submitLabel?: string;
  disabled?: boolean;
  submitDisabled?: boolean;
  /** The person begins to write: at the field's first focus, or its first edit, once per draft. */
  onWriting?: () => void;
  /**
   * Turns the send button into a stop button. With `confirmation`, it opens a popover above the
   * composer (callers typically offer confirmation for an empty draft, and a person's edit closes
   * the confirmation while text the caller puts back leaves it open). With `onStop`, the stop
   * button stops at once and may remain visible even while the person types a follow-up draft.
   * Enter never sends or stops while `stopAction` is present.
   */
  stopAction?:
    | {
        disabled?: boolean;
        confirming: boolean;
        onConfirmingChange: (confirming: boolean) => void;
        confirmation: ReactNode;
      }
    | { disabled?: boolean; onStop: () => void };
  textareaRef?: Ref<HTMLTextAreaElement>;
  textareaProps?: Omit<
    TextareaHTMLAttributes<HTMLTextAreaElement>,
    "value" | "aria-label"
  >;
  actions?: ComposerAction[];
  hint?: ReactNode;
  suggestions?: ReactNode;
  error?: string;
  recoveryAction?: { label: string; onSelect: () => void };
  /** Retry and discard controls for a failed durable send whose draft is locked read-only. */
  retryActions?: { onRetry: () => void; onDiscard: () => void };
  /** Compact controls (e.g. a project picker) placed beside `+`; on narrow screens they drop under the text. */
  controls?: ReactNode;
  /** Files picked from `+` → Upload files, pasted, or dropped on the composer. */
  onFiles?: (files: File[]) => void;
  /** The file types the picker offers; every attachment type by default. */
  accept?: string;
  /** The picker's menu item. */
  uploadLabel?: string;
  /** Pending attachments, shown above the text. */
  attachments?: ReactNode;
  /** Lets a message of only attachments send with empty text. */
  canSubmitEmpty?: boolean;
  /** Docked at the bottom of the page: toasts sit above the form and its open stop confirmation,
   * following their height. */
  liftToasts?: boolean;
};

/** The composer pill (shadcn InputGroup): `+` and controls at the start, send at the end, each a 32px circle on the
 * last line of a growing draft; the stroke steps one notch on focus, with no ring. Under the thread's status tab it takes
 * the tab's radius, with square top corners where it meets the tab, so tab and pill read as one outline. It dims only
 * while the text field is disabled, not for the empty draft's disabled send. `chat-composer-bar` is a test hook. */
const BAR = cn(
  "chat-composer-bar h-auto min-h-11 items-end gap-2 rounded-3xl border-border bg-surface-control p-2 dark:bg-surface-control",
  "has-[[data-slot=input-group-control]:focus-visible]:border-stroke-hover has-[[data-slot=input-group-control]:focus-visible]:ring-0",
  "has-disabled:bg-surface-control has-disabled:opacity-100 dark:has-disabled:bg-surface-control has-[[data-slot=input-group-control]:disabled]:opacity-50",
  "in-[.thread-activity-tab+.chat-composer]:rounded-t-none in-[.thread-activity-tab+.chat-composer]:rounded-b-lg",
  "[.thread-activity-tab+.chat-composer>.composer-attachments~&]:rounded-t-lg",
);

export function ChatComposer({
  value,
  label,
  onSubmit,
  submitLabel = "Send message",
  disabled = false,
  submitDisabled = false,
  onWriting,
  stopAction,
  textareaRef,
  textareaProps,
  actions = [],
  hint,
  suggestions,
  error,
  recoveryAction,
  retryActions,
  controls,
  onFiles,
  accept = ATTACHMENT_ACCEPT,
  uploadLabel = "Upload files",
  attachments,
  canSubmitEmpty = false,
  liftToasts = false,
}: ChatComposerProps) {
  const filePicker = useRef<HTMLInputElement>(null);
  const [dragging, setDragging] = useState(false);
  const ready = canSubmitEmpty || !!value.trim();
  const input = useRef<HTMLTextAreaElement>(null);
  // `resting`: the field keeps the focus without being written in (after a send, or when the
  // window comes back), so the next edit begins the writing and the focus alone does not.
  const writing = useRef<"no" | "yes" | "resting">("no");
  const beginWriting = () => {
    if (writing.current === "yes") return;
    writing.current = "yes";
    onWriting?.();
  };
  const focusAfterSubmit = useRef(false);
  const focusFrame = useRef<number | undefined>(undefined);
  const submitButton = useRef<HTMLButtonElement>(null);
  const form = useRef<HTMLFormElement>(null);
  useLayoutEffect(() => (liftToasts ? liftToastsAbove(form.current!) : undefined), [liftToasts]);
  const liftAboveConfirmation = useCallback((popup: HTMLDivElement | null) => (popup && liftToasts ? liftToastsAbove(popup) : undefined), [liftToasts]);
  const hintId = useId();
  const fieldError = useFieldError(error, "chat-composer-error");
  useImperativeHandle(textareaRef, () => input.current!, []);
  const restoreInputFocus = () => {
    const textarea = input.current;
    if (!focusAfterSubmit.current || !textarea || textarea.disabled) return;
    focusAfterSubmit.current = false;
    if (
      textarea.readOnly ||
      !textarea.isConnected ||
      !textarea.getClientRects().length ||
      getComputedStyle(textarea).visibility !== "visible" ||
      textarea.closest('[inert], [aria-hidden="true"]')
    ) return;
    textarea.focus({ preventScroll: true });
  };
  useLayoutEffect(restoreInputFocus);
  useLayoutEffect(() => {
    // A pending send may disable the input. Restore focus only if the user
    // has not chosen another control while waiting for it to become editable.
    const cancel = () => { focusAfterSubmit.current = false; };
    const onFocusOrPointer = (event: Event) => {
      if (event.target !== input.current) cancel();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Tab") cancel();
    };
    document.addEventListener("focusin", onFocusOrPointer);
    document.addEventListener("pointerdown", onFocusOrPointer);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("blur", cancel);
    return () => {
      cancel();
      if (focusFrame.current !== undefined) cancelAnimationFrame(focusFrame.current);
      document.removeEventListener("focusin", onFocusOrPointer);
      document.removeEventListener("pointerdown", onFocusOrPointer);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("blur", cancel);
    };
  }, []);
  useLayoutEffect(() => {
    const textarea = input.current;
    if (!textarea) return;
    const resize = () => {
      textarea.style.height = "0px";
      const height = Math.min(textarea.scrollHeight, 168);
      textarea.style.height = `${height}px`;
      textarea.style.overflowY =
        textarea.scrollHeight > 168 ? "auto" : "hidden";
      // Typing at the end of a scrolling draft keeps the caret line visible.
      if (document.activeElement === textarea && textarea.selectionEnd === textarea.value.length) textarea.scrollTop = textarea.scrollHeight;
    };
    resize();
    let width = textarea.clientWidth;
    const observer = new ResizeObserver(() => {
      if (textarea.clientWidth !== width) {
        width = textarea.clientWidth;
        resize();
      }
    });
    observer.observe(textarea);
    return () => observer.disconnect();
  }, [value]);
  const addMenu = (actions.length > 0 || onFiles) && (
    <Menu.Root modal={false}>
      <Menu.Trigger
        render={
          <Button
            type="button"
            variant="secondary"
            size="icon"
            className="chat-composer-add"
          />
        }
        disabled={disabled}
        aria-label="Add to thread"
      >
        <Plus size={16} aria-hidden="true" />
      </Menu.Trigger>
      <ActionMenuContent label="Add to thread">
        {onFiles && (
          <Menu.Item
            className="action-menu-item"
            onClick={() => filePicker.current?.click()}
          >
            <Upload size={16} aria-hidden="true" />
            <span>{uploadLabel}</span>
          </Menu.Item>
        )}
        {actions.map((action) => (
          <Menu.Item
            key={action.label}
            className="action-menu-item"
            onClick={action.onSelect}
          >
            {action.icon}
            <span>{action.label}</span>
          </Menu.Item>
        ))}
      </ActionMenuContent>
    </Menu.Root>
  );
  const hasFiles = (transfer: DataTransfer | null) => !!transfer && Array.from(transfer.types).includes("Files");
  /** A person's edit while the stop confirmation is open closes it; nothing is sent or stopped. */
  const confirmStop = stopAction && "confirmation" in stopAction ? stopAction : undefined;
  const edited = () => { if (confirmStop?.confirming) confirmStop.onConfirmingChange(false); };
  return (
    <form
      ref={form}
      className={cn("chat-composer @container/composer relative mt-4 [.thread-activity-tab+&]:mt-0", dragging && "chat-composer-dragging")}
      onSubmit={(event) => {
        event.preventDefault();
        // The one place that decides it: while Stop shows, nothing submits (Enter included), so Enter never stops work.
        if (!stopAction && !disabled && !submitDisabled && !recoveryAction && ready) {
          focusAfterSubmit.current = true;
          if (focusFrame.current !== undefined) cancelAnimationFrame(focusFrame.current);
          focusFrame.current = requestAnimationFrame(restoreInputFocus);
          writing.current = "resting";
          onSubmit();
        }
      }}
      onPaste={onFiles && ((event) => {
        const files = Array.from(event.clipboardData.files);
        if (!files.length || disabled) return;
        event.preventDefault();
        edited();
        onFiles(files);
      })}
      onDragOver={onFiles && ((event) => {
        if (!hasFiles(event.dataTransfer) || disabled) return;
        event.preventDefault();
        setDragging(true);
      })}
      onDragLeave={onFiles && ((event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDragging(false);
      })}
      onDrop={onFiles && ((event) => {
        setDragging(false);
        if (!hasFiles(event.dataTransfer) || disabled) return;
        event.preventDefault();
        edited();
        onFiles(Array.from(event.dataTransfer.files));
      })}
    >
      {onFiles && (
        <input
          ref={filePicker}
          type="file"
          multiple
          hidden
          accept={accept}
          aria-label={uploadLabel}
          onChange={(event) => {
            const files = Array.from(event.currentTarget.files ?? []);
            event.currentTarget.value = "";
            if (files.length) { edited(); onFiles(files); }
          }}
        />
      )}
      {suggestions && (
        <div className="chat-composer-suggestions absolute inset-x-0 bottom-[calc(100%+--spacing(2))] z-25">{suggestions}</div>
      )}
      {attachments}
      <InputGroup className={cn(BAR, dragging && "outline-2 outline-offset-2 outline-dashed outline-stroke-strong")}>
        {(addMenu || controls) && <InputGroupAddon align="inline-start" className="chat-composer-controls ml-0 max-w-1/2 has-[>button]:ml-0 min-w-0 shrink-0 self-end p-0">
          {addMenu}
          {controls}
        </InputGroupAddon>}
        <InputGroupTextarea
          rows={1}
          className="min-h-0 px-0 py-1.5 text-sm leading-5 placeholder:whitespace-nowrap placeholder-shown:mask-r-from-[calc(100%-1.25rem)] pointer-coarse:text-base [&:first-child]:pl-3"
          maxLength={TEXT_LIMIT_BYTES}
          {...textareaProps}
          disabled={disabled || textareaProps?.disabled}
          ref={input}
          value={value}
          aria-label={label}
          aria-describedby={fieldError.describedBy(textareaProps?.["aria-describedby"], hint ? hintId : null)}
          onFocus={(event) => {
            if (writing.current === "no") beginWriting();
            textareaProps?.onFocus?.(event);
          }}
          onBlur={(event) => {
            // A window that goes to the back leaves the field the page's active element.
            writing.current = document.activeElement === event.currentTarget ? "resting" : "no";
            textareaProps?.onBlur?.(event);
          }}
          onChange={(event) => {
            beginWriting();
            edited();
            textareaProps?.onChange?.(event);
          }}
          onKeyDown={(event) => {
            textareaProps?.onKeyDown?.(event);
            if (
              shouldSubmitOnEnter(
                {
                  key: event.key,
                  shiftKey: event.shiftKey,
                  defaultPrevented: event.defaultPrevented,
                  isComposing: event.nativeEvent.isComposing,
                  keyCode: event.nativeEvent.keyCode,
                },
                // Files alone are a message too: Enter sends them with empty text.
                canSubmitEmpty ? "files" : value,
              )
            ) {
              event.preventDefault();
              event.currentTarget.form?.requestSubmit();
            } else if (stopAction && event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing && event.nativeEvent.keyCode !== 229) {
              // Stop shows for an empty draft with no attachment, or while its confirmation is open: a person's edit
              // closes it, but text a refused message puts back does not. A different path from the submit guard: with an
              // empty draft, plain Enter would add a blank line; it does nothing. With text in the field, Enter reaches the
              // branch above, and the form's submit guard stops the submission.
              event.preventDefault();
            }
          }}
        />
        <InputGroupAddon align="inline-end" className="mr-0 self-end p-0 has-[>button]:mr-0">
        <FieldSubmit
          ref={submitButton}
          label={stopAction ? "Stop work" : submitLabel}
          disabled={stopAction ? stopAction.disabled : disabled || submitDisabled || !!recoveryAction || !ready}
          stop={stopAction && (confirmStop
            ? { expanded: confirmStop.confirming, onSelect: () => confirmStop.onConfirmingChange(true) }
            : { onSelect: () => { if ("onStop" in stopAction) stopAction.onStop(); } })}
        />
        </InputGroupAddon>
        {confirmStop && (
          // Placed against the whole bar, end-aligned at the stop button's corner, so the text field is never covered.
          <ConfirmPopover button={submitButton} anchor={() => submitButton.current?.closest("[data-slot=input-group]") ?? null} popupRef={liftAboveConfirmation}
            open={confirmStop.confirming} onOpenChange={confirmStop.onConfirmingChange} label="Stop work" side="top" align="end">
            {confirmStop.confirmation}
          </ConfirmPopover>
        )}
      </InputGroup>
      {hint && (
        <span id={hintId} className="sr-only">
          {hint}
        </span>
      )}
      {fieldError.alert}
      {recoveryAction && (
        <Button type="button" variant="secondary" size="sm" className="mt-3" disabled={disabled} onClick={recoveryAction.onSelect}>
          {recoveryAction.label}
        </Button>
      )}
      {!recoveryAction && retryActions && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <Button type="button" variant="secondary" size="sm" disabled={disabled || submitDisabled} onClick={retryActions.onRetry}>
            Retry
          </Button>
          <Button type="button" variant="ghost" size="sm" disabled={disabled} onClick={retryActions.onDiscard}>
            Discard
          </Button>
        </div>
      )}
    </form>
  );
}
