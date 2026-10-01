import {
  loadWorkspace,
  saveWorkspace,
  storageKey,
  backupKey,
} from "./storage.mjs";
import { RecordsView, type Section } from "./RecordsView";
import { addDemoThreads } from "./demo.mjs";
import {
  MessageSquare,
  Box,
  CheckCircle2,
  Rocket,
  FileText,
} from "lucide-react";
import "./records.css";
import { Detail } from "./ThreadDetail";
import { useEffect, useState } from "react";
import {
  ArrowUpRight,
  ArrowLeft,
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
import { Badge } from "@/components/ui/badge";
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
  const [section, setSection] = useState<Section>("Threads");
  const [loaded] = useState(initial);
  const [items, setItems] = useState<Thread[]>(loaded.items);
  const [notice, setNotice] = useState(loaded.notice);
  const [storageBlocked, setStorageBlocked] = useState(loaded.blocked);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("All");
  const [selected, setSelected] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [idea, setIdea] = useState("");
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
      setFilter("All");
      setCreating(false);
      setIdea("");
    } catch (e) {
      setNotice((e as Error).message);
    }
  }
  return (
    <div className="app-shell has-navigation">
      <aside className="workspace-nav">
        <a
          className="nav-brand"
          href="/"
          onClick={(e) => {
            e.preventDefault();
            setSection("Threads");
            setSelected(null);
            setCreating(false);
          }}
        >
          <Layers2 size={21} />
          System
        </a>
        <span className="nav-caption">Workspace</span>
        <nav aria-label="Workspace">
          {(
            [
              { name: "Threads", icon: MessageSquare },
              { name: "Prototypes", icon: Box },
              { name: "Approvals", icon: CheckCircle2 },
              { name: "Releases", icon: Rocket },
              { name: "Artifacts", icon: FileText },
            ] as const
          ).map(({ name, icon: Icon }) => (
            <Button
              key={name}
              variant={section === name ? "secondary" : "ghost"}
              aria-current={section === name ? "page" : undefined}
              onClick={() => {
                setSection(name);
                setSelected(null);
                setCreating(false);
              }}
            >
              <Icon size={17} />
              {name}
            </Button>
          ))}
        </nav>
        <p className="nav-demo">
          Demo workspace
          <br />
          <span>Saved in this browser</span>
          <br />
          <Button
            variant="ghost"
            size="sm"
            onClick={() => downloadData(encode(items))}
            disabled={!items.length}
          >
            Export workspace
          </Button>
        </p>
      </aside>
      <header className="app-header">
        <a
          href="/"
          className="wordmark"
          onClick={(event) => {
            event.preventDefault();
            setSelected(null);
            setCreating(false);
          }}
        >
          <Layers2 size={20} />
          System
        </a>
        <span className="header-slash">/</span>
        <span className="header-page">{section}</span>
        <Badge variant="secondary" className="demo-badge">
          Demo
        </Badge>
      </header>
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

        {!storageBlocked && section !== "Threads" && (
          <RecordsView
            key={section}
            section={section}
            items={items}
            openThread={(id) => {
              setSection("Threads");
              setSelected(id);
            }}
            update={(t) =>
              applyItems(items.map((i) => (i.id === t.id ? t : i)))
            }
          />
        )}
        {!storageBlocked && section === "Threads" && !creating && !thread && (
          <section className="thread-inbox" aria-label="Threads">
            <div className="list-heading">
              <h1>Threads</h1>
              <span>{items.length}</span>
              <Button
                variant="default"
                aria-label="New thread"
                className="ml-auto"
                onClick={() => setCreating(true)}
              >
                <Plus size={16} /> New thread
              </Button>
            </div>
            <p className="list-description">
              A place for the work you want to do.
            </p>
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
                  <div className="row-top">
                    <span>{t.project}</span>
                    <span>{t.revision ? `v${t.revision}` : "Idea"}</span>
                  </div>
                  <div className="row-title">
                    <h2>{t.title}</h2>
                  </div>
                  <p>{t.summary}</p>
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
            <div className="sidebar-footer">
              <span className="footer-dot" />
              Local demo · saved in this browser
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
                  <ArrowLeft size={14} /> Back to threads
                </Button>
                <h1>What would you like to work on?</h1>
                <p>
                  Start with a rough idea. Discovery helps you shape the first
                  useful version.
                </p>
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    create();
                  }}
                >
                  <label htmlFor="idea">Your idea</label>
                  <textarea
                    autoFocus
                    id="idea"
                    placeholder="A simple inbox where our team can collect and try new ideas…"
                    maxLength={4000}
                    value={idea}
                    onChange={(e) => setIdea(e.target.value)}
                    required
                  />
                  <p className="muted-note">
                    Start with your idea. Bring people in whenever you need
                    them.
                  </p>
                  <div className="new-actions">
                    <Button
                      type="button"
                      variant="ghost"
                      onClick={() => setCreating(false)}
                    >
                      Cancel
                    </Button>
                    <Button type="submit" disabled={!idea.trim()}>
                      Start thread <ArrowUpRight size={14} />
                    </Button>
                  </div>
                </form>
              </div>
            ) : thread ? (
              <Detail
                key={thread.id}
                thread={thread}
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
