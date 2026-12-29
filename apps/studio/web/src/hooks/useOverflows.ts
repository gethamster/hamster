import { type RefObject, useLayoutEffect, useState } from "react";

/** Whether an element's content is wider than the element, measured again when either changes size or `content` changes.
 * While `measuring` is false the last answer stands. */
export function useOverflows(ref: RefObject<HTMLElement | null>, content?: unknown, measuring = true) {
  const [overflows, setOverflows] = useState(false);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!measuring || !element) return;
    const measure = () => setOverflows(element.scrollWidth > element.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    for (const box of [element, ...element.children]) observer.observe(box);
    return () => observer.disconnect();
  }, [ref, content, measuring]);
  return overflows;
}
