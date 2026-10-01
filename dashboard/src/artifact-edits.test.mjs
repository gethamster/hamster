import test from "node:test";
import assert from "node:assert/strict";
import { createThread, encode, decode, transition } from "./workflow.mjs";
import { createArtifact, approveArtifact } from "./jobs.mjs";
import {
  artifactDraftFor,
  saveArtifactDraft,
  validArtifactDrafts,
} from "./artifact-edits.mjs";
const doc = {
  type: "doc",
  content: [
    { type: "paragraph", content: [{ type: "text", text: "Changed" }] },
  ],
};
const fixture = () =>
  createArtifact(createThread("Idea", "TEST"), "Brief", "Original", "owner");
test("edits roundtrip independently of approved evidence and caller objects", () => {
  const t = fixture(),
    id = t.jobs.artifacts[0].id,
    approved = approveArtifact(t, id, "owner");
  const next = saveArtifactDraft(approved, id, {
    title: "Revised",
    body: "Changed",
    document: doc,
  });
  assert.equal(artifactDraftFor(approved, id), undefined);
  assert.equal(next.jobs.artifacts[0].body, "Original");
  assert.equal(next.jobs.artifacts[0].status, "approved");
  assert.notEqual(artifactDraftFor(next, id).document, doc);
  assert.deepEqual(
    artifactDraftFor(decode(encode([next]))[0], id),
    artifactDraftFor(next, id),
  );
  const again = saveArtifactDraft(next, id, {
    title: "Revised again",
    body: "",
    document: { type: "doc", content: [{ type: "paragraph" }] },
  });
  assert.equal(again.jobs.documentDrafts.length, 1);
  assert.equal(artifactDraftFor(again, id).body, "");
  assert.equal(artifactDraftFor(next, id).body, "Changed");
});
test("rejects missing artifacts, excessive content and unsafe documents", () => {
  const t = fixture(),
    id = t.jobs.artifacts[0].id,
    input = { title: "Brief", body: "Changed", document: doc };
  assert.throws(() => saveArtifactDraft(t, "missing", input));
  for (const patch of [
    { title: "" },
    { title: "x".repeat(121) },
    { body: "x".repeat(100001) },
    { document: { type: "script" } },
    {
      document: {
        type: "doc",
        content: [
          {
            type: "paragraph",
            content: [
              {
                type: "text",
                text: "x",
                marks: [
                  { type: "link", attrs: { href: "javascript:alert(1)" } },
                ],
              },
            ],
          },
        ],
      },
    },
  ])
    assert.throws(() => saveArtifactDraft(t, id, { ...input, ...patch }));
  assert.equal(validArtifactDrafts(t, undefined), true);
  assert.equal(
    validArtifactDrafts(t, [
      { artifactId: "missing", ...input, updatedAt: new Date().toISOString() },
    ]),
    false,
  );
});
test("supports structured editing and refuses corrupt persisted drafts", () => {
  const t = fixture(),
    id = t.jobs.artifacts[0].id;
  const document = {
    type: "doc",
    content: [
      {
        type: "heading",
        attrs: { level: 2 },
        content: [{ type: "text", text: "Heading", marks: [{ type: "bold" }] }],
      },
      {
        type: "taskList",
        content: [
          {
            type: "taskItem",
            attrs: { checked: true },
            content: [{ type: "paragraph" }],
          },
        ],
      },
      {
        type: "table",
        content: [
          {
            type: "tableRow",
            content: [
              {
                type: "tableCell",
                attrs: { colspan: 1, rowspan: 1, colwidth: null },
                content: [{ type: "paragraph" }],
              },
            ],
          },
        ],
      },
    ],
  };
  const next = saveArtifactDraft(t, id, {
    title: "Brief",
    body: "Heading",
    document,
  });
  assert.equal(validArtifactDrafts(next, next.jobs.documentDrafts), true);
  assert.equal(
    validArtifactDrafts(next, [
      ...next.jobs.documentDrafts,
      ...next.jobs.documentDrafts,
    ]),
    false,
  );
  const corrupt = {
    ...next,
    jobs: {
      ...next.jobs,
      documentDrafts: [
        { ...next.jobs.documentDrafts[0], document: { type: "iframe" } },
      ],
    },
  };
  assert.throws(() => encode([corrupt]));
});
test("submitting a draft creates separate rich approval snapshot", async () => {
  const { submitArtifactDraft } = await import("./artifact-edits.mjs");
  const t = fixture(),
    id = t.jobs.artifacts[0].id;
  assert.throws(() => submitArtifactDraft(t, id, "owner"));
  const edited = saveArtifactDraft(t, id, {
    title: "Next revision",
    body: "x".repeat(5000),
    document: doc,
  });
  const submitted = submitArtifactDraft(edited, id, "owner");
  const snapshot = submitted.jobs.artifacts.at(-1);
  assert.notEqual(snapshot.id, id);
  assert.equal(snapshot.status, "pending");
  assert.deepEqual(snapshot.document, doc);
  assert.equal(submitted.jobs.artifacts[0].body, "Original");
  assert.equal(
    decode(encode([submitted]))[0].jobs.artifacts.at(-1).body.length,
    5000,
  );
  assert.throws(() => submitArtifactDraft(edited, id, "unknown"));
});
test("generated artifact overlays preserve release evidence references", () => {
  const t = transition(createThread("Idea", "GEN"), "build", "owner");
  const generated = t.records.artifacts[0];
  assert.ok(generated);
  const next = saveArtifactDraft(t, generated.id, {
    title: "Changed brief",
    body: "Changed",
    document: doc,
  });
  assert.deepEqual(next.records, t.records);
  assert.equal(
    artifactDraftFor(decode(encode([next]))[0], generated.id).title,
    "Changed brief",
  );
});

test("validates real editor schema JSON for tables and task lists", async () => {
  const { getSchema } = await import("@tiptap/core");
  const { default: StarterKit } = await import("@tiptap/starter-kit");
  const { TableKit } = await import("@tiptap/extension-table");
  const { TaskList, TaskItem } = await import("@tiptap/extension-list");
  const { validArtifactDocument } = await import("./artifact-edits.mjs");
  const schema = getSchema([
    StarterKit,
    TableKit,
    TaskList,
    TaskItem.configure({ nested: true }),
  ]);
  const paragraph = schema.nodes.paragraph.create(
    null,
    schema.text("Table content"),
  );
  const cell = schema.nodes.tableCell.create({ colwidth: [160] }, paragraph);
  const header = schema.nodes.tableHeader.create(null, paragraph);
  const row = schema.nodes.tableRow.create(null, [header, cell]);
  const table = schema.nodes.table.create(null, row);
  const task = schema.nodes.taskItem.create({ checked: true }, paragraph);
  const tasks = schema.nodes.taskList.create(null, task);
  const document = schema.nodes.doc.create(null, [table, tasks]).toJSON();
  assert.equal(validArtifactDocument(document), true);
  for (const content of [
    [{ type: "text", text: "No paragraph" }],
    [{ type: "paragraph", content: [{ type: "table" }] }],
    [{ type: "table", content: [{ type: "paragraph" }] }],
    [{ type: "taskList", content: [{ type: "paragraph" }] }],
    [{ type: "taskItem", content: [{ type: "heading" }] }],
  ])
    assert.equal(validArtifactDocument({ type: "doc", content }), false);
});
