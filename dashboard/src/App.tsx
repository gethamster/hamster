import { Detail } from "./ThreadDetail";
import { useEffect, useState } from "react";
import {
  ArrowUpRight,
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
import { threads, filterThreads, selectedThread } from "./threads.mjs";
import { createThread, transition, decode, encode } from "./workflow.mjs";

type Thread = ReturnType<typeof createThread>;
const key = "system-threads-workflow-v1";
function seed() {
  return threads.map((t, index) => {
    let thread = { ...createThread(t.goal, "Team", t.id), title: t.title };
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
        step === "release" ? "reviewer" : "owner",
      );
    return thread;
  });
}
function initial() {
  try {
    const raw = localStorage.getItem(key);
    return {
      items: decode(raw) || seed(),
      notice:
        raw && !decode(raw)
          ? "Saved demo data could not be read. Sample threads restored."
          : "",
    };
  } catch {
    return {
      items: seed(),
      notice: "Storage unavailable. Changes will last for this session only.",
    };
  }
}
function StateIcon({ state }: { state: string }) {
  const Icon =
    state === "Done" ? Check : state === "Needs you" ? CircleDot : Circle;
  return <Icon size={14} />;
}
export default function App() {
  const [loaded] = useState(initial);
  const [items, setItems] = useState<Thread[]>(loaded.items);
  const [notice, setNotice] = useState(loaded.notice);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("All");
  const [selected, setSelected] = useState(items[0].id);
  const [creating, setCreating] = useState(false);
  const [idea, setIdea] = useState("");
  const [scope, setScope] = useState("Individual");
  useEffect(() => {
    try {
      localStorage.setItem(key, encode(items));
    } catch {
      setNotice(
        "Could not save this demo. Your changes remain available for this session.",
      );
    }
  }, [items]);
  const visible = filterThreads(items, filter, query);
  const thread = selectedThread(visible, selected);
  function applyItems(next: Thread[]) {
    encode(next); // Preflight the same schema and size constraints used by reload.
    setItems(next);
  }
  function create() {
    try {
      if (items.length >= 100)
        throw new Error("This local demo supports up to 100 threads.");
      const t = createThread(
        idea,
        scope,
        `TH-${crypto.randomUUID().slice(0, 8)}`,
      );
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
    <div className="app-shell">
      <header className="app-header">
        <a href="/" className="wordmark">
          <Layers2 size={20} />
          System
        </a>
        <span className="header-slash">/</span>
        <span className="header-page">Threads</span>
        <Badge variant="secondary" className="demo-badge">
          Interactive demo
        </Badge>
        <span className="demo-note">
          Saved in this browser · services not connected
        </span>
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
        <aside className="thread-sidebar" aria-label="Threads">
          <div className="list-heading">
            <h1>Threads</h1>
            <span>{items.length}</span>
            <Button
              size="icon"
              variant="outline"
              aria-label="New thread"
              className="ml-auto"
              onClick={() => setCreating(true)}
            >
              <Plus size={16} />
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
                className={`thread-row ${thread?.id === t.id ? "selected" : ""}`}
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
            One conversation. A shared way forward.
          </div>
        </aside>
        <section className="detail-pane">
          {creating ? (
            <div className="new-thread">
              <div className="eyebrow">SOMETHING WORTH BUILDING</div>
              <h2>What would you like to work on?</h2>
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
                <label>Workspace</label>
                <div className="scope-options">
                  {["Individual", "Team"].map((s) => (
                    <button
                      type="button"
                      key={s}
                      className={scope === s ? "active" : ""}
                      aria-pressed={scope === s}
                      onClick={() => setScope(s)}
                    >
                      <strong>
                        {s === "Individual" ? "Just me" : "With my team"}
                      </strong>
                      <span>
                        {s === "Individual"
                          ? "Your ideas, at your pace."
                          : "Shared context and review."}
                      </span>
                    </button>
                  ))}
                </div>
                <p className="muted-note">
                  This local demo stays in your browser. Team participants and
                  assistant replies are simulated.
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
      </main>
    </div>
  );
}
