import type { McpUiHostContext, McpUiTheme } from "@modelcontextprotocol/ext-apps";

/**
 * The MCP Apps hosts the card view is drawn in, as the card harness and Studio's MCP Apps index both simulate them:
 * ChatGPT sends no style variables; claude.ai and Claude Desktop send Claude's.
 */
export type HostShape = "chatgpt" | "claude" | "desktop";

/** Claude's color style variables, light and dark, from claude.com's MCP Apps design guidelines. */
const CLAUDE_COLORS: Record<string, [light: string, dark: string]> = {
  "--color-background-primary": ["#FFFFFF", "#30302E"],
  "--color-background-secondary": ["#F5F4ED", "#262624"],
  "--color-background-tertiary": ["#FAF9F5", "#141413"],
  "--color-background-inverse": ["#141413", "#FAF9F5"],
  "--color-background-info": ["#D6E4F6", "#253E5F"],
  "--color-background-danger": ["#F7ECEC", "#602A28"],
  "--color-background-success": ["#E9F1DC", "#1B4614"],
  "--color-background-warning": ["#F6EEDF", "#483A0F"],
  "--color-text-primary": ["#141413", "#FAF9F5"],
  "--color-text-secondary": ["#3D3D3A", "#C2C0B6"],
  "--color-text-tertiary": ["#73726C", "#9C9A92"],
  "--color-text-inverse": ["#FFFFFF", "#141413"],
  "--color-text-info": ["#3266AD", "#80AADD"],
  "--color-text-danger": ["#7F2C28", "#EE8884"],
  "--color-text-success": ["#265B19", "#7AB948"],
  "--color-text-warning": ["#5A4815", "#D1A041"],
  "--color-border-primary": ["rgb(31 30 29 / 40%)", "rgb(222 220 209 / 40%)"],
  "--color-border-secondary": ["rgb(31 30 29 / 30%)", "rgb(222 220 209 / 30%)"],
  "--color-border-tertiary": ["rgb(31 30 29 / 15%)", "rgb(222 220 209 / 15%)"],
  "--color-ring-primary": ["rgb(20 20 19 / 70%)", "rgb(250 249 245 / 70%)"],
};
/** Claude's font family, heading size and weight, radius and border width variables, the same in both themes. */
const CLAUDE_SHAPES: Record<string, string> = {
  "--font-heading-md-size": "16px",
  "--font-heading-md-line-height": "1.4",
  "--font-weight-semibold": "600",
  "--font-sans": "Anthropic Sans, sans-serif",
  "--border-radius-sm": "6px",
  "--border-radius-md": "8px",
  "--border-radius-lg": "10px",
  "--border-radius-xl": "12px",
  "--border-width-regular": "0.5px",
};

/** The host context's `styles` for a theme: Claude's variables for claude and desktop, none for chatgpt. */
export function hostStyles(host: HostShape, theme: McpUiTheme): Pick<McpUiHostContext, "styles"> {
  if (host === "chatgpt") return {};
  const colors = Object.fromEntries(Object.entries(CLAUDE_COLORS).map(([name, pair]) => [name, pair[theme === "dark" ? 1 : 0]]));
  return { styles: { variables: { ...colors, ...CLAUDE_SHAPES } as NonNullable<McpUiHostContext["styles"]>["variables"] } };
}

/** The conversation background a card sits on (ChatGPT's; Claude's tertiary background token in light, its secondary
 * one in dark) and the edge the host draws around an inline card. */
export function hostChrome(host: HostShape, theme: McpUiTheme): { background: string; edge: string } {
  const edge = theme === "dark" ? "#444" : "#ccc";
  if (host === "chatgpt") return { background: theme === "dark" ? "#212121" : "#FFFFFF", edge };
  return { background: theme === "dark" ? "#262624" : "#FAF9F5", edge };
}
