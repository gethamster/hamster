import { useState } from "react";
import { ChatComposer } from "./components/ChatComposer";
import { useLocalDraft } from "./components/useLocalDraft";
import type { ThreadCommand } from "./api";
import { runAction } from "./run-action";

/** What a thread's open question needs to take its member's answer from the page. */
export type QuestionAnswering = { threadId: string; command: ThreadCommand; currentUserId: string };

/**
 * A free-text answer to an open question the delivery sandbox asked this member. Any open
 * question addressed to the viewer takes one, whatever it asked; the work continues with it.
 */
export function TeamQuestionAnswer({ questionId, answering }: { questionId: string; answering: QuestionAnswering }) {
  const { threadId, command, currentUserId } = answering;
  const [answer, setAnswer, clearAnswer] = useLocalDraft([threadId, "team-question", questionId, currentUserId, "answer"]);
  const [error, setError] = useState("");
  return <ChatComposer label="Answer" value={answer} submitLabel="Answer" error={error}
    textareaProps={{ placeholder: "Your answer…", onChange: event => setAnswer(event.target.value) }}
    onSubmit={async () => {
      setError("");
      const outcome = await runAction(() => command("answer_question", { questionId, answer }), { onFormError: setError });
      if (outcome === "ok") clearAnswer();
    }} />;
}
