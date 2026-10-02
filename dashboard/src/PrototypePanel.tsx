import { useLocalDraft } from "./components/useLocalDraft";
import { acceptanceChecks } from "./acceptance-checks.mjs";
import { useVersionSelection } from "./components/useVersionSelection";
import { VersionPicker } from "./components/VersionPicker";
import { LifecyclePanel, CheckEvidenceRow } from "./LifecyclePanel";
import { DividedList } from "./components/DividedList";
import { ChatComposer } from "./components/ChatComposer";
import { lifecycleFor, updateLifecycle } from "./lifecycle.mjs";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageContent } from "./components/PageContent";
import { useState } from "react";
import { ChevronRight, FileCode2, RotateCw, ExternalLink } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageTabs } from "./components/PageTabs";
import { Preview } from "./Preview";
import { createThread } from "./workflow.mjs";
import { prototypeInfo } from "./prototype-panel.mjs";
import { jobsFor } from "./jobs.mjs";
import calculatorSource from "./Calculator.tsx?raw";
import calculatorStateSource from "./calculator-state.mjs?raw";
import calculatorStyles from "./calculator.css?raw";
import extraSource from "./ExtraPreviews.tsx?raw";
import previewSource from "./Preview.tsx?raw";
import "./prototype-panel.css";

type Thread = ReturnType<typeof createThread>;
const sourceFiles: Record<string, string> = {
  "Calculator.tsx": calculatorSource,
  "calculator-state.mjs": calculatorStateSource,
  "calculator.css": calculatorStyles,
  "ExtraPreviews.tsx": extraSource,
  "Preview.tsx": previewSource,
};

