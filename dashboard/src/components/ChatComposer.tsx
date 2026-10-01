import type { ReactNode, Ref, TextareaHTMLAttributes } from "react";
import { Button } from "@/components/ui/button";
import "./chat.css";

type ChatComposerProps = {
  value: string;
  label: string;
  onSubmit: () => void;
  textareaRef?: Ref<HTMLTextAreaElement>;
  textareaProps?: Omit<
    TextareaHTMLAttributes<HTMLTextAreaElement>,
    "value" | "aria-label"
  >;
  hint?: ReactNode;
  suggestions?: ReactNode;
  error?: string;
  sticky?: boolean;
};

export function ChatComposer({
  value,
  label,
  onSubmit,
  textareaRef,
  textareaProps,
  hint,
  suggestions,
  error,
  sticky = false,
}: ChatComposerProps) {
  return (
    <form
      className={`chat-composer${sticky ? " chat-composer-sticky" : ""}`}
      onSubmit={(event) => {
        event.preventDefault();
        onSubmit();
      }}
    >
      <textarea
        rows={3}
        maxLength={4000}
        {...textareaProps}
        ref={textareaRef}
        value={value}
        aria-label={label}
      />
      {suggestions}
      <div className="chat-composer-actions">
        <span>{hint}</span>
        <Button
          size="sm"
          type="submit"
          aria-label="Send message"
          disabled={!value.trim()}
        >
          Send
        </Button>
      </div>
      {error && (
        <p className="chat-composer-error" role="alert">
          {error}
        </p>
      )}
    </form>
  );
}
