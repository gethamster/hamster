import { ChatComposer } from "./components/ChatComposer";
import { PageContent } from "./components/PageContent";
import { PageHeader } from "./components/PageHeader";

import { ThreadHierarchyFields, type ThreadKind, type HierarchyChoice } from "./components/ThreadHierarchyFields";

type NewThreadPageProps = {
  kind: ThreadKind;
  parentId: string | null;
  parents: HierarchyChoice[];
  onKind: (kind: ThreadKind) => void;
  onParent: (id: string | null) => void;
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
};

export function NewThreadPage({ value, onChange, onSubmit, kind, parentId, parents, onKind, onParent }: NewThreadPageProps) {
  return (
    <PageContent aria-label="Start a thread" centered>
      <PageHeader
        title="Start a thread"
        align="center"
      />
      <ThreadHierarchyFields kind={kind} parentId={parentId} parents={parents} onKind={onKind} onParent={onParent} />
      <ChatComposer
        value={value}
        label="What do you want to work on?"
        submitLabel="Start thread"
        onSubmit={onSubmit}
        textareaProps={{
          autoFocus: true,
          placeholder: "What do you want to work on?",
          onChange: (event) => onChange(event.target.value),
        }}
      />
    </PageContent>
  );
}
