import { useCallback, useSyncExternalStore } from "react";
import { apiSession } from "../api";
import { availableProject, projectSelectionKey } from "../project-selection.mjs";
import { toast } from "./ui/sonner";

const eventName = "studio:project-selection";
const selections = new Map<string, string>();
export function useProjectSelection(orgId: string, projects: { id: string }[]) {
  const key = projectSelectionKey(apiSession()?.user.id || "anonymous", orgId);
  const subscribe = useCallback((notify: () => void) => {
    window.addEventListener(eventName, notify);
    return () => window.removeEventListener(eventName, notify);
  }, [key]);
  const snapshot = () => {
    let selected = selections.get(key);
    if (selected === undefined) {
      try { selected = localStorage.getItem(key) || ""; } catch { selected = ""; }
      selections.set(key, selected);
    }
    return availableProject(selected, projects);
  };
  const projectId = useSyncExternalStore(subscribe, snapshot, () => projects[0]?.id || "");
  const setProject = useCallback((id: string) => {
    if (!projects.some(project => project.id === id)) return;
    selections.set(key, id);
    try { localStorage.setItem(key, id); } catch { toast.error("Your project selection could not be saved on this device.", { id: "project-selection:save" }); }
    window.dispatchEvent(new Event(eventName));
  }, [key, projects]);
  return [projectId, setProject] as const;
}
