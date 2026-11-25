import { useRef } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { ChevronLeft, ChevronRight, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./message-attachments.css";

type LightboxImage = { src: string; name: string };

/** One image full size with its caption, after v1's media lightbox; a click on the scrim or Escape closes it. With
 * `images` and `onChange`, Previous and Next (the arrow keys, or a swipe on a touch screen) move through the set, wrapping at either
 * end. */
export function ImageLightbox<T extends LightboxImage>({ image, images = [], onChange, onClose }: {
  image: T | null; images?: T[]; onChange?: (image: T) => void; onClose: () => void;
}) {
  const swipeFrom = useRef<number | null>(null);
  const index = image ? images.findIndex(item => item.src === image.src) : -1;
  const step = onChange && index >= 0 && images.length > 1
    ? (by: number) => onChange(images[(index + by + images.length) % images.length])
    : null;
  return <Dialog.Root open={!!image} onOpenChange={value => { if (!value) onClose(); }}>
    <Dialog.Portal>
      <Dialog.Backdrop className="attachment-lightbox-backdrop" />
      <Dialog.Popup className="attachment-lightbox flex flex-col gap-2" aria-label={image?.name}
        onKeyDown={event => {
          if (step && event.key === "ArrowLeft") step(-1);
          if (step && event.key === "ArrowRight") step(1);
        }}>
        {image && <img className="touch-pan-y touch-pinch-zoom" src={image.src} alt={image.name}
          onPointerDown={event => { swipeFrom.current = event.pointerType === "touch" ? event.clientX : null; }}
          onPointerUp={event => {
            const moved = swipeFrom.current === null ? 0 : event.clientX - swipeFrom.current;
            swipeFrom.current = null;
            if (step && Math.abs(moved) > 40) step(moved < 0 ? 1 : -1);
          }} />}
        {image && <div className="flex w-0 min-w-full items-center gap-1 rounded-md border bg-background py-1 pr-1 pl-3 text-sm text-foreground">
          <span className="min-w-0 flex-1 py-1 wrap-anywhere" dir="auto">{image.name}</span>
          {step && <>
            <Button variant="ghost" size="icon-sm" aria-label="Previous image" onClick={() => step(-1)}><ChevronLeft aria-hidden="true" /></Button>
            <span className="shrink-0 text-xs text-secondary-foreground tabular-nums">{index + 1} of {images.length}</span>
            <Button variant="ghost" size="icon-sm" aria-label="Next image" onClick={() => step(1)}><ChevronRight aria-hidden="true" /></Button>
          </>}
        </div>}
        <Dialog.Close render={<Button variant="ghost" size="icon" className="attachment-lightbox-close" />} aria-label="Close image">
          <X size={20} aria-hidden="true" />
        </Dialog.Close>
      </Dialog.Popup>
    </Dialog.Portal>
  </Dialog.Root>;
}
