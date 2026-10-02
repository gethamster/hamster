import { PageContent } from "./PageContent";
import { PageTabs } from "./PageTabs";

/** The thread's primary documents retain their normal contextual routes. */
export function PrimaryArtifactNavigation({ items, value, onChange }: {
  items: { id: string; label: string }[];
  value: string;
  onChange: (id: string) => void;
}) {
  if (!items.length) return null;
  return <PageContent><nav aria-label="Primary artifacts">
    <PageTabs items={items.map(item => ({ value: item.id, label: item.label }))}
      value={value} onChange={onChange} ariaLabel="Primary documents" />
  </nav></PageContent>;
}
