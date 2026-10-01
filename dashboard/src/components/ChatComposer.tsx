import {
  useId,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  type ReactNode,
  type Ref,
  type TextareaHTMLAttributes,
} from "react";
import { Menu } from "@base-ui/react/menu";
import { ArrowUp, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { shouldSubmitOnEnter } from "../composer-keyboard.mjs";
import "./chat.css";

type ComposerAction = { label: string; icon?: ReactNode; onSelect: () => void };
type ChatComposerProps = {
  value: string;
  label: string;
  onSubmit: () => void;
  submitLabel?: string;
  disabled?: boolean;
  textareaRef?: Ref<HTMLTextAreaElement>;
  textareaProps?: Omit<
    TextareaHTMLAttributes<HTMLTextAreaElement>,
    "value" | "aria-label"
  >;
  actions?: ComposerAction[];
  hint?: ReactNode;
  suggestions?: ReactNode;
  error?: string;
  sticky?: boolean;
};

export function ChatComposer({
  value,
  label,
  onSubmit,
  submitLabel = "Send message",
  disabled = false,
  textareaRef,
  textareaProps,
  actions = [],
  hint,
  suggestions,
  error,
  sticky = false,
}: ChatComposerProps) {
  const input = useRef<HTMLTextAreaElement>(null);
  const hintId = useId();
  const errorId = useId();
  useImperativeHandle(textareaRef, () => input.current!, []);
  useLayoutEffect(() => {
    const textarea = input.current;
    if (!textarea) return;
    const resize = () => {
      textarea.style.height = "0px";
      const height = Math.min(textarea.scrollHeight, 168);
      textarea.style.height = `${height}px`;
      textarea.style.overflowY =
        textarea.scrollHeight > 168 ? "auto" : "hidden";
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
  return (
    <form
      className={`chat-composer${sticky ? " chat-composer-sticky" : ""}`}
      onSubmit={(event) => {
        event.preventDefault();
        if (!disabled && value.trim()) onSubmit();
      }}
    >
      {suggestions && (
        <div className="chat-composer-suggestions">{suggestions}</div>
      )}
      <div className="chat-composer-bar">
        {actions.length > 0 && (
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
              <Plus size={18} aria-hidden="true" />
            </Menu.Trigger>
            <Menu.Portal>
              <Menu.Positioner
                side="top"
                align="start"
                sideOffset={10}
                className="chat-composer-menu-positioner"
              >
                <Menu.Popup
                  className="chat-composer-menu"
                  aria-label="Add to thread"
                >
                  {actions.map((action) => (
                    <Menu.Item
                      key={action.label}
                      className="chat-composer-menu-item"
                      onClick={action.onSelect}
                    >
                      {action.icon}
                      <span>{action.label}</span>
                    </Menu.Item>
                  ))}
                </Menu.Popup>
              </Menu.Positioner>
            </Menu.Portal>
          </Menu.Root>
        )}
        <textarea
          rows={1}
          maxLength={4000}
          {...textareaProps}
          disabled={disabled || textareaProps?.disabled}
          ref={input}
          value={value}
          aria-label={label}
          aria-describedby={
            [
              textareaProps?.["aria-describedby"],
              hint ? hintId : null,
              error ? errorId : null,
            ]
              .filter(Boolean)
              .join(" ") || undefined
          }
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
                value,
              )
            ) {
              event.preventDefault();
              event.currentTarget.form?.requestSubmit();
            }
          }}
        />
        <Button
          className="chat-composer-send"
          size="icon"
          type="submit"
          aria-label={submitLabel}
          disabled={disabled || !value.trim()}
        >
          <ArrowUp size={18} aria-hidden="true" />
        </Button>
      </div>
      {hint && (
        <span id={hintId} className="sr-only">
          {hint}
        </span>
      )}
      {error && (
        <p id={errorId} className="chat-composer-error" role="alert">
          {error}
        </p>
      )}
    </form>
  );
}
