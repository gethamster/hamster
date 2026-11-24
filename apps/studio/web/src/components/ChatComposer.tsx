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
import { FieldShell, FieldSubmit, useFieldError } from "./FieldShell";
import { liftToastsAbove } from "./toast-lift";
import "./chat.css";

type ComposerAction = { label: string; icon?: ReactNode; onSelect: () => void };
type ChatComposerProps = {
  value: string;
  label: string;
  onSubmit: () => void;
  submitLabel?: string;
  disabled?: boolean;
  submitDisabled?: boolean;
  /**
   * Turns the send button into a stop button whose `confirmation` opens in a popover above it.
   * The caller offers it for an empty draft and keeps it while its confirmation is open. A person's
   * edit (typing, paste, drop, a file added) closes the confirmation, so a field they write in sits
   * beside Send; text the caller puts back (a refused message) leaves it open.
   * Enter never sends or stops while it is present.
   */
  stopAction?: {
    disabled?: boolean;
    confirming: boolean;
    onConfirmingChange: (confirming: boolean) => void;
    confirmation: ReactNode;
  };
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

export function ChatComposer({
  value,
  label,
  onSubmit,
  submitLabel = "Send message",
  disabled = false,
  submitDisabled = false,
  stopAction,
  textareaRef,
  textareaProps,
  actions = [],
  hint,
  suggestions,
  error,
  recoveryAction,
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
            variant="ghost"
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
  const edited = () => { if (stopAction?.confirming) stopAction.onConfirmingChange(false); };
  return (
    <form
      ref={form}
      className={`chat-composer${dragging ? " chat-composer-dragging" : ""}`}
      onSubmit={(event) => {
        event.preventDefault();
        // The one place that decides it: while Stop shows, nothing submits (Enter included), so Enter never stops work.
        if (!stopAction && !disabled && !submitDisabled && !recoveryAction && ready) {
          focusAfterSubmit.current = true;
          if (focusFrame.current !== undefined) cancelAnimationFrame(focusFrame.current);
          focusFrame.current = requestAnimationFrame(restoreInputFocus);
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
        <div className="chat-composer-suggestions">{suggestions}</div>
      )}
      {attachments}
      <FieldShell className="chat-composer-bar">
        {controls ? (
          <div className="chat-composer-controls">
            {addMenu}
            {controls}
          </div>
        ) : addMenu}
        <textarea
          rows={1}
          maxLength={TEXT_LIMIT_BYTES}
          {...textareaProps}
          disabled={disabled || textareaProps?.disabled}
          ref={input}
          value={value}
          aria-label={label}
          aria-describedby={fieldError.describedBy(textareaProps?.["aria-describedby"], hint ? hintId : null)}
          onChange={(event) => {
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
        <FieldSubmit
          ref={submitButton}
          label={stopAction ? "Stop work" : submitLabel}
          disabled={stopAction ? stopAction.disabled : disabled || submitDisabled || !!recoveryAction || !ready}
          stop={stopAction && { expanded: stopAction.confirming, onSelect: () => stopAction.onConfirmingChange(true) }}
        />
        {stopAction && (
          // Placed against the whole bar, end-aligned at the stop button's corner, so the text field is never covered.
          <ConfirmPopover button={submitButton} anchor={() => submitButton.current?.closest(".field-shell") ?? null} popupRef={liftAboveConfirmation}
            open={stopAction.confirming} onOpenChange={stopAction.onConfirmingChange} label="Stop work" side="top" align="end">
            {stopAction.confirmation}
          </ConfirmPopover>
        )}
      </FieldShell>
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
    </form>
  );
}
