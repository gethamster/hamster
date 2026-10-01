import { FileText } from 'lucide-react';
import { Button } from '@/components/ui/button';
import './artifact-message-links.css';

export function ArtifactMessageLinks({ files, onOpen }: {
  files: { id: string; title: string }[];
  onOpen: (id: string) => void;
}) {
  if (!files.length) return null;
  return (
    <span className="artifact-message-links">
      {files.map(file => (
        <Button key={file.id} variant="ghost" size="sm"
          className="artifact-message-link" onClick={() => onOpen(file.id)}>
          <FileText size={16} aria-hidden="true" />
          <span>{file.title}</span>
        </Button>
      ))}
    </span>
  );
}
