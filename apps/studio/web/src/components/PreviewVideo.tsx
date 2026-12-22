import { useEffect, useRef, type ComponentProps } from "react";
import { videoPreviewTime } from "../media-card.mjs";

/** A `<video>` that shows a picture before it plays: its poster, or a frame a little way in, because a recording
 * often opens on a blank one. Play still starts at the beginning, unless the person moved to another time first. */
export function PreviewVideo(props: ComponentProps<"video">) {
  const videoRef = useRef<HTMLVideoElement>(null);
  const previewAt = useRef<number | null>(null);
  const showPreview = () => {
    const video = videoRef.current;
    if (!video || video.readyState < HTMLMediaElement.HAVE_METADATA || props.poster || !video.paused) return;
    previewAt.current = video.currentTime = videoPreviewTime(video.duration);
  };
  // React drops an event that fires before the page is in place, and a cached video loads that fast.
  useEffect(showPreview, []);
  return <video {...props} ref={videoRef} preload="metadata" playsInline
    onLoadedMetadata={showPreview}
    onPlay={event => {
      const video = event.currentTarget;
      if (previewAt.current !== null && Math.abs(video.currentTime - previewAt.current) < 0.05) video.currentTime = 0;
      previewAt.current = null;
    }} />;
}
