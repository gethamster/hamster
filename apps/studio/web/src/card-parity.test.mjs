import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { inlineCardOf, inlineCardView } from "./agent-events.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const parityPath = path.resolve(here, "../../server/src/cards/parity.json");
const inlineCardSourcePath = path.resolve(here, "./chief/InlineCard.tsx");
const mcpViewSourcePath = path.resolve(here, "./mcp-apps/View.tsx");

test("Studio Web Chief InlineCard registry and inlineCardOf match cards/parity.json", () => {
  const parity = JSON.parse(fs.readFileSync(parityPath, "utf8"));
  const inlineCardSource = fs.readFileSync(inlineCardSourcePath, "utf8");

  assert.equal(parity.version, 1);
  const kinds = Object.entries(parity.kinds);
  assert.ok(kinds.length > 0, "parity.json must list card kinds");

  for (const [kind, row] of kinds) {
    if (row.studioWebChief === "native" && row.webSurface === "inline") {
      // Every native inline kind (and its aliases) must be registered in InlineCard.tsx CARDS.
      assert.match(
        inlineCardSource,
        new RegExp(`\\b${kind}\\s*:`),
        `InlineCard.tsx CARDS is missing native inline kind "${kind}"`,
      );
      for (const alias of row.aliases ?? []) {
        assert.match(
          inlineCardSource,
          new RegExp(`\\b${alias}\\s*:`),
          `InlineCard.tsx CARDS is missing alias "${alias}" for "${kind}"`,
        );
      }
      if (kind === "source") {
        const projected = inlineCardOf({
          toolName: "source_readiness",
          output: { projectId: "proj-1", provider: "github", card: { kind, projectId: "proj-1" } },
        });
        assert.equal(projected?.kind, kind);
        assert.equal(projected?.projectId, "proj-1");
      } else {
        const projected = inlineCardOf({
          toolName: "chief_card",
          output: {
            card: {
              kind,
              title: `Title for ${kind}`,
              status: { label: "Active", tone: "info" },
              draw: row.draw,
              summary: `Summary for ${kind}`,
              link: { url: `https://foundry.tryhamster.com/${kind}/1`, label: "Open in Hamster" },
              data: { id: "item-1" },
              actions: [
                {
                  id: "act-1",
                  label: "Accept",
                  style: "primary",
                  operation: "knowledge.decide",
                  arguments: { documentId: "item-1" },
                  needs: "decide",
                  allowed: true,
                },
              ],
            },
          },
        });
        assert.deepEqual(projected, {
          kind,
          title: `Title for ${kind}`,
          status: { label: "Active", tone: "info" },
          draw: row.draw,
          summary: `Summary for ${kind}`,
          link: { url: `https://foundry.tryhamster.com/${kind}/1`, label: "Open in Hamster" },
          data: { id: "item-1" },
          actions: [
            {
              id: "act-1",
              label: "Accept",
              style: "primary",
              operation: "knowledge.decide",
              arguments: { documentId: "item-1" },
              needs: "decide",
              allowed: true,
            },
          ],
        });
      }
    } else {
      // Every non-inline / link-only kind must project cleanly with summary + safe link fallback.
      const projected = inlineCardOf({
        toolName: "chief_card",
        output: {
          card: {
            kind,
            title: `Title for ${kind}`,
            summary: `Summary for ${kind}`,
            link: { url: `https://foundry.tryhamster.com/${kind}/1`, label: "Open in Hamster" },
          },
        },
      });
      assert.deepEqual(projected, {
        kind,
        title: `Title for ${kind}`,
        summary: `Summary for ${kind}`,
        link: { url: `https://foundry.tryhamster.com/${kind}/1`, label: "Open in Hamster" },
      });
    }
  }

  // Generic LinkCard fallback must exist in InlineCard.tsx.
  assert.match(inlineCardSource, /export function LinkCard\b/);
  assert.match(inlineCardSource, /<LinkCard\s+card=\{props\.card\}\s*\/>/);

  // MCP Card View must render a dedicated component for every native MCP kind that has its own view.
  const mcpViewSource = fs.readFileSync(mcpViewSourcePath, "utf8");
  for (const kind of ["decisions", "decision", "thread", "threads", "guidance", "capture", "message", "source", "question"]) {
    assert.equal(parity.kinds[kind]?.mcpCardView, "native", `parity.json should mark "${kind}" native in mcpCardView`);
    assert.match(
      mcpViewSource,
      new RegExp(`case\\s+"${kind}"\\s*:`),
      `mcp-apps/View.tsx is missing native case for "${kind}"`,
    );
  }
  assert.equal(parity.kinds.notice?.mcpCardView, "native", 'parity.json should mark "notice" (alias "incident") native in mcpCardView');
  assert.match(mcpViewSource, /case\s+"incident"\s*:/, 'mcp-apps/View.tsx is missing native case for "incident"');

  // Web Chief DecisionCard must decide through the authenticated Studio endpoint with exact revision, idempotency key, and 409 stale handling.
  const chiefCardsSource = fs.readFileSync(path.resolve(here, "./chief/cards/ChiefDescriptorCards.tsx"), "utf8");
  assert.match(chiefCardsSource, /\/knowledge\/decisions/);
  assert.match(chiefCardsSource, /operationId:\s*opId/);
  assert.match(chiefCardsSource, /revision:\s*target\.revision/);
  assert.match(chiefCardsSource, /failure\.status\s*===\s*409/);

  // Studio Web Chief omits generic "Open in Hamster" links via its surface capability while ThreadsCard renders all returned rows in a scrollable container.
  assert.match(chiefCardsSource, /STUDIO_WEB_CARD_SURFACE\s*=\s*\{\s*showOpenInHamster:\s*false\s*,?\s*\}/);
  assert.match(chiefCardsSource, /overflow-y-auto/);
  const threadsCardMatch = chiefCardsSource.match(/export function ThreadsCard\b[\s\S]*?^export function ThreadCard\b/m);
  assert.ok(threadsCardMatch, "ThreadsCard definition must exist");
  assert.doesNotMatch(threadsCardMatch[0], /\.slice\(\s*0\s*,\s*6\s*\)/, "ThreadsCard must not truncate returned threads to 6 rows");

  // Markdown links in Chief responses show pointer cursor on hover (overriding @layer base cursor: default).
  const markdownCss = fs.readFileSync(path.resolve(here, "./markdown-view.css"), "utf8");
  assert.match(markdownCss, /\.markdown-view\s+a\s*\{[^}]*cursor:\s*pointer;/);

  // Unsafe URLs (including protocol-relative //, /\ and ASCII control-char bypasses) are stripped so unsafe links never render as hrefs.
  for (const badUrl of ["javascript:alert(1)", "//evil.example/phish", "/\\evil.example/phish", "/\t/evil.example/phish", "/\n/evil.example/phish"]) {
    const unsafe = inlineCardOf({
      toolName: "chief_card",
      output: {
        card: {
          kind: "decision",
          link: { url: badUrl, label: "Bad" },
        },
      },
    });
    assert.equal(unsafe, null, `expected unsafe URL to be rejected: ${badUrl}`);
  }

  // inlineCardView preserves title/summary/link when an early card transitions to a newer link-only placed card.
  const view = inlineCardView(
    { kind: "github", projectId: "proj-1", baseRevision: 0, baseReplies: 0 },
    {
      kind: "decision",
      title: "Card parity",
      summary: "Proposal waiting for a decision.",
      link: { url: "https://foundry.tryhamster.com/knowledge/doc-1", label: "Review in Hamster" },
      precedingId: null,
      revision: 1,
    },
  );
  assert.equal(view?.card.kind, "decision");
  assert.equal(view?.card.title, "Card parity");
  assert.equal(view?.card.summary, "Proposal waiting for a decision.");
  assert.deepEqual(view?.card.link, {
    url: "https://foundry.tryhamster.com/knowledge/doc-1",
    label: "Review in Hamster",
  });
});
