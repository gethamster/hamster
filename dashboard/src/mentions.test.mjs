import test from "node:test";
import assert from "node:assert/strict";
import {
  mentionQuery,
  matchingMembers,
  insertMention,
  mentionSegments,
} from "./mentions.mjs";
const members = [
  { id: "1", name: "Sam Lee" },
  { id: "2", name: "Alex" },
  { id: "3", name: "Sam" },
];
test("mention query respects cursor, whitespace boundaries, spaces, and email addresses", () => {
  assert.deepEqual(mentionQuery("Ask @Sam L tomorrow", 10), {
    start: 4,
    end: 10,
    query: "Sam L",
  });
  assert.equal(mentionQuery("sam@example.com", 15), null);
  assert.equal(mentionQuery("No mention", 10), null);
  assert.equal(mentionQuery("@Sam\nnext", 9), null);
});
test("member matching is case insensitive and handles empty and unmatched queries", () => {
  assert.deepEqual(
    matchingMembers(members, "sAM l").map((m) => m.id),
    ["1"],
  );
  assert.equal(matchingMembers(members, "").length, 3);
  assert.deepEqual(matchingMembers(members, "nobody"), []);
});
test("mention insertion preserves surrounding text and replaces a token at the cursor", () => {
  const query = mentionQuery("Ask @Sam tomorrow", 7);
  assert.deepEqual(insertMention("Ask @Sam tomorrow", query, "Sam Lee"), {
    text: "Ask @Sam Lee tomorrow",
    cursor: 13,
  });
  assert.deepEqual(insertMention("Hi @", mentionQuery("Hi @", 4), "Alex"), {
    text: "Hi @Alex ",
    cursor: 9,
  });
});
test("render segments match full member names safely and prefer longest matches", () => {
  assert.deepEqual(
    mentionSegments(
      "Ask @Sam Lee, then @Alex. Not @Samwise or x@Alex.",
      members,
    ),
    [
      { text: "Ask ", mention: false },
      { text: "@Sam Lee", mention: true },
      { text: ", then ", mention: false },
      { text: "@Alex", mention: true },
      { text: ". Not @Samwise or x@Alex.", mention: false },
    ],
  );
  assert.deepEqual(mentionSegments("<script>alert(1)</script>", members), [
    { text: "<script>alert(1)</script>", mention: false },
  ]);
});

test("insertion preserves punctuation beside the mention", () => {
  assert.deepEqual(
    insertMention("Hi @Al, thanks", mentionQuery("Hi @Al, thanks", 6), "Alex"),
    { text: "Hi @Alex, thanks", cursor: 8 },
  );
});
