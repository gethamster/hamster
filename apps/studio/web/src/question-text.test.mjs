import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { markdownLinkLabels } from "./markdown.mjs";

test("a stored question's Markdown links read as their labels in plain text", () => {
  const question = "Push a first commit, or open [the project's Source settings](https://h.example/#settings/projects/p/source). Then retry.";
  assert.equal(markdownLinkLabels(question), "Push a first commit, or open the project's Source settings. Then retry.");
  assert.equal(markdownLinkLabels("No link [here] (x) or [a](javascript:alert(1))."), "No link [here] (x) or [a](javascript:alert(1)).");
  assert.equal(markdownLinkLabels(undefined), "");
});

// Studio links stored team questions as Markdown. These views show a question as plain text,
// so each must pass it through markdownLinkLabels (or render it as prose with links).
test("plain-text views of a team question do not show its raw Markdown links", () => {
  const views = [
    ["mcp-apps/cards/Question.tsx", "title={card.question ||"],
    ["mcp-apps/cards/Guidance.tsx", "title={question.question}"],
    ["chief/GlobalSearchDialog.tsx", "{conversation.question?.question}"],
    ["chief/GlobalSearchDialog.tsx", "? item.question.question :"],
    // The thread Journey shows a waiting question as a milestone title.
    ["thread-milestones.mjs", "title: cleanLine(question.question,"],
  ];
  for (const [file, raw] of views) {
    const source = readFileSync(new URL(file, import.meta.url), "utf8");
    assert.ok(!source.includes(raw), `${file} renders ${raw}`);
    assert.ok(source.includes("markdownLinkLabels("), `${file} does not use markdownLinkLabels`);
  }
});
