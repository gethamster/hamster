/** The space between a lifted toast and what it is lifted above: sonner's own gap between toasts. */
const GAP = 8;
const lifted = new Set<Element>();
let observer: ResizeObserver | undefined;

/** Sets the toaster's bottom offsets (`components/ui/sonner.tsx`) so toasts sit above the highest
 * lifted element on screen; with none on screen (a hidden page's elements measure 0), unsets them,
 * which gives back sonner's own offsets. */
function update() {
  const tops = [...lifted].map(element => element.getBoundingClientRect()).filter(box => box.height > 0).map(box => box.top);
  const style = document.body.style;
  if (!tops.length) {
    style.removeProperty("--toast-offset-bottom");
    style.removeProperty("--toast-mobile-offset-bottom");
    return;
  }
  const lift = `${Math.ceil(document.documentElement.clientHeight - Math.min(...tops) + GAP)}px`;
  style.setProperty("--toast-offset-bottom", lift);
  style.setProperty("--toast-mobile-offset-bottom", lift);
}

/** Keeps toasts above `element` (a docked composer, its open stop confirmation) while it is on
 * screen, following its height as it grows or shrinks, and its place once an opening transition
 * (the confirmation slides in from 4 px below) ends; returns the function that stops it. */
export function liftToastsAbove(element: Element): () => void {
  observer ??= new ResizeObserver(update);
  if (!lifted.size) window.addEventListener("resize", update);
  lifted.add(element);
  observer.observe(element);
  element.addEventListener("transitionend", update);
  return () => {
    lifted.delete(element);
    observer?.unobserve(element);
    element.removeEventListener("transitionend", update);
    if (!lifted.size) window.removeEventListener("resize", update);
    update();
  };
}
