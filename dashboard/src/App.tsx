import {
  loadWorkspace,
  saveWorkspace,
  storageKey,
  backupKey,
} from "./storage.mjs";
import { RecordsView, type Section } from "./RecordsView";
import { addDemoThreads } from "./demo.mjs";
import { loadPins, savePins, togglePin, pinKey } from "./pins.mjs";
import { type PinTarget } from "./PinButton";
import { jobsFor } from "./jobs.mjs";
import "./records.css";
import { Detail } from "./ThreadDetail";
import { useEffect, useState } from "react";
import {
  Check,
  Circle,
  CircleDot,
  Layers2,
  Plus,
  Search,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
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
function StateIcon({ state }: { state: string }) {
  const Icon =
    state === "Done" ? Check : state === "Needs you" ? CircleDot : Circle;
  return <Icon size={14} />;
}
export default function App() {
  const [section, setSection] = useState<Section | "System">("Threads");
  const [loaded] = useState(initial);
  const [items, setItems] = useState<Thread[]>(loaded.items);
  const [notice, setNotice] = useState(loaded.notice);
  const [storageBlocked, setStorageBlocked] = useState(loaded.blocked);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("Needs you");
  const [selected, setSelected] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [idea, setIdea] = useState("");
  const [pinState] = useState(() => {
    try {
      return loadPins(localStorage);
    } catch {
      return { pins: [], blocked: true };
    }
  });
  const [pins, setPins] = useState<PinTarget[]>(pinState.pins);
  const [recordNavigation, setRecordNavigation] = useState(0);
  const [recordTarget, setRecordTarget] = useState<PinTarget | null>(null);
  function pin(target: PinTarget) {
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
    setCreating(false);
    setRecordNavigation((n) => n + 1);
    setSection(target.section);
    setSelected(target.section === "Threads" ? target.threadId : null);
    setRecordTarget(target.section === "Threads" ? null : target);
  }
  const availablePins = pins.filter((target) => {
    const t = items.find((item) => item.id === target.threadId);
    if (!t) return false;
    if (target.section === "Threads") return true;
    return (
      t.records[target.section.toLowerCase()].some(
        (r: { id: string }) => r.id === target.id,
      ) ||
      (["Artifacts", "Approvals"].includes(target.section) &&
        jobsFor(t).artifacts.some((r: { id: string }) => r.id === target.id))
    );
  });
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
  const visible = filterThreads(items, filter, query);
  const thread = items.find((item) => item.id === selected);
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
  }
  function create() {
    try {
      if (items.length >= 100)
        throw new Error("This local demo supports up to 100 threads.");
      const t = createThread(idea, `TH-${crypto.randomUUID().slice(0, 8)}`);
      applyItems([t, ...items]);
      setSelected(t.id);
      setQuery("");
      setFilter("Needs you");
      setCreating(false);
      setIdea("");
    } catch (e) {
      setNotice((e as Error).message);
    }
  }
  return (
    <div className="app-shell has-navigation">
      <aside className="workspace-nav">
        <button
          className="nav-heading"
          onClick={() => {
            setSection("Threads");
            setSelected(null);
            setCreating(false);
            setRecordTarget(null);
          }}
        >
          THREADS
        </button>
        <nav aria-label="Workspace">
          <Button
            variant={creating ? "secondary" : "ghost"}
            onClick={() => {
              setSection("Threads");
              setCreating(true);
              setSelected(null);
              setRecordTarget(null);
            }}
          >
            <Plus size={17} />
            New Thread
          </Button>
          <Button
            variant={
              section !== "Threads" && !recordTarget ? "secondary" : "ghost"
            }
            aria-current={
              section !== "Threads" && !recordTarget ? "page" : undefined
            }
            onClick={() => {
              setSection("System");
              setSelected(null);
              setCreating(false);
              setRecordTarget(null);
            }}
          >
            <Layers2 size={17} />
            System
          </Button>
          {availablePins.map((target) => {
            const pinnedThread = items.find(
              (item) => item.id === target.threadId,
            )!;
            const pinnedRecord =
              target.section === "Threads"
                ? null
                : pinnedThread.records[target.section.toLowerCase()].find(
                    (record: { id: string }) => record.id === target.id,
                  ) ||
                  jobsFor(pinnedThread).artifacts.find(
                    (record: { id: string }) => record.id === target.id,
                  );
            const pinTitle = pinnedRecord?.title || pinnedThread.title;
            const pinDescription = pinnedRecord
              ? `${target.section === "Artifacts" ? "Artifact" : target.section.slice(0, -1)}${pinnedRecord.revision ? ` · v${pinnedRecord.revision}` : ""}`
              : "";
            const active =
              !creating &&
              (target.section === "Threads"
                ? section === "Threads" && selected === target.id
                : recordTarget && pinKey(target) === pinKey(recordTarget));
            return (
              <Button
                key={pinKey(target)}
                variant={active ? "secondary" : "ghost"}
                aria-current={active ? "page" : undefined}
                title={target.title}
                className={pinnedRecord ? "record-pin" : undefined}
                onClick={() => openPin(target)}
              >
                <span className="pin-copy">
                  <span className="pin-label">{pinTitle}</span>
                  {pinDescription && (
                    <span className="pin-description">{pinDescription}</span>
                  )}
                </span>
              </Button>
            );
          })}
        </nav>
      </aside>
      {notice && (
        <div className="storage-notice" role="status">
          {notice}
          <Button variant="ghost" size="sm" onClick={() => setNotice("")}>
            Dismiss
          </Button>
        </div>
      )}
      <main className="workspace">
        {storageBlocked && (
          <section className="records-page">
            <h1>Recover your workspace</h1>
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
          </section>
        )}

        {!storageBlocked && section !== "Threads" && section !== "System" && (
          <RecordsView
            key={`${section}:${recordNavigation}`}
            initialTarget={recordTarget}
            onSelect={setRecordTarget}
            pins={pins}
            togglePin={pin}
            backToSystem={() => {
              setSection("System");
              setRecordTarget(null);
            }}
            section={section}
            items={items}
            openThread={(id) => {
              setRecordTarget(null);
              setSection("Threads");
              setSelected(id);
            }}
            update={(t) =>
              applyItems(items.map((i) => (i.id === t.id ? t : i)))
            }
          />
        )}
        {!storageBlocked && section === "System" && (
          <section className="records-page">
            <h1>System</h1>
            <div className="system-links">
              {(
                ["Artifacts", "Prototypes", "Approvals", "Releases"] as const
              ).map((name) => (
                <Button
                  key={name}
                  variant="ghost"
                  onClick={() => {
                    setSection(name);
                    setRecordTarget(null);
                  }}
                >
                  {name}
                </Button>
              ))}
            </div>
          </section>
        )}
        {!storageBlocked && section === "Threads" && !creating && !thread && (
          <section className="thread-inbox" aria-label="Threads">
            <div className="list-heading compact-list-heading">
              <h1>Threads</h1>
              <span>{items.length}</span>
              <div className="search-wrap">
                <Search size={15} />
                <Input
                  aria-label="Search threads"
                  placeholder="Search threads…"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  className="pl-9 pr-9"
                />
                {query && (
                  <Button
                    variant="ghost"
                    size="icon"
                    className="clear-search"
                    aria-label="Clear search"
                    onClick={() => setQuery("")}
                  >
                    <X size={13} />
                  </Button>
                )}
              </div>
            </div>
            <div className="filter-row">
              {["All", "Needs you", "Working", "Done"].map((f) => (
                <Button
                  key={f}
                  size="sm"
                  variant={f === filter ? "secondary" : "ghost"}
                  aria-pressed={f === filter}
                  onClick={() => setFilter(f)}
                >
                  {f}
                </Button>
              ))}
            </div>
            <div className="thread-list">
              {visible.map((t: Thread) => (
                <button
                  key={t.id}
                  className="thread-row"
                  onClick={() => {
                    setSelected(t.id);
                    setCreating(false);
                  }}
                >
                  <div className="row-title">
                    <h2>{t.title}</h2>
                  </div>
                  {t.summary !== t.title && <p>{t.summary}</p>}
                  <div className="row-stage">
                    <StateIcon state={t.state} />
                    {t.stage}
                  </div>
                </button>
              ))}
              {!visible.length && (
                <div className="empty-list">
                  <p>No matching threads.</p>
                  <Button
                    variant="outline"
                    onClick={() => {
                      setQuery("");
                      setFilter("All");
                    }}
                  >
                    Reset filters
                  </Button>
                </div>
              )}
            </div>
          </section>
        )}
        {!storageBlocked && section === "Threads" && (creating || thread) && (
          <section className="detail-pane">
            {creating ? (
              <div className="new-thread">
                <Button
                  variant="ghost"
                  size="sm"
                  className="back-link"
                  onClick={() => {
                    setCreating(false);
                    setSelected(null);
                  }}
                >
                  All threads
                </Button>
                <h1>Start a thread</h1>
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    create();
                  }}
                >
                  <label htmlFor="idea">What do you want to work on?</label>
                  <textarea
                    autoFocus
                    id="idea"
                    placeholder="A simple inbox where our team can collect and try new ideas…"
                    maxLength={4000}
                    value={idea}
                    onChange={(e) => setIdea(e.target.value)}
                    required
                  />
                  <div className="new-actions">
                    <Button
                      type="button"
                      variant="ghost"
                      onClick={() => setCreating(false)}
                    >
                      Cancel
                    </Button>
                    <Button type="submit" disabled={!idea.trim()}>
                      Start thread
                    </Button>
                  </div>
                </form>
              </div>
            ) : thread ? (
              <Detail
                key={thread.id}
                thread={thread}
                pinned={pins.some(
                  (p) => p.section === "Threads" && p.id === thread.id,
                )}
                togglePin={() =>
                  pin({
                    section: "Threads",
                    threadId: thread.id,
                    id: thread.id,
                    title: thread.title,
                  })
                }
                back={() => setSelected(null)}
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
      </main>
    </div>
  );
}
