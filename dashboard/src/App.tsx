import { hierarchyNavigation, threadTypeGroup } from "./thread-hierarchy-navigation.mjs";
import { useActionFeedback } from "./components/ActionFeedback";
import { threadKind, threadParents, threadChildren, hierarchyChildCandidates, addThreadMembership, removeThreadMembership, moveThreadMembership } from "./thread-hierarchy.mjs";
import { parseThreadCommand } from "./thread-command.mjs";
import { projectThreadList, readThreadListPreference, saveThreadListPreference, THREAD_LIST_PREFERENCE_KEY } from "./thread-list-view.mjs";
import { PillPicker } from "./components/PillPicker";
type ThreadKind = "goal" | "initiative" | "work";
import { SettingsPanel } from "./SettingsPanel";
import { advanceLocalLifecycle } from "./lifecycle.mjs";
import {
  conversationRows,
  reconcileConversations,
  loadConversations,
  saveConversations,
  createConversation,
  appendConversationMessage,
  sendConversationMessage,
  conversationForRecord,
  encodeConversations,
} from "./conversations.mjs";
import { threadListPresentation } from "./thread-list-presentation.mjs";
import { ListRow } from "./components/ListRow";
import { ListPanel } from "./components/ListPanel";
import { NewThreadPage } from "./NewThreadPage";
import {
  loadWorkspace,
  saveWorkspace,
  storageKey,
  backupKey,
} from "./storage.mjs";
import { type Section } from "./RecordsView";
import { addDemoThreads } from "./demo.mjs";
import { loadPins, savePins, togglePin } from "./pins.mjs";
import { type PinTarget } from "./PinButton";
import { jobsFor } from "./jobs.mjs";
import "./records.css";
import { SystemConversation } from "./SystemConversation";
import { Detail } from "./ThreadDetail";
import { useEffect, useState } from "react";
import { FileText, MessageCircle, AppWindow, Rocket, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { WorkspaceNavigation } from "./components/WorkspaceNavigation";
import { PageShell } from "./components/PageShell";
import { PageHeader } from "./components/PageHeader";
import { PageContent } from "./components/PageContent";
import { PageTabs } from "./components/PageTabs";
import { ListDisplay } from "./components/ListDisplay";
import { SearchInput } from "./components/SearchInput";
import { threads, filterThreads } from "./threads.mjs";
import {
  createThread,
  addMember,
  transition,
  decode,
  encode,
} from "./workflow.mjs";

type Thread = ReturnType<typeof createThread>;

function seed() {
  return threads.map((t, index) => {
    let thread = {
      ...addMember(createThread(t.goal, t.id), "Sam", "reviewer"),
      title: t.title,
    };
    const steps =
      index === 0
        ? []
        : index === 1
          ? ["build"]
          : index === 2
            ? ["build", "complete", "review"]
            : index === 3
              ? ["build", "complete"]
              : ["build", "complete", "review", "release"];
    for (const step of steps)
      thread = transition(
        thread,
        step,
        step === "release"
          ? thread.members.find(
              (member: { role: string }) => member.role === "reviewer",
            )!.id
          : "owner",
      );
    return thread;
  });
}
function initial() {
  try {
    return loadWorkspace(localStorage, seed);
  } catch {
    return {
      items: [],
      notice:
        "Storage is unavailable. Automatic saving is paused; existing data has not been replaced.",
      blocked: true,
      raw: null,
    };
  }
}
export default function App() {
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [section, setSection] = useState<Section | "System">(
    window.location.hash === "#system" ? "System" : "Threads",
  );
  const [loaded] = useState(initial);
  const [items, setItems] = useState<Thread[]>(loaded.items);
  const [conversations, setConversations] = useState(() => {
    try {
      return reconcileConversations(
        loadConversations(localStorage),
        loaded.items,
      );
    } catch {
      return reconcileConversations([], loaded.items);
    }
  });
  function persistConversations(next: typeof conversations) {
    try {
      return saveConversations(localStorage, next);
    } catch {
      return false;
    }
  }
  function applyConversations(next: typeof conversations) {
    encodeConversations(next);
    setConversations(next);
    if (!persistConversations(next))
      setNotice(
        "Conversation changes could not be saved. They remain available in this session; existing saved data was preserved.",
      );
  }
  const [navigationKey, setNavigationKey] = useState(0);
  function openThread(id: string) {
    setNavigationKey((value) => value + 1);
    setSection("Threads");
    setCreating(false);
    setSelected(id);
    setRecordTarget(null);
    window.location.hash = new URLSearchParams({ thread: id }).toString();
  }
  function openRecord(
    ownerId: string,
    kind: string,
    id: string,
    updated?: Thread,
  ) {
    const nextItems = updated
      ? items.map((item) => (item.id === updated.id ? updated : item))
      : items;
    const next = reconcileConversations(conversations, nextItems, selected);
    const node = conversationForRecord(next, ownerId, kind, id);
    if (!node) {
      setNotice("This object's conversation is not available.");
      return;
    }
    if (updated) {
      encode(nextItems);
      setItems(nextItems);
    }
    applyConversations(next);
    openThread(node.id);
    setRecordTarget({
      section:
        kind === "artifact"
          ? "Artifacts"
          : kind === "prototype"
            ? "Prototypes"
            : "Releases",
      threadId: ownerId,
      id,
      title: node.title,
    });
  }
  const [notice, setNotice] = useState(loaded.notice);
  const [storageBlocked, setStorageBlocked] = useState(loaded.blocked);
  useEffect(() => {
    if (storageBlocked) return;
    const timer = window.setTimeout(() => {
      try {
        const next = items.map(item => advanceLocalLifecycle(item));
        if (next.some((item, index) => item !== items[index])) {
          encode(next);
          setItems(next);
        }
      } catch (error) { setNotice((error as Error).message); }
    }, 700);
    return () => window.clearTimeout(timer);
  }, [items, storageBlocked]);

  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("Needs you");
  const [group, setGroup] = useState("None");
  const [selected, setSelected] = useState<string | null>(() =>
    new URLSearchParams(window.location.hash.slice(1)).get("thread"),
  );
  const [creating, setCreating] = useState(false);
  const [idea, setIdea] = useState("");
  const [listPreference, setListPreference] = useState(() => readThreadListPreference(() => localStorage));
  function changeListPreference(patch: {view?: string; type?: string}) {
    const next = {...listPreference, ...patch}; setListPreference(next);
    if (!saveThreadListPreference(() => localStorage,next)) hierarchyFeedback("Display preferences could not be saved.");
  }
  useEffect(() => {
    const sync = (event: StorageEvent) => { if (event.key === THREAD_LIST_PREFERENCE_KEY || event.key === null) setListPreference(readThreadListPreference(() => localStorage)); };
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }, []);
  const [newParent, setNewParent] = useState<string | null>(null);
  const hierarchyFeedback = useActionFeedback();
  const [pinState] = useState(() => {
    try {
      return loadPins(localStorage);
    } catch {
      return { pins: [], blocked: true };
    }
  });
  const [pins, setPins] = useState<PinTarget[]>(pinState.pins);
  const [recordTarget, setRecordTarget] = useState<PinTarget | null>(null);
  function pin(target: PinTarget) {
    if (target.section !== "Threads") return;
    try {
      const next = togglePin(pins, target);
      setPins(next);
      if (pinState.blocked || !savePins(localStorage, next))
        setNotice(
          "Pins are available for this session, but could not be saved.",
        );
    } catch (e) {
      setNotice((e as Error).message);
    }
  }
  function openPin(target: PinTarget) {
    if (target.section === "Threads") openThread(target.id);
    else
      openRecord(
        target.threadId,
        target.section === "Artifacts"
          ? "artifact"
          : target.section === "Prototypes"
            ? "prototype"
            : "release",
        target.id,
      );
  }
  useEffect(() => {
    const readRoute = () => {
      const id = new URLSearchParams(window.location.hash.slice(1)).get(
        "thread",
      );
      setSelected(id);
      setSection(window.location.hash === "#system" ? "System" : "Threads");
      setCreating(false);
    };
    window.addEventListener("hashchange", readRoute);
    return () => window.removeEventListener("hashchange", readRoute);
  }, []);
  useEffect(() => {
    if (!persistConversations(conversations))
      setNotice(
        "Conversation changes could not be saved. They remain available in this session; existing saved data was preserved.",
      );
  }, [conversations]);
  const availablePins = pins.filter((target) =>
    target.section === "Threads" && conversations.some(
      (node) => node.id === target.id && items.some((item) => item.id === node.ownerId),
    ),
  );
  useEffect(() => {
    try {
      if (
        !saveWorkspace(localStorage, items, storageBlocked) &&
        !storageBlocked
      ) {
        setStorageBlocked(true);
        setNotice(
          "Saved data changed and cannot be read. Automatic saving stopped to preserve it.",
        );
      }
    } catch {
      setNotice(
        "Could not save this demo. Your changes remain available for this session.",
      );
    }
  }, [items, storageBlocked]);
  const conversation = conversations.find((node) => node.id === selected);
  const thread = items.find(
    (item) => item.id === (conversation?.ownerId || selected),
  );
  const navigationNodes = hierarchyNavigation(conversations, items);
  function changeMembership(action: () => Thread[]) {
    try { applyItems(action()); hierarchyFeedback(""); }
    catch (error) { hierarchyFeedback((error as Error).message); }
  }
  const listItems = conversationRows(conversations, items).map((row: Thread & { ownerId: string; parentId: string | null; object?: { kind: string } }) => ({
    ...row,
    pinned: pins.some(pin => pin.section === "Threads" && pin.threadId === row.id),
    ...threadListPresentation(
      row,
      conversations.find((node) => node.id === row.id)!,
      items.find((item) => item.id === row.ownerId)!,
    ),
  }));
  const matchingIds = new Set<string>(filterThreads(listItems, filter, query).map((row: Thread) => row.id));
  const visible = projectThreadList(listItems, "list", listPreference.type, matchingIds).map((entry: {row: Thread}) => entry.row);
  const grouped: Map<string, typeof visible> = visible.reduce((result: Map<string, typeof visible>, item: typeof visible[number]) => {
    const label = group === "Status" ? item.status : group === "Type"
      ? threadTypeGroup(item) : "";
    result.set(label, [...(result.get(label) || []), item]);
    return result;
  }, new Map<string, typeof visible>());
  function startThread(kind: ThreadKind = "work", parent: string | null = null) {
    setIdea(kind === "work" && !parent ? "" : `/${kind === "work" ? "brief" : kind} `);
    setNewParent(parent);
    history.replaceState(null, "", window.location.pathname);
    setSection("Threads");
    setCreating(true);
    setSelected(null);
    setRecordTarget(null);
  }
  function downloadData(raw: string) {
    const url = URL.createObjectURL(
      new Blob([raw], { type: "application/json" }),
    );
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = "system-workspace-backup.json";
    anchor.click();
    URL.revokeObjectURL(url);
  }
  function resetDemo() {
    try {
      const raw = localStorage.getItem(storageKey);
      if (raw !== null)
        localStorage.setItem(`${storageKey}:recovery:${Date.now()}`, raw);
      const next = addDemoThreads(seed());
      localStorage.setItem(storageKey, encode(next));
      setItems(next);
      applyConversations(reconcileConversations([], next));
      setStorageBlocked(false);
      setNotice(
        "A new demo is ready. Previous raw data remains in browser recovery storage.",
      );
    } catch {
      setNotice("Could not preserve the original data. Reset cancelled.");
    }
  }
  function applyItems(next: Thread[]) {
    encode(next); // Preflight the same schema and size constraints used by reload.
    setItems(next);
    applyConversations(reconcileConversations(conversations, next, selected));
  }
  function create() {
    try {
      if (items.length >= 100)
        throw new Error("This local demo supports up to 100 threads.");
      const parsed = parseThreadCommand(idea);
      const parent = items.find(item => item.id === newParent);
      if (parent && (threadKind(parent) === "goal" ? parsed.threadKind !== "initiative" : parsed.threadKind !== "work"))
        throw new Error("Use /initiative under a goal or /brief under an initiative.");
      const t = createThread(parsed.idea, `TH-${crypto.randomUUID().slice(0, 8)}`, { threadKind: parsed.threadKind, parentThreadIds: newParent ? [newParent] : [] });
      applyItems([t, ...items]);
      openThread(t.id);
      setQuery("");
      setFilter("Needs you");
      setCreating(false);
      setIdea("");
    } catch (e) {
      hierarchyFeedback((e as Error).message);
    }
  }
  return (
    <div className="app-shell has-navigation">
      <SettingsPanel open={settingsOpen} onOpenChange={setSettingsOpen} />
      <WorkspaceNavigation
        onSettings={() => setSettingsOpen(true)}
        creating={creating}
        systemActive={section === "System"}
        threadsActive={section === "Threads" && !selected && !creating}
        pins={availablePins.map((target) => {
          const node = conversations.find((node) => node.id === target.id);
          const thread = items.find(
            (item) => item.id === (node?.ownerId || target.threadId),
          )!;
          return {
            target,
            title: node?.title || thread.title,
            description: "",
            active: !creating && section === "Threads" && selected === target.id,
          };
        })}
        onNewThread={() => startThread()}
        onSystem={() => {
          window.location.hash = "system";
          setSection("System");
          setSelected(null);
          setCreating(false);
          setRecordTarget(null);
        }}
        onThreads={() => {
          history.replaceState(null, "", window.location.pathname);
          setSection("Threads");
          setSelected(null);
          setCreating(false);
          setRecordTarget(null);
        }}
        onOpenPin={openPin}
        onUnpin={pin}
      />
      {notice && (
        <div className="storage-notice" role="status">
          {notice}
          <Button variant="ghost" size="sm" onClick={() => setNotice("")}>
            Dismiss
          </Button>
        </div>
      )}
      <PageShell
        screenKey={`${section}:${creating ? "new" : selected || "list"}:${recordTarget?.id || ""}`}
      >
        {storageBlocked && section !== "System" && (
          <PageContent className="records-page">
            <PageHeader title="Recover your workspace" />
            <p className="list-description">
              Your saved data was not overwritten. Export it for recovery,
              import a valid backup, or explicitly start a new demo.
            </p>
            <div className="prototype-actions">
              <Button
                variant="outline"
                onClick={() =>
                  downloadData(
                    loaded.raw || localStorage.getItem(backupKey) || "",
                  )
                }
              >
                Export preserved data
              </Button>
              <label className="muted-note">
                Import backup
                <input
                  type="file"
                  accept="application/json,.json"
                  onChange={async (e) => {
                    const file = e.target.files?.[0];
                    if (!file) return;
                    try {
                      if (file.size > 2000000)
                        throw new Error("Backup exceeds the 2 MB demo limit.");
                      const restored = decode(await file.text());
                      if (!restored) {
                        setNotice(
                          "This backup cannot be read. Original data remains preserved.",
                        );
                        return;
                      }
                      const previous = localStorage.getItem(storageKey);
                      if (previous !== null)
                        localStorage.setItem(
                          `${storageKey}:recovery:${Date.now()}`,
                          previous,
                        );
                      const next = addDemoThreads(restored);
                      localStorage.setItem(storageKey, encode(next));
                      setItems(next);
                      applyConversations(reconcileConversations([], next));
                      setStorageBlocked(false);
                      setNotice("Backup restored.");
                    } catch (e) {
                      setNotice(
                        `Backup could not be restored: ${(e as Error).message}`,
                      );
                    }
                  }}
                />
              </label>
              <Button variant="outline" onClick={resetDemo}>
                Start a new demo
              </Button>
            </div>
          </PageContent>
        )}

        <SystemConversation active={section === "System"} threads={items} onOpenThread={openThread} />
        {!storageBlocked && section === "Threads" && !creating && !thread && (
          <ListPanel
            className="thread-inbox"
            toolbarAlign="right"
            title="Threads"
            actions={<Button variant="ghost" size="icon" aria-label="New thread" onClick={() => startThread()}><Plus size={18} /></Button>}
            search={
              <SearchInput
                label="Search threads"
                placeholder="Search threads…"
                value={query}
                onChange={setQuery}
              />
            }
            filters={
              <PageTabs ariaLabel="Filter threads" value={filter} onChange={setFilter}
                items={["Needs you", "All", "Pinned", "Working", "Done"].map(value => ({ value, label: value }))} />
            }
            toolbarActions={
              <><PillPicker ariaLabel="Filter thread type" value={listPreference.type} onChange={type => changeListPreference({type})} options={[{value:"all",label:"All types"},{value:"goal",label:"Goals"},{value:"initiative",label:"Initiatives"},{value:"work",label:"Briefs"}]} /><ListDisplay view={listPreference.view} onView={view => changeListPreference({view})} group={group} onGroup={setGroup}
                groups={["None", "Status", "Type"].map(value => ({ value, label: value }))} /></>
            }
          >
            <div className="thread-list">
              {(listPreference.view === "tree" ? [["", visible]] as [string, typeof visible][] : Array.from(grouped.entries())).map(([label, rows]) => <section key={label} className="thread-list-group">
              {label && <h2>{label}</h2>}
              {projectThreadList(listPreference.view === "tree" ? listItems : rows, listPreference.view, listPreference.type, matchingIds).map(({row: t, depth, key}: {row: Thread & { parentId: string | null; object?: { kind: string }; description: string; status: string }; depth: number; key: string}) => {
                const kind = t.object?.kind;
                const Icon = kind === "artifact" ? FileText : kind === "prototype" ? AppWindow : kind === "release" ? Rocket : MessageCircle;
                return (
                  <div key={key} style={{paddingInlineStart: `${Math.min(depth, 5) * 20}px`}}><ListRow
                    icon={<Icon size={20} aria-hidden="true" />}
                    title={t.title}
                    subtitle={t.description}
                    trailing={t.status}
                    onClick={() => openThread(t.id)}
                  /></div>
                );
              })}
              </section>)}
              {!visible.length && (
                <div className="empty-list">
                  <p>No matching threads.</p>
                  <Button
                    variant="outline"
                    onClick={() => {
                      setQuery("");
                      setFilter("All");
                      setGroup("None");
                      changeListPreference({type: "all"});
                    }}
                  >
                    Reset filters
                  </Button>
                </div>
              )}
            </div>
          </ListPanel>
        )}
        {!storageBlocked && section === "Threads" && (creating || thread) && (
          <section className="detail-pane">
            {creating ? (
              <NewThreadPage
                value={idea}
                onChange={setIdea}
                onSubmit={create}
              />
            ) : thread ? (
              <Detail
                key={conversation!.id}
                selectedRecordId={
                  conversation!.recordIds.includes(recordTarget?.id)
                    ? recordTarget?.id
                    : undefined
                }
                navigationKey={navigationKey}
                conversation={conversation!}
                conversations={conversations}
                navigationNodes={navigationNodes}
                hierarchy={conversation!.id === thread.id ? {
                  kind: threadKind(thread), parents: threadParents(items, thread.id), children: threadChildren(items, thread.id),
                  availableChildren: hierarchyChildCandidates(items, thread.id),
                  moveTargets: items.filter(item => item.id !== thread.id && threadKind(item) === threadKind(thread)),
                  onAdd: id => changeMembership(() => addThreadMembership(items, thread.id, id)),
                  onRemove: id => changeMembership(() => removeThreadMembership(items, thread.id, id)),
                  onMove: (id, parent) => changeMembership(() => moveThreadMembership(items, thread.id, parent, id)),
                  onCreate: threadKind(thread) === "work" ? null : () => startThread(threadKind(thread) === "goal" ? "initiative" : "work", thread.id),
                } : undefined}
                onOpenThread={openThread}
                onOpenRecord={(kind, id, updated) =>
                  openRecord(thread.id, kind, id, updated)
                }
                onCreateChild={(title, handoff) => {
                  const id = `thread:${crypto.randomUUID()}`;
                  const next = createConversation(conversations, {
                    id,
                    ownerId: thread.id,
                    parentId: conversation!.id,
                    title: title.trim(),
                    handoff: handoff.trim(),
                  });
                  applyConversations(next);
                  openThread(id);
                }}
                onMessage={(text) =>
                  applyConversations(
                    appendConversationMessage(
                      conversations,
                      conversation!.id,
                      text,
                    ),
                  )
                }
                onSend={(destinationId, text) =>
                  applyConversations(
                    sendConversationMessage(conversations, {
                      id: crypto.randomUUID(),
                      sourceId: conversation!.id,
                      destinationId,
                      text,
                    }),
                  )
                }
                thread={thread}
                pinned={pins.some(
                  (p) => p.section === "Threads" && p.id === conversation!.id,
                )}
                togglePin={() =>
                  pin({
                    section: "Threads",
                    threadId: conversation!.id,
                    id: conversation!.id,
                    title: conversation!.title,
                  })
                }
                update={(t) =>
                  applyItems(items.map((i) => (i.id === t.id ? t : i)))
                }
              />
            ) : (
              <div className="empty-detail">
                Choose a thread or start something new.
              </div>
            )}
          </section>
        )}
      </PageShell>
    </div>
  );
}
