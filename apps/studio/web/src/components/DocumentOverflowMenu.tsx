import { useState } from "react";
import { Menu } from "@base-ui/react/menu";
import { Code2, Copy, MoreHorizontal } from "lucide-react";
import { ActionMenuContent } from "./ActionMenuContent";
import { Button } from "./ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "./ui/dialog";
import { toast } from "./ui/sonner";

/** The document's secondary actions: its raw source (frontmatter included) for agents and power
 * users, copying its path or id, and where it lives (path and revision). */
export function DocumentOverflowMenu({ title, content, path, revision, documentId }: {
  title: string;
  content: string;
  path?: string | null;
  revision?: string | null;
  documentId?: string;
}) {
  const [source, setSource] = useState(false);
  const where = [path, revision && `revision ${revision.slice(0, 8)}`].filter(Boolean).join(" · ");
  async function copy(text: string, what: string) {
    try { await navigator.clipboard.writeText(text); toast.success(`${what} copied.`, { id: "document:copy" }); }
    catch { toast.error(`The ${what.toLowerCase()} could not be copied.`, { id: "document:copy" }); }
  }
  return <>
    <Menu.Root>
      <Menu.Trigger render={<Button variant="ghost" size="icon-sm" className="text-muted-foreground hover:text-foreground" />}
        aria-label="More document actions" title="More">
        <MoreHorizontal size={16} aria-hidden="true" />
      </Menu.Trigger>
      <ActionMenuContent label="Document actions" side="bottom" align="end">
        <Menu.Item className="action-menu-item" onClick={() => setSource(true)}>
          <Code2 size={16} aria-hidden="true" />View source
        </Menu.Item>
        {path && <Menu.Item className="action-menu-item" onClick={() => void copy(path, "Path")}>
          <Copy size={16} aria-hidden="true" />Copy path
        </Menu.Item>}
        {documentId && <Menu.Item className="action-menu-item" onClick={() => void copy(documentId, "Document ID")}>
          <Copy size={16} aria-hidden="true" />Copy document ID
        </Menu.Item>}
        {where && <p className="px-2 pt-1 pb-0.5 text-xs text-muted-foreground break-all" data-testid="document-location">{where}</p>}
      </ActionMenuContent>
    </Menu.Root>
    <Dialog open={source} onOpenChange={setSource}>
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>Source</DialogTitle>
          <DialogDescription>{title}{where && ` · ${where}`}</DialogDescription>
        </DialogHeader>
        <pre className="max-h-[60vh] overflow-auto rounded-md bg-muted p-3 text-xs whitespace-pre-wrap break-words" aria-label="Document source">{content}</pre>
      </DialogContent>
    </Dialog>
  </>;
}
