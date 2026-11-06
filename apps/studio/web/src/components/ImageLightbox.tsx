import { Dialog } from "@base-ui/react/dialog";
import { X } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./message-attachments.css";

/** One image full size, after v1's media lightbox; a click on the scrim or Escape closes it. */
export function ImageLightbox({ image, onClose }: { image: { src: string; name: string } | null; onClose: () => void }) {
  return <Dialog.Root open={!!image} onOpenChange={value => { if (!value) onClose(); }}>
    <Dialog.Portal>
      <Dialog.Backdrop className="attachment-lightbox-backdrop" />
      <Dialog.Popup className="attachment-lightbox" aria-label={image?.name}>
        {image && <img src={image.src} alt={image.name} />}
        <Dialog.Close render={<Button variant="ghost" size="icon" className="attachment-lightbox-close" />} aria-label="Close image">
          <X size={20} aria-hidden="true" />
        </Dialog.Close>
      </Dialog.Popup>
    </Dialog.Portal>
  </Dialog.Root>;
}
