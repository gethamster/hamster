import { ToolCallItem, MissingToolCallItem } from "./McpToolCallItem";
import { toolKey, type ToolCalls } from "./mcp-surface-index.mjs";
import "./mcp-tool-calls.css";

export function ToolCallsBlock({ calls }: { calls?: ToolCalls }) {
  if (!calls || (!calls.tools.length && !calls.missing.length)) return null;
  return <section className="mcp-tool-calls journey-scenario-note" data-tool-calls aria-label="Tool calls">
    <h5>Tool calls</h5>
    <ul>
      {calls.tools.map(operation => <li key={toolKey(operation)}><ToolCallItem operation={operation} context="journey" /></li>)}
      {calls.missing.map(item => <li key={item.name}><MissingToolCallItem item={item} /></li>)}
    </ul>
  </section>;
}
