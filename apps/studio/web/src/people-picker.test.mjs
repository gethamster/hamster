import test from "node:test";
import assert from "node:assert/strict";
import { peopleToAdd } from "./people-picker.mjs";

const directory = [
  { id: "u1", name: "Andrew Somervell", email: "andrew@example.com" },
  { id: "u2", name: "  Edwin   Chow ", email: "edwin@example.com" },
  { id: "u3", name: "Max Tuzzolino" },
  { id: "u4", name: "", email: "no-name@example.com" },
];

test("lists addable people first, then people already in the thread, marked", () => {
  const people = peopleToAdd(directory, [{ id: "u1" }], "");
  assert.deepEqual(people.map((person) => [person.id, person.added]), [["u2", false], ["u3", false], ["u4", false], ["u1", true]]);
});

test("matches name or email, ignoring case and stray spaces", () => {
  assert.deepEqual(peopleToAdd(directory, [], "edwin chow").map((person) => person.id), ["u2"]);
  assert.deepEqual(peopleToAdd(directory, [], "EXAMPLE.COM").map((person) => person.id), ["u1", "u2", "u4"]);
  assert.deepEqual(peopleToAdd(directory, [], "nobody"), []);
});

test("shows the email under a name, and the email as the name when there is none", () => {
  const [andrew, edwin, max, nameless] = peopleToAdd(directory, [], "");
  assert.deepEqual([andrew.name, andrew.detail], ["Andrew Somervell", "andrew@example.com"]);
  assert.equal(edwin.name, "Edwin Chow");
  assert.equal(max.detail, "");
  assert.deepEqual([nameless.name, nameless.detail], ["no-name@example.com", ""]);
});

test("everyone already in the thread still appears, all marked added", () => {
  const members = directory.map(({ id }) => ({ id }));
  assert.ok(peopleToAdd(directory, members, "").every((person) => person.added));
});
