import { FileText, type LucideIcon } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { displayTitle } from '../display-title.mjs';
import './artifact-message-links.css';

export function ArtifactMessageLinks({ files, onOpen, icon: Icon = FileText }: {
  files: { id: string; title: string; path?: string }[];
  onOpen: (id: string) => void;
  icon?: LucideIcon;
}) {
  if (!files.length) return null;
  return (
    <span className="artifact-message-links">
      {files.map(file => (
        <Button key={file.id} variant="ghost" size="sm"
          className="artifact-message-link" onClick={() => onOpen(file.id)}>
          <Icon size={16} aria-hidden="true" />
          <span>{displayTitle(file)}</span>
        </Button>
      ))}
    </span>
  );
}
