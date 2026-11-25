import { useEffect, useId, useState } from "react";
import { ArrowLeft, ChevronRight, FileCheck2, History } from "lucide-react";
import { KnowledgeVersions, VersionDiff, versionLabel } from "./KnowledgeVersions";
import { MarkdownView } from "./MarkdownView";
import { documentBody, splitFrontmatter } from "./markdown.mjs";
import { receiptSentence } from "./knowledge.mjs";
import { PageTabs } from "./components/PageTabs";
import { DocumentByline } from "./components/DocumentByline";
import { DocumentShareAction } from "./components/DocumentShareAction";
import { DocumentOverflowMenu } from "./components/DocumentOverflowMenu";
import { InlineDocumentField } from "./components/InlineDocumentField";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PeopleList } from "./components/PeopleList";
import { Button } from "./components/ui/button";
import { Card } from "./components/ui/card";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "./components/ui/collapsible";
import { Field, FieldLabel } from "./components/ui/field";
import { Item, ItemActions, ItemContent, ItemDescription, ItemGroup, ItemMedia, ItemTitle } from "./components/ui/item";
import { Textarea } from "./components/ui/textarea";
import { useKnowledgeDraft } from "./useKnowledgeDraft";
import type { DocumentView } from "./knowledge-types";
import { TermFacts } from "./TermFacts";
import { TermAnchors } from "./TermAnchors";

