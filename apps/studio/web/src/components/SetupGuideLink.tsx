import type { ReactNode } from 'react';
import { ExternalLink } from 'lucide-react';

/** The install guide's "Optional integrations" section, which says what each integration needs. */
const GUIDE = 'https://github.com/gethamster/hamster/blob/main/docs/install.md';

/** A heading of that section, by its anchor. */
export type SetupGuideSection = 'github' | 'slack-teams-and-project-secrets' | 'signals-telemetry';

/** Opens one section of the install guide in a new tab: the next step for an integration this installation has not set up. */
export function SetupGuideLink({ section, children }: { section: SetupGuideSection; children: ReactNode }) {
  return <a href={`${GUIDE}#${section}`} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 underline underline-offset-4">
    {children}<ExternalLink size={12} aria-hidden="true" />
  </a>;
}
