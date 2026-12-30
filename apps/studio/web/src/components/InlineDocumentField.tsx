import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { isInputMethodKey } from "./input-method.mjs";
import "./inline-document-field.css";

/** Plain-text editing on the document surface, without replacing its typography. */
export function InlineDocumentField({ value, onChange, onCommit, label, placeholder, title = false, readOnly = false, autoFocus = false, errorId, renderValue }: {
  value: string; onChange: (value: string) => void; onCommit?: () => void;
  label: string; placeholder: string; title?: boolean; readOnly?: boolean; autoFocus?: boolean;
  /** The id of the message that says what is wrong with this field, while one shows. */
  errorId?: string;
  renderValue?: (value: string) => ReactNode;
}) {
  const [editing, setEditing] = useState(autoFocus && !readOnly);
  const element = useRef<HTMLElement>(null);
  const Tag = title ? "h2" : "div";
  useLayoutEffect(() => {
    if (!editing || !element.current) return;
    element.current.textContent = value;
    element.current.focus();
    const selection = window.getSelection();
    const range = document.createRange();
    range.selectNodeContents(element.current);
    range.collapse(false);
    selection?.removeAllRanges(); selection?.addRange(range);
  }, [editing]);
  const classes = `inline-document-field ${title ? "inline-document-title" : "inline-document-body"}`;
  if (editing && !readOnly) return <Tag key="editor" ref={node => { element.current = node; }}
    className={classes} contentEditable="plaintext-only" suppressContentEditableWarning
    role="textbox" aria-label={label} aria-multiline={!title} aria-invalid={errorId ? true : undefined} aria-describedby={errorId} data-placeholder={placeholder}
    onInput={event => onChange(title ? event.currentTarget.innerText.replace(/\s*\n\s*/g, " ") : event.currentTarget.innerText)}
    onBlur={() => { setEditing(false); onCommit?.(); }}
    onKeyDown={event => { if (title && event.key === "Enter" && !isInputMethodKey(event.nativeEvent)) { event.preventDefault(); event.currentTarget.blur(); } }} />;
  return <Tag key="display" className={classes} role={readOnly ? undefined : "button"} tabIndex={readOnly ? undefined : 0}
    aria-label={readOnly ? undefined : label} aria-describedby={errorId} onClick={event => { if (!readOnly && !(event.target as Element).closest("a")) setEditing(true); }}
    onKeyDown={event => { if (!readOnly && (event.key === "Enter" || event.key === " ")) { event.preventDefault(); setEditing(true); } }}>
    {value ? renderValue?.(value) ?? value : <span className="inline-document-placeholder">{placeholder}</span>}
  </Tag>;
}
