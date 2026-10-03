import { createThread, addMember, transition } from "./workflow.mjs";
export function addDemoThreads(existing) {
  const definitions = [
    ["DEMO-CALCULATOR", "Build a simple calculator", "calculator", "prototype"],
    ["DEMO-IDEAS", "A shared inbox for good ideas", "ideas", "prototype"],
    ["DEMO-NOTES", "Keep meeting decisions easy to find", "notes", "review"],
    [
      "DEMO-ESTIMATE",
      "Estimate a project before committing",
      "estimate",
      "released",
    ],
  ];
  const added = definitions
    .filter(([id]) => !existing.some((t) => t.id === id))
    .slice(0, Math.max(0, 100 - existing.length))
    .map(([id, title, previewKind, phase]) => {
      let t = {
        ...addMember(createThread(title, id), "Sam", "reviewer"),
        previewKind,
      };
      t = transition(
        t,
        "message",
        "owner",
        previewKind === "calculator"
          ? "Build a calculator with addition, subtraction, multiplication, division, decimals, and a clear button."
          : previewKind === "ideas"
            ? "Let anyone add an idea, then mark it complete. Keep the first version small."
            : previewKind === "notes"
              ? "Capture short notes and decisions. Search by words in a note, and remove obsolete notes."
              : "Use hours and an hourly rate to estimate the cost. Update the total as either input changes.",
      );
      for (const action of ["build", "complete"])
        t = transition(t, action, "owner");
      if (previewKind === "notes" || previewKind === "estimate") {
        t = transition(t, "review", "owner");
        t = transition(
          t,
          "message",
          "owner",
          previewKind === "notes"
            ? "Make searching notes the first interaction."
            : "Show the estimated total prominently before committing.",
        );
      }
      if (phase !== "prototype") t = transition(t, "review", "owner");
      if (phase === "released") t = transition(t, "release", "member-2");
      return t;
    });
  return [...added, ...existing];
}
