import { useEffect, useEffectEvent } from 'react';

/** Calls `refresh` when the tab becomes visible again and when the browser comes back online:
 * the moments a page left open may have fallen behind the server. */
export function useRefreshOnReturn(refresh: () => void) {
  const onReturn = useEffectEvent(() => {
    if (document.visibilityState === 'visible') refresh();
  });
  useEffect(() => {
    const check = () => onReturn();
    document.addEventListener('visibilitychange', check);
    window.addEventListener('online', check);
    return () => {
      document.removeEventListener('visibilitychange', check);
      window.removeEventListener('online', check);
    };
  }, []);
}
