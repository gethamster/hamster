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

export function TalkToolCall({ call }: TalkToolCallProps): ReactNode {
  const { name, sends, getsBack, refused } = call.payload;
  return <div className="mcp-talk-call" data-operation={call.tool.name} data-server={call.tool.server}>
    <code className="mcp-talk-call-name">{name}</code>
    {(sends || getsBack || refused) && <dl className="mcp-talk-payload">
      {sends && <div><dt>Sends</dt>{" "}<dd><code>{sends}</code></dd></div>}
      {getsBack && <div><dt>Gets back</dt>{" "}<dd><code>{getsBack}</code></dd></div>}
      {refused && <div><dt>Refused</dt>{" "}<dd><code>{refused}</code></dd></div>}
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
