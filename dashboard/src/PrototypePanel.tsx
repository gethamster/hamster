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
  thread,
}: {
  thread: Thread;
}) {
  const [view, setView] = useState<"preview" | "changes">("preview");
  const [refresh, setRefresh] = useState(0);
  const [notice, setNotice] = useState("");
  const info = prototypeInfo(thread.previewKind, thread.feedback);
  const repository = jobsFor(thread).build.repository;
  return (
    <PageContent spacing="responsive" className="prototype-panel" aria-label="Prototype workspace">
      <div className="prototype-toolbar">
        <div className="prototype-view-controls">
          <span className="prototype-version">v{thread.revision}</span>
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
        <div className="prototype-toolbar-actions">
          <Button nativeButton={false} variant="ghost" size="icon-sm" aria-label="Open preview in new tab" title="Open preview in new tab"
            render={<a href={`?preview=${encodeURIComponent(thread.id)}`} target="_blank" rel="noopener noreferrer" />}>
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
        <Preview key={refresh} thread={thread} />
      </div>
      <section
        hidden={view !== "changes"}
        className="prototype-changes"
        aria-label="Prototype changes"
      >
        <p className="prototype-source-note">Summary of the running sample. Source is available below each change.</p>
        {repository && <p className="prototype-summary"><a href={repository} target="_blank" rel="noreferrer">Source repository</a></p>}
        {info.request && (
          <div className="prototype-request">
            <span>Recorded request for v{thread.revision}</span>
            <p>{info.request}</p>
            <small>This request has not changed the sample source.</small>
          </div>
        )}
        <div className="prototype-change-list">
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
        <p className="prototype-source-note">
          Actual source for this local sample. Not a branch diff.
        </p>
      </section>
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
        <small>{lines.length} lines</small>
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
