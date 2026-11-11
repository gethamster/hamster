import type { Ref } from "react";
import { MAP_STATE_NAMES } from "./MapLanguage.mjs";
import { toolException, toolHash, toolLabel, type ToolRecord } from "./mcp-surface-index.mjs";
import "./map-language.css";
import "./mcp-tool-call-item.css";

export function ToolCallItem({ operation, context = "journey", elementRef, groupName }: {
  operation: ToolRecord;
  context?: "journey" | "index";
  elementRef?: Ref<HTMLAnchorElement>;
  groupName?: string;
}) {
  const exception = toolException(operation);
  return <a href={toolHash(operation)} ref={elementRef}
    className="mcp-tool-call-row"
    data-operation={operation.name} data-server={operation.server}
    data-unmapped={context === "index" || undefined}
    data-context={context} title={operation.description}>
    <code>{toolLabel(operation)}</code>
    {groupName && <span className="mcp-tool-call-group">{groupName}</span>}
    {exception && <span className="mcp-tool-call-exception"
      data-blocked={exception === MAP_STATE_NAMES.blocked || undefined}>{exception}</span>}
  </a>;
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
