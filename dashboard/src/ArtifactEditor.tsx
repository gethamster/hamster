import { useEffect, useRef, useState } from "react";
import {
  EditorContent,
  useEditor,
  useEditorState,
  type Editor,
  type JSONContent,
} from "@tiptap/react";
import { BubbleMenu } from "@tiptap/react/menus";
import StarterKit from "@tiptap/starter-kit";
import { TableKit } from "@tiptap/extension-table";
import TaskList from "@tiptap/extension-task-list";
import TaskItem from "@tiptap/extension-task-item";
import {
  Bold,
  Italic,
  Underline,
  Strikethrough,
  List,
  ListOrdered,
  ListChecks,
  Link,
  Quote,
  Table2,
  Code2,
  type LucideIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { safeArtifactLink } from "./artifact-edits.mjs";
import "./artifact-editor.css";

export type ArtifactEditorValue = { body: string; document: JSONContent };
type Props = {
  body: string;
  document?: JSONContent;
  onChange: (value: ArtifactEditorValue) => void;
  readOnly?: boolean;
};

export const plainDocument = (body: string): JSONContent => ({
  type: "doc",
  content: body.split(/\n/).map((text) => ({
    type: "paragraph",
    ...(text ? { content: [{ type: "text", text }] } : {}),
  })),
});

function EditorAction({
  label,
  icon: Icon,
  active,
  disabled,
  onClick,
}: {
  label: string;
  icon: LucideIcon;
  active?: boolean;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <Button
      type="button"
      size="icon-sm"
      variant={active ? "secondary" : "ghost"}
      title={label}
      aria-label={label}
      aria-pressed={active}
      disabled={disabled}
      onMouseDown={(event) => event.preventDefault()}
      onClick={onClick}
    >
      <Icon size={16} aria-hidden="true" />
    </Button>
  );
}

function tableCommandRange(state: Editor["state"]) {
  const { $from, empty } = state.selection;
  const text = $from.parent.textContent.slice(0, $from.parentOffset);
  return empty && text.startsWith("/") && "/table".startsWith(text)
    ? { from: $from.start(), to: $from.pos }
    : null;
}

function EditorToolbar({ editor }: { editor: Editor }) {
  const [linkOpen, setLinkOpen] = useState(false);
  const [menuHost] = useState(() => window.document.createElement("div"));
  useEffect(() => {
    window.document.body.appendChild(menuHost);
    return () => menuHost.remove();
  }, [menuHost]);
  const [url, setUrl] = useState("");
  const [error, setError] = useState("");
  useEffect(() => {
    editor.view.dispatch(
      editor.state.tr.setMeta("bubbleMenu", "updatePosition"),
    );
  }, [editor, linkOpen, error]);
  useEditorState({
    editor,
    selector: ({ editor: current }) => ({
      selection: `${current.state.selection.from}:${current.state.selection.to}`,
      command: tableCommandRange(current.state),
      active: [
        "bold",
        "italic",
        "underline",
        "strike",
        "bulletList",
        "orderedList",
        "taskList",
        "blockquote",
        "codeBlock",
        "link",
        "table",
      ].map((name) => current.isActive(name)),
      heading: current.getAttributes("heading").level,
      undo: current.can().undo(),
      redo: current.can().redo(),
    }),
  });
  const pane = editor.view.dom.closest(
    ".reorderable-panel",
  ) as HTMLElement | null;
  const scrollArea = editor.view.dom.closest(
    ".artifact-document-scroll",
  ) as HTMLElement | null;
  const boundary = scrollArea || pane || editor.view.dom;
  const selectedText =
    !editor.state.selection.empty &&
    !!editor.state.doc
      .textBetween(editor.state.selection.from, editor.state.selection.to)
      .trim();
  const tableCommand = tableCommandRange(editor.state);
  useEffect(() => {
    const ownsFocus = (target: EventTarget | null) =>
      target instanceof Node &&
      (editor.view.dom.contains(target) || menuHost.contains(target));
    const updateVisibility = () => {
      const bounds = boundary.getBoundingClientRect();
      const selection = editor.view.coordsAtPos(editor.state.selection.head);
      menuHost.hidden =
        !ownsFocus(window.document.activeElement) ||
        selection.bottom < bounds.top ||
        selection.top > bounds.bottom;
    };
    const handleOutside = (event: Event) => {
      if (!ownsFocus(event.target)) {
        menuHost.hidden = true;
        setLinkOpen(false);
        setError("");
      } else {
        updateVisibility();
      }
    };
    boundary.addEventListener("scroll", updateVisibility);
    window.document.addEventListener("pointerdown", handleOutside, true);
    window.document.addEventListener("focusin", handleOutside);
    editor.on("selectionUpdate", updateVisibility);
    return () => {
      boundary.removeEventListener("scroll", updateVisibility);
      window.document.removeEventListener("pointerdown", handleOutside, true);
      window.document.removeEventListener("focusin", handleOutside);
      editor.off("selectionUpdate", updateVisibility);
    };
  }, [boundary, editor, menuHost]);
  const heading =
    [1, 2, 3].find((level) => editor.isActive("heading", { level })) || 0;
  const actions = [
    {
      label: "Bold",
      icon: Bold,
      active: editor.isActive("bold"),
      onClick: () => editor.chain().focus().toggleBold().run(),
    },
    {
      label: "Italic",
      icon: Italic,
      active: editor.isActive("italic"),
      onClick: () => editor.chain().focus().toggleItalic().run(),
    },
    {
      label: "Underline",
      icon: Underline,
      active: editor.isActive("underline"),
      onClick: () => editor.chain().focus().toggleUnderline().run(),
    },
    {
      label: "Strikethrough",
      icon: Strikethrough,
      active: editor.isActive("strike"),
      onClick: () => editor.chain().focus().toggleStrike().run(),
    },
    {
      label: "Bullet list",
      icon: List,
      active: editor.isActive("bulletList"),
      onClick: () => editor.chain().focus().toggleBulletList().run(),
    },
    {
      label: "Numbered list",
      icon: ListOrdered,
      active: editor.isActive("orderedList"),
      onClick: () => editor.chain().focus().toggleOrderedList().run(),
    },
    {
      label: "Checklist",
      icon: ListChecks,
      active: editor.isActive("taskList"),
      onClick: () => editor.chain().focus().toggleTaskList().run(),
    },
    {
      label: "Quote",
      icon: Quote,
      active: editor.isActive("blockquote"),
      onClick: () => editor.chain().focus().toggleBlockquote().run(),
    },
    {
      label: "Code block",
      icon: Code2,
      active: editor.isActive("codeBlock"),
      onClick: () => editor.chain().focus().toggleCodeBlock().run(),
    },
  ];
  return (
    <BubbleMenu
      editor={editor}
      className="artifact-editor-floating"
      appendTo={menuHost}
      updateDelay={0}
      shouldShow={({ editor: current, view, state, element }) =>
        current.isEditable &&
        ((!state.selection.empty &&
          !!state.doc
            .textBetween(state.selection.from, state.selection.to)
            .trim()) ||
          current.isActive("table") ||
          !!tableCommandRange(state)) &&
        (view.hasFocus() || element.contains(window.document.activeElement))
      }
      options={{
        strategy: "fixed",
        placement: "top",
        offset: 8,
        flip: { boundary, padding: 8 },
        shift: { boundary, padding: 8 },
        size: {
          boundary,
          padding: 8,
          apply: ({ availableWidth, elements }) => {
            elements.floating.style.maxWidth = `${Math.max(0, Math.min(480, availableWidth, boundary.clientWidth - 16))}px`;
          },
        },
        scrollTarget: scrollArea || pane || window,
        onHide: () => {
          setLinkOpen(false);
          setError("");
        },
      }}
    >
      {tableCommand && (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onMouseDown={(event) => event.preventDefault()}
          onClick={() =>
            editor
              .chain()
              .focus()
              .deleteRange(tableCommand)
              .insertTable({ rows: 3, cols: 3, withHeaderRow: true })
              .run()
          }
        >
          <Table2 size={16} />
          Table
        </Button>
      )}
      {selectedText && (
        <div
          className="artifact-editor-toolbar"
          role="group"
          aria-label="Document formatting"
        >
          <select
            aria-label="Text style"
            value={heading}
            onChange={(event) => {
              const level = Number(event.target.value);
              if (!level) editor.chain().focus().setParagraph().run();
              else
                editor
                  .chain()
                  .focus()
                  .toggleHeading({ level: level as 1 | 2 | 3 })
                  .run();
            }}
          >
            <option value={0}>Text</option>
            <option value={1}>Heading 1</option>
            <option value={2}>Heading 2</option>
            <option value={3}>Heading 3</option>
          </select>
          {actions.map((action) => (
            <EditorAction key={action.label} {...action} />
          ))}
          <EditorAction
            label="Link"
            icon={Link}
            active={editor.isActive("link")}
            onClick={() => {
              setUrl(editor.getAttributes("link").href || "");
              setError("");
              setLinkOpen(!linkOpen);
            }}
          />
          <EditorAction
            label="Insert table"
            icon={Table2}
            onClick={() =>
              editor
                .chain()
                .focus()
                .insertTable({ rows: 3, cols: 3, withHeaderRow: true })
                .run()
            }
          />
        </div>
      )}
      {editor.isActive("table") && (
        <div
          className="artifact-editor-table-actions"
          role="group"
          aria-label="Table editing"
        >
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => editor.chain().focus().addRowAfter().run()}
          >
            Add row
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => editor.chain().focus().addColumnAfter().run()}
          >
            Add column
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => editor.chain().focus().deleteRow().run()}
          >
            Delete row
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => editor.chain().focus().deleteColumn().run()}
          >
            Delete column
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => editor.chain().focus().deleteTable().run()}
          >
            Delete table
          </Button>
        </div>
      )}
      {linkOpen && (
        <div
          className="artifact-editor-link"
          role="group"
          aria-label="Edit link"
        >
          <Input
            autoFocus
            aria-label="Link URL"
            placeholder="https://"
            value={url}
            onChange={(event) => {
              setUrl(event.target.value);
              setError("");
            }}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                setLinkOpen(false);
                editor.commands.focus();
              }
            }}
          />
          <Button
            type="button"
            size="sm"
            onClick={() => {
              const href = url.trim();
              if (!safeArtifactLink(href)) {
                setError(
                  "Enter a valid http, https, or mailto link without embedded credentials.",
                );
                return;
              }
              editor
                .chain()
                .focus()
                .extendMarkRange("link")
                .setLink({ href })
                .run();
              setLinkOpen(false);
            }}
          >
            Apply
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              editor.chain().focus().extendMarkRange("link").unsetLink().run();
              setLinkOpen(false);
            }}
          >
            Remove
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              setLinkOpen(false);
              editor.commands.focus();
            }}
          >
            Cancel
          </Button>
          {error && <p role="alert">{error}</p>}
        </div>
      )}
    </BubbleMenu>
  );
}

