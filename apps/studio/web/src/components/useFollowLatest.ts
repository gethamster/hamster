import { type RefObject, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { followsAfterScroll, isScrollUpIntent } from "../scroll-pin.mjs";

const RELEASE_EVENTS = ["wheel", "touchmove", "keydown"] as const;

/**
 * A bottom-anchored conversation, the chat panel pattern: it opens at the latest, follows new
 * content while the reader is at the bottom, lets go on their first scroll up, and never pulls
 * them down while they read further up. `activity` changes when something new arrives; while the
 * reader is away it marks `unseen`, which the jump button shows. `resetKey` opens a different
 * conversation at its own latest.
 */
export function useFollowLatest(
  scrollRef: RefObject<HTMLElement | null>,
  { activity, resetKey }: { activity: string; resetKey: string },
) {
  const pinned = useRef(true);
  const lastTop = useRef(0);
  const hidden = useRef(false);
  const [away, setAway] = useState(false);
  const [unseen, setUnseen] = useState(false);

  const settle = useCallback((element: HTMLElement) => {
    const distance = element.scrollHeight - element.scrollTop - element.clientHeight;
    const isAway = !pinned.current && distance > 1;
    setAway(isAway);
    if (!isAway) setUnseen(false);
  }, []);

  const stick = useCallback((element: HTMLElement) => {
    element.scrollTop = element.scrollHeight;
    lastTop.current = element.scrollTop;
  }, []);

  /** Back to the latest, following again: smoothly for the jump button, at once for a sent comment. */
  const jumpToLatest = useCallback((behavior: ScrollBehavior = "smooth") => {
    const element = scrollRef.current;
    if (!element) return;
    pinned.current = true;
    setAway(false);
    setUnseen(false);
    if (behavior === "smooth") element.scrollTo({ top: element.scrollHeight, behavior });
    else stick(element);
  }, [scrollRef, stick]);

  /** Release bottom-pinning before a programmatic jump so ResizeObserver does not snap back to the bottom,
   * nor put the reader back where a pane that was just shown last stood. */
  const unpin = useCallback(() => {
    pinned.current = false;
    hidden.current = false;
    const element = scrollRef.current;
    if (element) {
      lastTop.current = element.scrollTop;
      settle(element);
    } else {
      setAway(true);
    }
  }, [scrollRef, settle]);

  // Every conversation opens at its latest, before the first paint.
  useLayoutEffect(() => {
    const element = scrollRef.current;
    pinned.current = true;
    setAway(false);
    setUnseen(false);
    if (element) stick(element);
  }, [resetKey, scrollRef, stick]);

  useEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    const onScroll = () => {
      // A hidden pane (stacked panes hide Chat with display:none) reports nothing worth keeping.
      if (!element.clientHeight) return;
      pinned.current = followsAfterScroll(pinned.current, lastTop.current, element);
      lastTop.current = element.scrollTop;
      settle(element);
    };
    const onIntent = (event: Event) => {
      if (isScrollUpIntent(event as WheelEvent & KeyboardEvent)) pinned.current = false;
    };
    const onResize = () => {
      if (!element.clientHeight) {
        hidden.current = true;
        return;
      }
      // WebKit drops a hidden scroller's offset; put a reader who was away back where they were.
      if (hidden.current && !pinned.current) element.scrollTop = lastTop.current;
      hidden.current = false;
      if (pinned.current) stick(element);
      settle(element);
    };
    const observer = new ResizeObserver(onResize);
    observer.observe(element);
    for (const child of element.children) observer.observe(child);
    element.addEventListener("scroll", onScroll, { passive: true });
    for (const type of RELEASE_EVENTS) element.addEventListener(type, onIntent, { passive: true });
    return () => {
      observer.disconnect();
      element.removeEventListener("scroll", onScroll);
      for (const type of RELEASE_EVENTS) element.removeEventListener(type, onIntent);
    };
  }, [scrollRef, settle, stick]);

  // Something new while the reader is away waits behind the button; at the bottom it simply shows.
  const seenActivity = useRef(activity);
  useEffect(() => {
    if (seenActivity.current === activity) return;
    seenActivity.current = activity;
    if (!pinned.current) setUnseen(true);
  }, [activity]);

  return { away, unseen, jumpToLatest, unpin, pinned };
}