export function PrototypePanel({
  thread, update,
}: {
  thread: Thread;
  update?: (thread: Thread) => void;
}) {
  const [view, setView] = useState<"preview" | "changes">("preview");
  const [refresh, setRefresh] = useState(0);
  const [notice, setNotice] = useState("");
  const [revising, setRevising] = useState(false);
  const [revisionError, setRevisionError] = useState("");
  const lifecycle = lifecycleFor(thread);
  const [selectedVersion, setSelectedVersion] = useVersionSelection(`${thread.id}:prototype`, "");
  const version = lifecycle.versions.find((v: any) => v.id === selectedVersion) || lifecycle.versions.find((v: any) => v.id === lifecycle.currentVersionId)!;
  const [revisionText, setRevisionText, clearRevision] = useLocalDraft([thread.id,"prototype",version.id,"revision"]);
  const info = prototypeInfo(thread.previewKind, thread.feedback);
  const repository = jobsFor(thread).build.repository;
  return (
    <PageContent spacing="responsive" className="prototype-panel" aria-label="Prototype workspace">
      <PanelContentHeader title="Prototype" titleAccessory={<VersionPicker value={version.id} onChange={setSelectedVersion} versions={lifecycle.versions.map((v: any) => ({value:v.id,label:`v${v.number}${v.id === lifecycle.currentVersionId ? " · Current" : ""}`}))} />} actions={update && <Button size="sm" variant="ghost" disabled={version.id !== lifecycle.currentVersionId} onClick={() => setRevising(!revising)}>{revising ? "Cancel" : "Revise"}</Button>} />
      {revising && version.id === lifecycle.currentVersionId && <ChatComposer value={revisionText} label="Describe the revision" submitLabel="Revise prototype" error={revisionError}
        textareaProps={{placeholder:"What should change?",onChange:event=>setRevisionText(event.target.value),maxLength:4000}}
        onSubmit={() => {if (!revisionText.trim() || !update) return; try {const next=updateLifecycle(thread,{type:"version/create",description:revisionText}); update(next); setSelectedVersion(next.lifecycle.currentVersionId);clearRevision();setRevisionError("");setRevising(false);} catch(e) {setRevisionError((e as Error).message);}}} />}

      <div className="prototype-toolbar">
        <div className="prototype-view-controls">
          <PageTabs
            ariaLabel="Prototype view"
            value={view}
            onChange={setView}
            items={[
              { value: "preview", label: "Preview" },
              { value: "changes", label: "Changes" },
            ]}
          />
        </div>
        <div className="prototype-toolbar-actions panel-muted-actions">
          <Button nativeButton={false} variant="ghost" size="icon-sm" aria-label="Open preview in new tab" title="Open preview in new tab"
            render={<a href={`?preview=${encodeURIComponent(thread.id)}&version=${encodeURIComponent(version.id)}`} target="_blank" rel="noopener noreferrer" />}>
            <ExternalLink size={15} aria-hidden="true" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Refresh preview"
            title="Restart preview"
            onClick={() => {
              setRefresh((value) => value + 1);
              setView("preview");
              setNotice("Preview restarted.");
            }}
          >
            <RotateCw size={15} aria-hidden="true" />
          </Button>
        </div>
      </div>
      <div hidden={view !== "preview"} className="prototype-running">
        {version.preview.status !== "ready" && <p className="prototype-summary" role="status">{({preparing:"Preparing preview",updating:"Updating preview",failed:"Preview failed"} as Record<string,string>)[version.preview.status]}</p>}
        {version.preview.status === "ready" && version.id === lifecycle.currentVersionId && <Preview key={`${version.id}-${refresh}`} thread={{...thread, revision:version.number}} />}
        {version.preview.status === "ready" && version.id !== lifecycle.currentVersionId && <p className="prototype-summary">This preview snapshot is unavailable.</p>}
        {version.preview.checks.length > 0 && <section className="lifecycle-section" aria-label="Acceptance checks"><PanelContentHeader title="Acceptance checks"/><DividedList>{acceptanceChecks(thread, version).map((check:any)=><CheckEvidenceRow key={check.id} {...check}/>)}</DividedList></section>}
      </div>
      <section
        hidden={view !== "changes"}
        className="prototype-changes"
        aria-label="Prototype changes"
      >
        <p className="prototype-summary prototype-summary-lead">{version.id === lifecycle.currentVersionId ? info.summary : version.description}</p>
        {repository && <p className="prototype-summary"><a href={repository} target="_blank" rel="noreferrer">Source repository</a></p>}
        {info.request && version.id === lifecycle.currentVersionId && (
          <div className="prototype-request">
            <span>Requested for v{thread.revision}</span>
            <p>{info.request}</p>
            <small>Not yet implemented.</small>
          </div>
        )}
        <div className="prototype-change-list" hidden={version.id !== lifecycle.currentVersionId}>
          {info.changes.map((change: { id: string; title: string; summary: string; files: string[] }) => (
            <article className="prototype-change" key={change.id}>
              <h3>{change.title}</h3>
              <p>{change.summary}</p>
              <div className="prototype-change-files">
                {change.files.map((filename) => (
                  <SourceFile key={filename} filename={filename} source={sourceFiles[filename]} />
                ))}
              </div>
            </article>
          ))}
        </div>
      </section>
      <LifecyclePanel thread={thread} update={update} versionId={version.id}/>
      <span className="sr-only" role="status">
        {notice}
      </span>
    </PageContent>
  );
}

function SourceFile({ filename, source }: { filename: string; source: string }) {
  const lines = source.trimEnd().split("\n");
  return (
    <details className="prototype-source-file">
      <summary>
        <ChevronRight size={13} className="prototype-file-chevron" aria-hidden="true" />
        <FileCode2 size={14} aria-hidden="true" />
        <span>{filename}</span>
      </summary>
      <div className="prototype-code" role="region" aria-label={`${filename} source code`} tabIndex={0}>
        <pre><code>{lines.map((line, index) => (
          <span className="prototype-code-line" key={index}>
            <span className="prototype-line-number" aria-hidden="true">{index + 1}</span>
            <span>{line || " "}</span>
          </span>
        ))}</code></pre>
      </div>
    </details>
  );
}
