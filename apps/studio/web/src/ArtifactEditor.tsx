import { EditorChoiceMenu } from "./components/EditorChoiceMenu";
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
import Collaboration from "@tiptap/extension-collaboration";
import CollaborationCaret from "@tiptap/extension-collaboration-caret";
import { DocumentProvider, type DocumentStatus } from "./documents/provider";
import { Bold, Italic, Link, Table2, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { safeArtifactLink } from "./artifact-edits.mjs";
import "./artifact-editor.css";
import "./documents/cursors.css";

export type ArtifactEditorValue = { body: string; document: JSONContent };
type Props = {
  body: string;
  document?: JSONContent;
  onChange: (value: ArtifactEditorValue) => void;
  readOnly?: boolean;
  documentId?: string;
  csrfToken?: string;
  onSaveState?: (state: DocumentStatus) => void;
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
  const style = editor.isActive("bulletList")
    ? "bulletList"
    : editor.isActive("orderedList")
      ? "orderedList"
      : editor.isActive("taskList")
        ? "taskList"
        : editor.isActive("blockquote")
          ? "blockquote"
          : editor.isActive("codeBlock")
            ? "codeBlock"
            : String(heading);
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
  ];
  return (
    <BubbleMenu
      editor={editor}
      className="artifact-editor-floating"
      appendTo={menuHost}
      updateDelay={0}
      shouldShow={({ editor: current, view, state }) =>
        current.isEditable &&
        ((!state.selection.empty &&
          !!state.doc
            .textBetween(state.selection.from, state.selection.to)
            .trim()) ||
          current.isActive("table") ||
          !!tableCommandRange(state)) &&
        (view.hasFocus() || menuHost.contains(window.document.activeElement))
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
          <EditorChoiceMenu container={menuHost}
            label="Text style"
            value={style}
            onChange={(value) => {
              const chain = editor.chain().focus().clearNodes();
              if (value === "bulletList") chain.toggleBulletList().run();
              else if (value === "orderedList") chain.toggleOrderedList().run();
              else if (value === "taskList") chain.toggleTaskList().run();
              else if (value === "blockquote") chain.toggleBlockquote().run();
              else if (value === "codeBlock") chain.toggleCodeBlock().run();
              else if (value === "0") chain.clearNodes().setParagraph().run();
              else
                chain
                  .clearNodes()
                  .setHeading({ level: Number(value) as 1 | 2 | 3 })
                  .run();
            }}
            options={[['0','Text'],['1','Heading 1'],['2','Heading 2'],['3','Heading 3'],['bulletList','Bullets'],['orderedList','Numbered list'],['taskList','Checklist'],['blockquote','Quote'],['codeBlock','Code']].map(([value,label]) => ({value,label}))}
          />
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
        </div>
      )}
      {editor.isActive("table") && !selectedText && (
        <EditorChoiceMenu container={menuHost}
          label="Table actions"
          placeholder="Table"
          value=""
          onChange={(value) => {
            const chain = editor.chain().focus();
            switch (value) {
              case "row":
                chain.addRowAfter().run();
                break;
              case "column":
                chain.addColumnAfter().run();
                break;
              case "deleteRow":
                chain.deleteRow().run();
                break;
              case "deleteColumn":
                chain.deleteColumn().run();
                break;
              case "deleteTable":
                chain.deleteTable().run();
                break;
            }
          }}
          options={[["row","Add row"],["column","Add column"],["deleteRow","Delete row"],["deleteColumn","Delete column"],["deleteTable","Delete table"]].map(([value,label]) => ({value,label}))}
        />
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
  documentId,
  csrfToken,
  ...props
}: Props) {
  if (documentId) return <CollaborativeArtifactEditor key={documentId} documentId={documentId} csrfToken={csrfToken} {...props} />;
  return <ArtifactEditorSurface {...props} />;
}

function CollaborativeArtifactEditor({ documentId, csrfToken, ...props }: Props & {documentId:string}) {
  const [provider, setProvider] = useState<DocumentProvider | null>(null);
  const [status, setStatus] = useState<DocumentStatus>("connecting");
  const saveStateRef=useRef(props.onSaveState);saveStateRef.current=props.onSaveState;
  useEffect(() => {
    const connection=new DocumentProvider(documentId, csrfToken, props.readOnly);
    setProvider(connection);
    const unsubscribe=connection.subscribe((next)=>{setStatus(next);saveStateRef.current?.(next);});
    void connection.connect();
    return () => {unsubscribe();connection.destroy();};
  }, [documentId,csrfToken,props.readOnly]);
  return <div data-document-id={documentId} data-save-state={status}>
    {provider?.ready && <ArtifactEditorSurface key={provider.doc.guid} {...props} readOnly={props.readOnly || status==="denied"} provider={provider} />}
    {status==="denied" && <p role="alert">Document access is unavailable. Your unsaved changes remain here until you close this editor.</p>}
    {status==="offline" && <p role="status">Reconnecting. Changes will save when the connection returns.</p>}
    {!provider?.ready && status!=="denied" && <p role="status">Opening document…</p>}
  </div>;
}

function ArtifactEditorSurface({
  body,
  document,
  onChange,
  readOnly = false,
  provider,
}: Props & {provider?:DocumentProvider}) {
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const editor = useEditor({
    extensions: [
      StarterKit.configure({
        ...(provider ? {undoRedo:false} : {}),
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
      ...(provider ? [Collaboration.configure({document:provider.doc,field:"default"}), CollaborationCaret.configure({provider,user:provider.user})] : []),
    ],
    content: provider ? undefined : document || plainDocument(body),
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
