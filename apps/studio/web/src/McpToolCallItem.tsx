import type { ReactNode } from "react";
import { MAP_STATE_NAMES } from "./MapLanguage.mjs";
import { toolException, toolLabel, type ToolRecord } from "./mcp-surface-index.mjs";
import type { ResolvedCall } from "./journey-flow.mjs";
import "./map-language.css";
import "./mcp-tool-call-item.css";

type ToolCallItemProps = { operation: ToolRecord; groupName?: string };

export function ToolCallItem({ operation, groupName }: ToolCallItemProps): ReactNode {
  const exception = toolException(operation);
  return <div className="mcp-tool-call-row" data-operation={operation.name} data-server={operation.server} data-context="journey" title={operation.description}>
    <code>{toolLabel(operation)}</code>
    {groupName && <span className="mcp-tool-call-group">{groupName}</span>}
    {exception && <span className="mcp-tool-call-exception">{exception}</span>}
  </div>;
}

type TalkToolCallProps = { call: ResolvedCall };

function payloadLabel(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const text = value.trim();
  if (!text || text === "[]" || /\b(?:unrecorded|unspecified|not established|unknown)\b/i.test(text)) return undefined;
  return text;
}

export function TalkToolCall({ call }: TalkToolCallProps): ReactNode {
  const sends = payloadLabel(call.payload?.sends);
  const getsBack = payloadLabel(call.payload?.getsBack);
  return <div className="mcp-talk-call" data-operation={call.tool.name} data-server={call.tool.server}>
    <code className="mcp-talk-call-name">{call.displayName ?? toolLabel(call.tool)}</code>
    {(sends || getsBack) && <dl className="mcp-talk-payload">
      {sends && <div><dt>Sends</dt><dd>{sends}</dd></div>}
      {getsBack && <div><dt>Gets back</dt><dd>{getsBack}</dd></div>}
    </dl>}
  </div>;
}

export function MissingToolCallItem({ item }: {
  item: { name: string; server?: string; description?: string };
}) {
  const label = <>
    <span data-missing-name>{item.name}</span>
    {item.server !== undefined && <span className="mcp-tool-call-exception">{item.server === "account" ? "Account" : "Instance"}</span>}
    <span className="mcp-tool-call-exception"><span className="map-not-built-mark" aria-hidden="true" />{MAP_STATE_NAMES.notBuilt}</span>
  </>;
  if (item.description) {
    return <details className="journey-step-details mcp-tool-call-missing" data-built="false">
      <summary className="mcp-tool-call-row">{label}</summary>
      <p>{item.description}</p>
    </details>;
  }
  return <div className="mcp-tool-call-row mcp-tool-call-missing" data-built="false">{label}</div>;
}
