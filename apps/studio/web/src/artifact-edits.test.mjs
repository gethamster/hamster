import test from "node:test";
import assert from "node:assert/strict";
import { createThread, encode, decode } from "./workflow.mjs";
import { jobsFor, approveArtifact } from "./jobs.mjs";
import {
  validArtifactDrafts,
} from "./artifact-edits.mjs";
const doc = {
  type: "doc",
  content: [
    { type: "paragraph", content: [{ type: "text", text: "Changed" }] },
  ],
};
const fixture = () => {
  const t = createThread("Idea", "TEST");
  return {...t,jobs:{...jobsFor(t),artifacts:[{id:"fixture-artifact",title:"Brief",body:"Original",approverId:"owner",status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
};
test("edits roundtrip independently of approved evidence", () => {
  const t = fixture(), id = t.jobs.artifacts[0].id, approved = approveArtifact(t, id, "owner");
  const draft = { artifactId: id, title: "Revised", body: "Changed", document: doc, updatedAt: "2026-10-01T16:00:00.000Z" };
  const next = {...approved, jobs: {...approved.jobs, documentDrafts: [draft]}};
  assert.equal(next.jobs.artifacts[0].body, "Original");
  assert.equal(next.jobs.artifacts[0].status, "approved");
  assert.deepEqual(decode(encode([next]))[0].jobs.documentDrafts, [draft]);
});
test("persisted drafts reject missing artifacts, excessive content and unsafe documents", () => {
  const t = fixture(),
    id = t.jobs.artifacts[0].id,
    input = { title: "Brief", body: "Changed", document: doc };
  assert.equal(validArtifactDrafts(t, [{artifactId: "missing", ...input, updatedAt: "2026-10-01T16:00:00.000Z"}]), false);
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
    assert.equal(validArtifactDrafts(t, [{artifactId: id, ...input, ...patch, updatedAt: "2026-10-01T16:00:00.000Z"}]), false);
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
  const next = {...t, jobs: {...t.jobs, documentDrafts: [{artifactId: id, title: "Brief", body: "Heading", document, updatedAt: "2026-10-01T16:00:00.000Z"}]}};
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
test("drafts cannot inherit decisions and stale version decisions are rejected", async () => {
  const { setArtifactReview } = await import("./jobs.mjs");
  const original = fixture();
  const thread = { ...original, members: [...original.members, {id: "sam", name: "Sam", role: "member"}] };
  const id = thread.jobs.artifacts[0].id;
  const approved = approveArtifact(thread, id, "owner");
  const edited = {...approved, jobs: {...approved.jobs, documentDrafts: [{artifactId: id, title: "Revised", body: "Changed", document: doc, updatedAt: "2026-10-01T16:00:00.000Z"}]}};
  assert.throws(() => setArtifactReview(edited, id, "owner", "approved"), /changed version/);
  const submitted = {...approved, jobs: {...approved.jobs, artifacts: [{...approved.jobs.artifacts[0], status: "pending", approvedAt: undefined, reviewEvents: [], version: 2, versions: [{...approved.jobs.artifacts[0], version: 1}], approverId: "sam", reviews: [{reviewerId: "sam", version: 2, status: "pending", at: "2026-10-01T16:00:00.000Z"}]}]}};
  assert.equal(submitted.jobs.artifacts[0].status, "pending");
  assert.equal(submitted.jobs.artifacts[0].versions[0].status, "approved");
  assert.throws(() => setArtifactReview(submitted, id, "sam", "approved", "", 1), /version has changed/);
  const reviewed = setArtifactReview(submitted, id, "sam", "approved", "Looks good", 2);
  assert.equal(decode(encode([reviewed]))[0].jobs.artifacts[0].reviews[0].comment, "Looks good");
  assert.equal(submitted.jobs.documentDrafts, undefined);
});

test("artifact decisions are append-only through withdrawal and rereview", async () => {
  const { setArtifactReview } = await import("./jobs.mjs");
  const { historyTimeline } = await import("./history-timeline.mjs");
  const thread = fixture(), id = thread.jobs.artifacts[0].id;
  const approved = setArtifactReview(thread, id, "owner", "approved", "Original decision");
  const withdrawn = setArtifactReview(approved, id, "owner", "pending");
  const changed = setArtifactReview(withdrawn, id, "owner", "changes_requested", "Revise the brief");
  const restored = decode(encode([changed]))[0];
  assert.deepEqual(restored.jobs.artifacts[0].reviewEvents.map(event => event.status), ["approved", "withdrawn", "changes_requested"]);
  const history = historyTimeline([], [], restored.jobs.artifacts, {members: restored.members});
  assert.equal(history.filter(row => row.id.startsWith("artifact-review:")).length, 3);
  assert.ok(history.some(row => row.comment === "Original decision"));
  assert.equal(approved.jobs.artifacts[0].reviewEvents.length, 1);
  const corrupt = structuredClone(restored);
  corrupt.jobs.artifacts[0].reviewEvents[0].version = 99;
  assert.throws(() => encode([corrupt]));
});
