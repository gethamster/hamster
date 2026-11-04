import { useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { FileText, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { isImage, typeLabel } from "../attachments.mjs";
import "./message-attachments.css";

export type MessageAttachment = { id: string; name: string; mediaType: string; size: number };

const fileUrl = (id: string) => `/api/v1/attachments/${encodeURIComponent(id)}`;

/** A sent message's files above its bubble, after Studio v1: a grid of 48px image
 * thumbnails that open full size, then a chip per other file that downloads it. */
export function MessageAttachments({ files }: { files: MessageAttachment[] }) {
  const [open, setOpen] = useState<MessageAttachment | null>(null);
  const [broken, setBroken] = useState<ReadonlySet<string>>(new Set());
  const images = files.filter(file => isImage(file.mediaType));
  const documents = files.filter(file => !isImage(file.mediaType));
  if (!files.length) return null;
  return <div className="message-attachments">
    {images.length > 0 && <div className="message-attachment-images">
      {images.map(file => broken.has(file.id)
        ? <span key={file.id} className="message-attachment-thumb message-attachment-missing" role="img" aria-label={`${file.name} is unavailable`}><FileText size={20} aria-hidden="true" /></span>
        : <button key={file.id} type="button" className="message-attachment-thumb" aria-label={`Open ${file.name}`} onClick={() => setOpen(file)}>
          <img src={fileUrl(file.id)} alt={file.name} width={48} height={48} loading="lazy"
            onError={() => setBroken(current => new Set(current).add(file.id))} />
        </button>)}
    </div>}
    {documents.length > 0 && <div className="message-attachment-files">
      {documents.map(file => <a key={file.id} className="message-attachment-file" href={fileUrl(file.id)} download={file.name} title={file.name}>
        <span className="message-attachment-icon" aria-hidden="true"><FileText size={16} /></span>
        <span className="message-attachment-text">
          <span className="message-attachment-name">{file.name}</span>
          <span className="message-attachment-type">{typeLabel(file.mediaType)}</span>
        </span>
      </a>)}
    </div>}
    <Dialog.Root open={!!open} onOpenChange={value => { if (!value) setOpen(null); }}>
      <Dialog.Portal>
        <Dialog.Backdrop className="attachment-lightbox-backdrop" />
        <Dialog.Popup className="attachment-lightbox" aria-label={open?.name}>
          {open && <img src={fileUrl(open.id)} alt={open.name} />}
          <Dialog.Close render={<Button variant="ghost" size="icon" className="attachment-lightbox-close" />} aria-label="Close image">
            <X size={20} aria-hidden="true" />
          </Dialog.Close>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  </div>;
}
