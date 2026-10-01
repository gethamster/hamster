const previews = {
  calculator: {
    name: "Calculator",
    summary:
      "Four-function calculator with decimal input, a clear action, and keyboard support.",
    files: ["Calculator.tsx", "calculator-state.mjs", "calculator.css"],
  },
  ideas: {
    name: "Ideas inbox",
    summary: "Add ideas and mark them complete in an inbox.",
    files: ["Preview.tsx"],
  },
  notes: {
    name: "Decision notebook",
    summary: "Capture decisions, search the list, and remove notes.",
    files: ["ExtraPreviews.tsx", "Preview.tsx"],
  },
  estimate: {
    name: "Project estimate",
    summary:
      "Change estimated hours and the hourly rate to calculate labor cost.",
    files: ["ExtraPreviews.tsx", "Preview.tsx"],
  },
};
const changes = {
  calculator: [
    { id: "arithmetic", title: "Calculate with the four basic operations", summary: "Enter whole numbers or decimals, then add, subtract, multiply, or divide. Clear resets the calculation so you can start again.", files: ["calculator-state.mjs", "Calculator.tsx"] },
    { id: "keyboard", title: "Use the keyboard or the keypad", summary: "Number and operator keys work alongside the on-screen buttons. Enter calculates the result and Escape clears it, with labeled controls and an announced result.", files: ["Calculator.tsx"] },
    { id: "layout", title: "Keep the result and controls easy to scan", summary: "A separate result display sits above a four-column keypad. The calculator adapts to the preview width while keeping the operator buttons distinct.", files: ["calculator.css"] },
  ],
  ideas: [
    { id: "capture", title: "Capture an idea in one step", summary: "Type an idea and add it directly to the inbox. Blank entries are disabled and the input clears after adding an idea.", files: ["Preview.tsx"] },
    { id: "completion", title: "See what is still open", summary: "Mark ideas complete in place. Completed ideas stay visible with a strike-through, and the open count updates as you work.", files: ["Preview.tsx"] },
  ],
  notes: [
    { id: "notes", title: "Capture and remove decisions", summary: "Add a decision to the notebook or remove one you no longer need. Blank notes cannot be added, and each note is limited to 500 characters.", files: ["ExtraPreviews.tsx"] },
    { id: "search", title: "Find a decision while you type", summary: "Filter the notebook by its contents without changing the saved list. Search ignores capitalization and shows an empty state when nothing matches.", files: ["ExtraPreviews.tsx", "Preview.tsx"] },
  ],
  estimate: [
    { id: "estimate", title: "See the cost of different estimates", summary: "Change the estimated hours or hourly rate and the labor total updates immediately. The total is displayed in US dollars.", files: ["ExtraPreviews.tsx"] },
    { id: "bounds", title: "Keep the estimate within usable bounds", summary: "The calculation treats blank and negative values as zero and caps each input at 100,000. Taxes and expenses are excluded from the labor estimate.", files: ["ExtraPreviews.tsx", "Preview.tsx"] },
  ],
};
export function prototypeInfo(kind, feedback = "") {
  const key =
    !kind || kind === "ideas"
      ? "ideas"
      : kind === "calculator" || kind === "notes"
        ? kind
        : "estimate";
  return {
    ...previews[key],
    files: [...previews[key].files],
    changes: changes[key].map((change) => ({ ...change, files: [...change.files] })),
    request: typeof feedback === "string" ? feedback : "",
  };
}
