import { useCallback, useSyncExternalStore } from "react";
import { apiSession } from "../api";
import { availableProject, projectSelectionKey } from "../project-selection.mjs";
import { useActionFeedback } from "./ActionFeedback";

const eventName = "studio:project-selection";
const selections = new Map<string, string>();
export function useProjectSelection(orgId: string, projects: { id: string }[]) {
  const key = projectSelectionKey(apiSession()?.user.id || "anonymous", orgId);
  const feedback = useActionFeedback();
  const subscribe = useCallback((notify: () => void) => {
    const changed = (event: StorageEvent) => { if (event.key === key || event.key === null) { selections.delete(key); notify(); } };
    window.addEventListener(eventName, notify); window.addEventListener("storage", changed);
    return () => { window.removeEventListener(eventName, notify); window.removeEventListener("storage", changed); };
  }, [key]);
  const snapshot = () => {
    let selected = selections.get(key);
    if (selected === undefined) { try { selected = localStorage.getItem(key) || ""; } catch { selected = ""; } }
    return availableProject(selected, projects);
  };
  const projectId = useSyncExternalStore(subscribe, snapshot, () => projects[0]?.id || "");
  const setProject = useCallback((id: string) => {
    if (!projects.some(project => project.id === id)) return;
    selections.set(key, id);
    try { localStorage.setItem(key, id); } catch { feedback("Your project selection could not be saved on this device."); }
    window.dispatchEvent(new Event(eventName));
  }, [key, projects, feedback]);
  return [projectId, setProject] as const;
}
