import type { ReactNode } from "react";
import { ToolCallItem, MissingToolCallItem } from "./McpToolCallItem";
import { toolKey, type CapabilityGroup, type ToolCalls } from "./mcp-surface-index.mjs";
import "./mcp-tool-calls.css";

type ToolCallsBlockProps = {
  calls?: ToolCalls;
  showGroups?: boolean;
  groups?: CapabilityGroup[];
};

export function ToolCallsBlock({ calls, showGroups = false, groups = [] }: ToolCallsBlockProps): ReactNode {
  const groupOnly = showGroups ? groups.filter(group =>
    !calls?.tools.some(operation => group.operations.includes(toolKey(operation)))) : [];
  if (!calls?.tools.length && !calls?.missing.length && !calls?.unresolved?.length && !groupOnly.length) return null;
  return <section className="mcp-tool-calls journey-scenario-note" data-tool-calls aria-label="Tool calls">
    <h5>Tool calls</h5>
    <ul>
      {calls?.tools.map(operation => <li key={toolKey(operation)}><ToolCallItem operation={operation}
        groupName={showGroups ? groups.find(group => group.operations.includes(toolKey(operation)))?.name : undefined} /></li>)}
      {calls?.missing.map(item => <li key={item.name}><MissingToolCallItem item={item} /></li>)}
      {calls?.unresolved?.map(raw => <li key={raw}><div className="mcp-tool-call-row" data-unresolved-call>
        <code>{raw}</code>
      </div></li>)}
      {groupOnly.map(group => <li key={group.id}><div className="mcp-tool-call-row" data-capability-group={group.id}>
        <span>{group.name}</span><span className="mcp-tool-call-group">{group.operations.length} {group.operations.length === 1 ? "tool" : "tools"}</span>
      </div></li>)}
    </ul>
  </section>;
}
