import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { MarkdownView } from "./MarkdownView";
import { splitFrontmatter } from "./markdown.mjs";
import { failedReadOutcome } from "./api-errors.mjs";
import { LoadingPulse } from "./components/LoadingPulse";
import type { DocumentView } from "./knowledge-types";

/** A miniature of the actual document; visible cards share the reader's authorized cache. */
export function KnowledgePreview({ options, active, title }: {
  options: { queryKey: readonly unknown[]; queryFn: ({ signal }: { signal: AbortSignal }) => Promise<DocumentView> };
  active: boolean; title: string;
}) {
  const element = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    const observer = new IntersectionObserver(entries => {
      setVisible(entries.some(entry => entry.isIntersecting));
    });
    if (element.current) observer.observe(element.current);
    return () => observer.disconnect();
  }, []);
  const document = useQuery({ ...options, enabled: active && visible });
  const refused = document.error && failedReadOutcome(document.error, { shown: !!document.data, started: false }) === "refused";
  return <div ref={element} className="h-full w-full overflow-hidden bg-background" aria-hidden="true" inert>
    {refused || (!document.data && document.error) ? <div className="flex h-full items-center justify-center p-4 text-center text-xs text-muted-foreground">Preview unavailable</div>
      : !document.data ? <LoadingPulse label="Loading preview…" />
      : <div className="w-[300%] origin-top-left scale-33 p-6"><MarkdownView content={splitFrontmatter(document.data.document.content).body} omitTitle={title} frontmatter={false} /></div>}
  </div>;
}
