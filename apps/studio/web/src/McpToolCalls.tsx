import type { ReactNode } from "react";
import { ToolCallItem, MissingToolCallItem } from "./McpToolCallItem";
import { toolKey, type ToolCalls } from "./mcp-surface-index.mjs";
import "./mcp-tool-calls.css";

type ToolCallsBlockProps = {
  calls?: ToolCalls;
};

export function ToolCallsBlock({ calls }: ToolCallsBlockProps): ReactNode {
  if (!calls?.tools.length && !calls?.missing.length && !calls?.unresolved?.length) return null;
  return <section className="mcp-tool-calls journey-scenario-note" data-tool-calls aria-label="Tool calls">
    <h5>Tool calls</h5>
    <ul>
      {calls?.tools.map(operation => <li key={toolKey(operation)}><ToolCallItem operation={operation} /></li>)}
      {calls?.missing.map(item => <li key={item.name}><MissingToolCallItem item={item} /></li>)}
      {calls?.unresolved?.map(raw => <li key={raw}><div className="mcp-tool-call-row" data-unresolved-call>
        <code>{raw}</code>
      </div></li>)}
    </ul>
  </section>;
}
