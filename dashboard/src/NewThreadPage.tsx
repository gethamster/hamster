import { Button } from "@/components/ui/button";
import { ChatComposer } from "./components/ChatComposer";
import { PageContent } from "./components/PageContent";
import { PageHeader } from "./components/PageHeader";

type NewThreadPageProps = {
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
  onCancel: () => void;
};

export function NewThreadPage({ value, onChange, onSubmit, onCancel }: NewThreadPageProps) {
  return (
    <PageContent aria-label="Start a thread">
      <PageHeader
        title="Start a thread"
        actions={<Button variant="ghost" onClick={onCancel}>Cancel</Button>}
      />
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
