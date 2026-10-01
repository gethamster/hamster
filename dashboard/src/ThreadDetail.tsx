import { useEffect, useRef, useState } from "react";
import {
  ArrowUp,
  ArrowUpRight,
  Check,
  Circle,
  CircleDot,
  Copy,
  Layers2,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { createThread, transition } from "./workflow.mjs";
type Thread = ReturnType<typeof createThread>;
import { Preview } from "./Preview";
function StateIcon({ state }: { state: string }) {
  const Icon =
    state === "Done" ? Check : state === "Needs you" ? CircleDot : Circle;
  return <Icon size={14} />;
}
export function Detail({
  thread,
  update,
}: {
  thread: Thread;
  update: (t: Thread) => void;
}) {
  const messagesRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const messages = messagesRef.current;
    if (messages) messages.scrollTop = messages.scrollHeight;
  }, [thread.messages.length]);
  const [actor, setActor] = useState("owner");
  const [draft, setDraft] = useState("");
  const [tab, setTab] = useState("work");
  const [error, setError] = useState("");
  const [copied, setCopied] = useState("");
  const [destination, setDestination] = useState("ChatGPT");
  function act(action: string) {
    try {
      update(transition(thread, action, actor, draft));
      setDraft("");
      setError("");
    } catch (e) {
      setError((e as Error).message);
    }
  }
  const canMessage = ["discovery", "prototype", "review"].includes(
    thread.phase,
  );
  const context = `Continue thread ${thread.id}: ${thread.title}\nWorkspace: ${thread.scope}\nBrief: ${thread.brief}\nCurrent step: ${thread.stage}\nRevision: ${thread.revision}\nLatest feedback: ${thread.feedback || "None"}\nThis is copied context from a local UX demo, not a connected thread. Responses must be manually added back to System.`;
  async function copy() {
    try {
      await navigator.clipboard.writeText(context);
      setCopied(`Context copied for ${destination}. Paste it into your chat.`);
    } catch {
      setCopied("Clipboard unavailable. Select and copy the context below.");
    }
  }
  return (
    <article className="thread-detail flow-detail">
      <div className="detail-meta">
        <span>{thread.project}</span>
        <span className="meta-slash">/</span>
        <span>{thread.id}</span>
        <Badge variant="outline" className="ml-auto gap-1.5 font-normal">
          <StateIcon state={thread.state} />
          {thread.stage}
        </Badge>
      </div>
      <h2>{thread.title}</h2>
      <div className="thread-toolbar">
        <span>One thread, from idea to release.</span>
        {thread.scope === "Team" && (
          <label>
            Viewing as{" "}
            <select
              aria-label="Demo participant"
              value={actor}
              onChange={(e) => setActor(e.target.value)}
            >
              <option value="owner">You · owner</option>
              <option value="reviewer">Sam · reviewer</option>
            </select>
          </label>
        )}
      </div>
      <div className="detail-tabs">
        <Button
          variant={tab === "work" ? "secondary" : "ghost"}
          size="sm"
          onClick={() => setTab("work")}
        >
          Thread
        </Button>
        <Button
          variant={tab === "handoff" ? "secondary" : "ghost"}
          size="sm"
          onClick={() => setTab("handoff")}
        >
          <ArrowUpRight size={14} />
          Continue in your assistant
        </Button>
      </div>
      {tab === "handoff" ? (
        <section className="handoff-card">
          <div className="eyebrow">YOUR ASSISTANT, SHARED CONTEXT</div>
          <h3>Pick up where you left off.</h3>
          <p>
            Take the brief and current revision to your preferred assistant.
            This concept is not connected to ChatGPT or Claude; copy context out
            and paste useful responses back into the thread.
          </p>
          <div className="assistant-options">
            {["ChatGPT", "Claude"].map((name) => (
              <Button
                key={name}
                variant={name === destination ? "secondary" : "outline"}
                onClick={() => {
                  setDestination(name);
                  setCopied("");
                }}
              >
                {name}
              </Button>
            ))}
          </div>
          <textarea
            aria-label="Assistant handoff context"
            readOnly
            value={context}
          />
          <Button onClick={copy}>
            <Copy size={14} />
            Copy for {destination}
          </Button>
          <p role="status">{copied}</p>
          <div className="privacy-note">
            Only this shared thread is included. No private assistant
            conversations are imported. Team members would resume the same
            thread through a connected plugin.
          </div>
        </section>
      ) : (
        <div className="work-columns">
          <section className="conversation" aria-label="Conversation">
            <div className="section-title">
              Conversation <span>Shared thread · demo replies</span>
            </div>
            <div className="messages" ref={messagesRef}>
              {thread.messages.map(
                (m: { author: string; text: string }, index: number) => (
                  <div
                    className={`message ${m.author === "You" ? "from-you" : ""}`}
                    key={index}
                  >
                    <div className="message-author">
                      <span className="avatar">
                        {m.author === "You" ? (
                          "Y"
                        ) : m.author.startsWith("Sam") ? (
                          "S"
                        ) : (
                          <Layers2 size={12} />
                        )}
                      </span>
                      {m.author}
                    </div>
                    <p>{m.text}</p>
                  </div>
                ),
              )}
            </div>
            {canMessage ? (
              <form
                className="composer"
                onSubmit={(e) => {
                  e.preventDefault();
                  act("message");
                }}
              >
                <textarea
                  aria-label="Message the thread"
                  placeholder={
                    thread.phase === "discovery"
                      ? "Clarify the idea, audience, or first useful outcome…"
                      : "What would you change?"
                  }
                  maxLength={4000}
                  value={draft}
                  onChange={(e) => setDraft(e.target.value)}
                />
                <div>
                  <span>
                    {actor === "owner" ? "You" : "Sam"} · visible to{" "}
                    {thread.scope === "Team" ? "the team" : "you"}
                  </span>
                  <Button
                    size="icon"
                    type="submit"
                    aria-label="Send message"
                    disabled={!draft.trim()}
                  >
                    <ArrowUp size={15} />
                  </Button>
                </div>
              </form>
            ) : (
              <p className="muted-note">
                {thread.phase === "released"
                  ? "This demo thread is complete. Start a new thread to explore another idea."
                  : "The agreed brief is ready. Open the sample prototype to review and give feedback."}
              </p>
            )}
            {error && (
              <p role="alert" className="form-error">
                {error}
              </p>
            )}
          </section>
          <aside className="artifact" aria-label="Current artifact">
            <div className="section-title">
              {thread.phase === "discovery"
                ? "The brief"
                : thread.phase === "review"
                  ? "Release review"
                  : thread.phase === "released"
                    ? "Released version"
                    : "The prototype"}
              <span>
                {thread.revision ? `Revision ${thread.revision}` : "Draft"}
              </span>
            </div>
            {thread.phase === "discovery" ? (
              <>
                <h3>The first useful version</h3>
                <p className="brief-copy">{thread.brief}</p>
                <div className="artifact-rule" />
                <h4>How we’ll review it</h4>
                <ul>
                  <li>Try a small, interactive first slice.</li>
                  <li>Leave feedback in this thread.</li>
                  <li>Approve an exact revision before release.</li>
                </ul>
                <p className="muted-note">
                  Demo scope: a reusable ideas-inbox preview. Your brief is
                  preserved; real Discovery and Delivery are not connected.
                </p>
                <Button
                  className="wide-button"
                  disabled={actor !== "owner"}
                  onClick={() => act("build")}
                >
                  Agree & build prototype <ArrowUpRight size={14} />
                </Button>
                {actor !== "owner" && (
                  <p className="muted-note">
                    The owner agrees the scope and starts delivery.
                  </p>
                )}
              </>
            ) : thread.phase === "building" ? (
              <>
                <div className="build-placeholder">
                  <Layers2 size={28} />
                  <h3>The brief is agreed.</h3>
                  <p>
                    In the connected product, Delivery works here while you
                    carry on. Explore that handoff with a sample preview.
                  </p>
                </div>
                <Button className="wide-button" onClick={() => act("complete")}>
                  Open sample prototype <ArrowUpRight size={14} />
                </Button>
              </>
            ) : (
              <>
                <Preview thread={thread} />
                {thread.phase === "prototype" ? (
                  <>
                    <p className="muted-note">
                      Interactive template · local demo only. Try it above,
                      leave feedback, or review this revision.
                    </p>
                    <Button
                      className="wide-button"
                      onClick={() => act("review")}
                    >
                      Review release <ArrowUpRight size={14} />
                    </Button>
                  </>
                ) : thread.phase === "review" ? (
                  <div className="release-card">
                    <h4>Release revision {thread.approvedRevision}</h4>
                    <p>
                      Target: demo environment
                      <br />
                      Evidence: sample interaction only
                      <br />
                      Approver:{" "}
                      {thread.scope === "Team"
                        ? "Sam · reviewer"
                        : "You · owner"}
                    </p>
                    <p className="muted-note">
                      No production checks or deployment are connected. Feedback
                      creates a new revision and clears this review.
                    </p>
                    <Button
                      className="wide-button"
                      disabled={
                        thread.scope === "Team"
                          ? actor !== "reviewer"
                          : actor !== "owner"
                      }
                      onClick={() => act("release")}
                    >
                      Approve & simulate release
                    </Button>
                    {thread.scope === "Team" && actor !== "reviewer" && (
                      <p className="muted-note">
                        Switch “Viewing as” to Sam to review the team handoff.
                      </p>
                    )}
                  </div>
                ) : (
                  <div className="release-card">
                    <h4>
                      <Check size={15} /> Revision {thread.revision} released in
                      demo
                    </h4>
                    <p>
                      The approved sample remains available above. Nothing was
                      deployed to a live environment.
                    </p>
                  </div>
                )}
              </>
            )}
          </aside>
        </div>
      )}
    </article>
  );
}
