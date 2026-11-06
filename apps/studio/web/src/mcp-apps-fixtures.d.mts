import type { CallToolResult } from "@modelcontextprotocol/client";

export function shapedResult(text: string, options: { origin: string; project: string; walkthrough: unknown; now?: number }): CallToolResult;