type View = "document" | "activity" | "people" | "links";
/** Small muted text under the document: notes, rationales, the empty Links line. */
const meta = "text-xs text-muted-foreground wrap-anywhere";
const actionsRow = "mt-4 flex flex-wrap items-center gap-2";
export function KnowledgeDocument({ view, projectId, orgId, currentUserId, onShared, onClose, onSaved, rationale, setRationale, decisionError, pending: busy, open, decide, version = null, pinned = false, active = true }: {
  view: DocumentView; projectId: string; active?: boolean; onClose: () => void; onSaved: (view: DocumentView) => void;
  /** Who may be shared with (the organization's people), and who is sharing. */ orgId: string; currentUserId: string; onShared: () => void;
  rationale: string; setRationale: (value: string) => void; decisionError: string; pending: boolean;
  /** A version link's revision: the history opens at it. */ version?: string | null;
  /** The link named a revision, as links did before: the page notes it shows the current version. */ pinned?: boolean;
  open: (id: string) => void; decide: (action: "accept" | "reject" | "retire", file?: string) => Promise<void>;
}) {
  const [section, setSection] = useState<View>("document");
  const decisionErrorId = useId();
  const draft = useKnowledgeDraft(projectId, view, onSaved);
  const [versions, setVersions] = useState(() => !!version);
  useEffect(() => { if (version) setVersions(true); }, [version]);
  const [showPending, setShowPending] = useState(false);
  const pending = view.pending;
  // The page always shows the current version; old versions are read only in the history.
  const decidable = view.canDecide && view.document.standing === "proposed";
  const retirable = view.canDecide && view.document.standing === "accepted";
  const unsaved = draft.title !== (view.document.title || "") || draft.content !== splitFrontmatter(view.document.content).body;
  const contributors = view.contributors ?? [...new Map(view.history.filter(entry => entry.actorId).map(entry => [entry.actorId!, { id: entry.actorId!, name: entry.actor }])).values()];
  const reasonId = useId();
  const reasonField = <>
    <Field className="document-review-note gap-2">
      <FieldLabel htmlFor={reasonId}>Reason (optional)</FieldLabel>
      <Textarea id={reasonId} className="min-h-24 resize-none pointer-coarse:text-base" value={rationale} maxLength={4000} aria-describedby={decisionError ? decisionErrorId : undefined} onChange={event => setRationale(event.target.value)} />
    </Field>
    {decisionError && <p id={decisionErrorId} role="alert" className="mt-2 text-sm text-destructive">{decisionError}</p>}
  </>;
  return <section className="knowledge-document mx-auto w-full max-w-180">
    <div className="flex items-center justify-between gap-2 border-b pb-3">
      <Button variant="ghost" size="sm" onClick={onClose}><ArrowLeft size={16} />Knowledge</Button>
      <div className="flex items-center gap-1">
        {view.history.length > 0 && <Button variant="outline" size="sm" className="knowledge-version-badge" aria-label="Version history" onClick={() => setVersions(true)}><History size={16} />{versionLabel(view, 0) ?? "History"}</Button>}
        <DocumentShareAction projectId={projectId} documentId={view.document.id} orgId={orgId} standing={view.document.standing}
          currentUserId={currentUserId} sharedWith={view.sharedWith ?? []} onShared={onShared} />
        <DocumentOverflowMenu title={view.document.title || view.document.path} content={view.document.content} path={view.document.path} revision={view.revision} documentId={view.document.id} />
      </div>
    </div>
    <PageTabs<View> ariaLabel="Knowledge document views" value={section} onChange={setSection} items={[
      { value: "document", label: "Document" }, { value: "links", label: "Links" },
      { value: "activity", label: "Activity" }, { value: "people", label: "People" },
    ]} />
    {pinned && <p className={`${meta} mb-4`} role="status">This link named an earlier version. This is the current version; earlier ones are in the version history.</p>}
    <KnowledgeVersions view={view} projectId={projectId} open={versions} onOpenChange={setVersions} initial={version} />
    {section === "document" && <>
      <PanelContentHeader title={<InlineDocumentField title value={draft.title} onChange={draft.setTitle} onCommit={() => void draft.save()}
        label="Document title" placeholder="Untitled" readOnly={draft.locked} />} />
      <DocumentByline type={view.document.type} standing={view.document.standing} proposedBy={view.proposedBy} waitingOn={view.waitingOn} />
      {view.document.term && <TermFacts term={view.document.term} />}
      {view.document.term && view.document.term.represents.length > 0 && <TermAnchors active={active} projectId={projectId} termId={view.document.id} />}
      <InlineDocumentField value={draft.content} onChange={draft.setContent} onCommit={() => void draft.save()} label="Document content" placeholder="Start writing"
        readOnly={draft.locked} renderValue={content => <MarkdownView content={documentBody(splitFrontmatter(content).body).body} frontmatter={false} />} />
      {pending && <Card size="sm" className="my-4 bg-muted px-4" role="region" aria-label="Changes proposed">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1"><strong className="font-medium">Changes proposed</strong><span className={meta}>The accepted text stays current until a person accepts them.</span>
          <Button variant="ghost" size="sm" className="ml-auto" aria-expanded={showPending} onClick={() => setShowPending(value => !value)}>{showPending ? "Hide diff" : "View diff"}</Button></div>
        {pending.rationale && <p className={meta}>{pending.rationale}</p>}
        {showPending && <VersionDiff before={splitFrontmatter(view.document.content).body} after={splitFrontmatter(pending.content).body} />}
        {view.canDecide && <>
          {reasonField}
          <div className={actionsRow}><Button disabled={busy || unsaved} onClick={() => void decide("accept", pending.id)}>Accept changes</Button><Button variant="outline" disabled={busy || unsaved} onClick={() => void decide("reject", pending.id)}>Reject changes</Button></div>
        </>}
      </Card>}
      {decidable && <>
        <p className="mt-6 mb-4 text-sm font-medium">Use this version as guidance for agents working on this project?</p>
        {reasonField}
        <div className={actionsRow}><Button disabled={busy || unsaved} onClick={() => void decide("accept")}>Use as guidance</Button><Button variant="outline" disabled={busy || unsaved} onClick={() => void decide("reject")}>Reject proposal</Button></div>
      </>}
      {retirable && <Collapsible className="mt-6 border-t pt-3">
        <CollapsibleTrigger render={<Button variant="ghost" size="sm" className="group/guidance -ml-2.5 text-muted-foreground" />}>
          <ChevronRight className="transition-transform group-data-panel-open/guidance:rotate-90" aria-hidden="true" />Guidance settings
        </CollapsibleTrigger>
        <CollapsibleContent className="pt-3">
          {reasonField}
          <div className={actionsRow}><Button variant="outline" disabled={busy} onClick={() => void decide("retire")}>Stop using as guidance</Button><span className={meta}>Stopping keeps its history.</span></div>
        </CollapsibleContent>
      </Collapsible>}
    </>}
    {draft.error && <div className="my-4 flex flex-wrap items-center gap-2 text-sm text-destructive" role="alert"><p className="basis-full">{draft.error}</p><Button size="sm" variant="secondary" onClick={() => void draft.save()}>Retry</Button><Button size="sm" variant="ghost" onClick={() => void draft.discard()}>Discard my changes</Button></div>}
    {section === "people" && <><PanelContentHeader title="People" /><PeopleList people={contributors} /></>}
    {section === "activity" && <>
      <PanelContentHeader title="Activity" />
      <ItemGroup className="document-activity gap-0">{view.history.map(entry => <Item key={entry.revision} size="sm" className="px-0" role="listitem">
        <ItemMedia variant="icon" className="text-muted-foreground"><History aria-hidden="true" /></ItemMedia>
        <ItemContent className="gap-0.5"><ItemTitle>{entry.actor}</ItemTitle><ItemDescription className="text-xs"><time dateTime={entry.at}>{new Date(entry.at).toLocaleString()}</time></ItemDescription></ItemContent>
      </Item>)}</ItemGroup>
      {view.receipts.length > 0 && <ItemGroup className="document-activity mt-2 gap-0 border-t pt-2">{view.receipts.map(receipt => <Item key={receipt.id} size="sm" className="px-0" role="listitem">
        <ItemMedia variant="icon" className="text-muted-foreground"><FileCheck2 aria-hidden="true" /></ItemMedia>
        <ItemContent className="gap-0.5"><ItemTitle>{receipt.actor}</ItemTitle>
          <ItemDescription className="line-clamp-none text-xs">{receiptSentence(receipt)} · <time dateTime={receipt.at}>{new Date(receipt.at).toLocaleString()}</time></ItemDescription>
          {receipt.rationale && <p className="text-sm wrap-anywhere">{receipt.rationale}</p>}</ItemContent>
      </Item>)}</ItemGroup>}
    </>}
    {section === "links" && <><PanelContentHeader title="Links" />{!view.links.outgoing.length && !view.links.backlinks.length && !view.links.unresolved.length && <p className={meta}>No linked documents.</p>}
      <ItemGroup className="knowledge-links gap-0">
        {[...view.links.outgoing.map(link => ({ key: `out-${link.rel}-${link.document.id}`, link, label: link.rel })),
          ...view.links.backlinks.map(link => ({ key: `in-${link.rel}-${link.document.id}`, link, label: "Links here" }))].map(({ key, link, label }) =>
          <Item key={key} size="sm" className="relative -mx-2 w-[calc(100%+--spacing(4))] px-2 hover:bg-hover-solid has-focus-visible:bg-hover-solid" role="listitem">
            <ItemContent className="min-w-0">
              <ItemTitle className="line-clamp-none w-full wrap-anywhere"><button type="button" className="cursor-pointer text-left after:absolute after:inset-0 focus-visible:outline-none" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</button></ItemTitle>
            </ItemContent>
            <ItemActions className="text-xs text-muted-foreground">{label}</ItemActions>
          </Item>)}
        {view.links.unresolved.map(link => <Item key={`missing-${link.rel}-${link.target}`} size="sm" className="-mx-2 w-[calc(100%+--spacing(4))] px-2 text-muted-foreground" role="listitem">
          <ItemContent className="min-w-0 wrap-anywhere">{link.target}</ItemContent><ItemActions className="text-xs">Not found</ItemActions>
        </Item>)}
      </ItemGroup></>}
  </section>;
}
