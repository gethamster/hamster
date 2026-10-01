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
    request: typeof feedback === "string" ? feedback : "",
  };
}
