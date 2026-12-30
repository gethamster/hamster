import { post } from "./api";

// A person begins to write to Chief: its workspace, when it sleeps, starts while they type.
// Nothing waits for the answer, and a wake that fails is no error to show: sending wakes too.
const wake = (path: string) => { void post(path, {}).catch(() => undefined); };

/** Wakes the workspace of the thread's project. */
export const wakeForThread = (threadId: string) => wake(`/api/v1/threads/${encodeURIComponent(threadId)}/wake`);

/** Wakes the project's workspace, for Chief's own page. */
export const wakeForProject = (projectId: string) => wake(`/api/v1/projects/${encodeURIComponent(projectId)}/wake`);
