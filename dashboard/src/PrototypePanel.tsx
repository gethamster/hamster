import { useId, useState, type ReactNode } from "react";
import { RotateCw } from "lucide-react";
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
  onReviewRelease,
  pinControl,
}: {
  thread: Thread;
  onReviewRelease: () => void;
  pinControl?: ReactNode;
}) {
  const [view, setView] = useState<"preview" | "changes">("preview");
  const [refresh, setRefresh] = useState(0);
  const [selectedFile, setSelectedFile] = useState("");
  const [notice, setNotice] = useState("");
  const fileId = useId();
  const info = prototypeInfo(thread.previewKind, thread.feedback);
  const repository = jobsFor(thread).build.repository;
  const filename = info.files.includes(selectedFile)
    ? selectedFile
    : info.files[0];
  const lines = sourceFiles[filename].trimEnd().split("\n");
  return (
    <section className="prototype-panel" aria-label="Prototype workspace">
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
          {pinControl}
          <Button variant="outline" size="sm" onClick={onReviewRelease}>
            {thread.phase === "released" ? "View release" : "Review release"}
          </Button>
        </div>
      </div>
      <div hidden={view !== "preview"} className="prototype-running">
        <Preview key={refresh} thread={thread} />
      </div>
      <section
        hidden={view !== "changes"}
        className="prototype-changes"
        aria-label="Prototype source"
      >
        <p className="prototype-summary">{info.summary}</p>
        {repository && <p className="prototype-summary"><a href={repository} target="_blank" rel="noreferrer">Source repository</a></p>}
        {info.request && (
          <div className="prototype-request">
            <span>Recorded request for v{thread.revision}</span>
            <p>{info.request}</p>
            <small>This request has not changed the sample source.</small>
          </div>
        )}
        <div className="prototype-source-heading">
          <label htmlFor={fileId}>Source file</label>
          <select
            id={fileId}
            value={filename}
            onChange={(event) => setSelectedFile(event.target.value)}
          >
            {info.files.map((file: string) => (
              <option key={file} value={file}>
                {file}
              </option>
            ))}
          </select>
          <span>{lines.length} lines</span>
        </div>
        <div
          className="prototype-code"
          role="region"
          aria-label={`${filename} source code`}
          tabIndex={0}
        >
          <pre>
            <code>
              {lines.map((line, index) => (
                <span className="prototype-code-line" key={index}>
                  <span className="prototype-line-number" aria-hidden="true">
                    {index + 1}
                  </span>
                  <span>{line || " "}</span>
                </span>
              ))}
            </code>
          </pre>
        </div>
        <p className="prototype-source-note">
          Actual source for this local sample. Not a branch diff.
        </p>
      </section>
      <span className="sr-only" role="status">
        {notice}
      </span>
    </section>
  );
}
