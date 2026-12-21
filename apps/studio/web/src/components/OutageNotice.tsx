import { useEffect, useState } from "react";
import { request } from "../api";

const LONG_LASTING = new Set([
  "team_model_out_of_credit",
  "team_model_key_invalid",
  "team_model_not_offered",
]);

const PEOPLE = "#settings/people";

/** After a long-lasting team-model failure, say whether admins were told. */
export function OutageNotice({ conversationId, reason, hidden }: {
  conversationId?: string | null;
  reason?: string;
  hidden?: boolean;
}) {
  const [notice, setNotice] = useState("");
  useEffect(() => {
    setNotice("");
    if (hidden || !conversationId || !reason || !LONG_LASTING.has(reason)) return;
    const query = new URLSearchParams({ reason });
    let cancelled = false;
    void request<{ notice: string }>(`/api/v1/conversations/${encodeURIComponent(conversationId)}/model-outage?${query}`)
      .then(value => { if (!cancelled) setNotice(value.notice || ""); })
      .catch(() => { if (!cancelled) setNotice(""); });
    return () => { cancelled = true; };
  }, [conversationId, reason, hidden]);
  if (!notice) return null;
  if (notice === "Admins have been told.") {
    return <p className="mt-0 mb-3 text-sm text-foreground">{notice}</p>;
  }
  return (
    <p className="mt-0 mb-3 text-sm text-foreground">
      <a href={PEOPLE} className="underline underline-offset-4 hover:text-foreground">Tell an admin</a>
    </p>
  );
}