/** Mount with the artifact id as its key; saves never replace the active selection. */
export function ArtifactEditor({
  body,
  document,
  onChange,
  readOnly = false,
}: Props) {
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const editor = useEditor({
    extensions: [
      StarterKit.configure({
        heading: { levels: [1, 2, 3] },
        link: {
          openOnClick: false,
          protocols: ["http", "https", "mailto"],
          isAllowedUri: safeArtifactLink,
          shouldAutoLink: safeArtifactLink,
        },
      }),
      TableKit.configure({ table: { resizable: true } }),
      TaskList,
      TaskItem.configure({ nested: true }),
    ],
    content: document || plainDocument(body),
    editable: !readOnly,
    editorProps: {
      handleKeyDown: (view, event) => {
        const range = tableCommandRange(view.state);
        if (range && (event.key === "Enter" || event.key === "Tab")) {
          event.preventDefault();
          editor
            ?.chain()
            .deleteRange(range)
            .insertTable({ rows: 3, cols: 3, withHeaderRow: true })
            .run();
          return true;
        }
        return false;
      },
      attributes: {
        role: "textbox",
        "aria-label": "Document content",
        "aria-multiline": "true",
        spellcheck: "true",
      },
    },
    onUpdate: ({ editor: current }) =>
      onChangeRef.current({
        body: current.getText({ blockSeparator: "\n\n" }),
        document: current.getJSON(),
      }),
  });
  useEffect(() => {
    editor?.setEditable(!readOnly, false);
  }, [editor, readOnly]);
  if (!editor) return null;
  return (
    <div className="artifact-editor">
      {!readOnly && <EditorToolbar editor={editor} />}
      <EditorContent editor={editor} />
    </div>
  );
}
