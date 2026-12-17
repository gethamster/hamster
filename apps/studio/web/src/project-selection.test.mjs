import test from "node:test";
import assert from "node:assert/strict";
import { availableProject, projectOrganization, projectSelectionKey, settingsLinkPage, settingsOrganization } from "./project-selection.mjs";
import { knowledgeHash, knowledgeRoute } from "./knowledge.mjs";

test("project selection is isolated by user and organization", () => {
  assert.notEqual(projectSelectionKey("alice", "one"), projectSelectionKey("bob", "one"));
  assert.notEqual(projectSelectionKey("alice", "one"), projectSelectionKey("alice", "two"));
});
test("selection retains available projects and drops removed ones", () => {
  const projects = [{ id: "one" }, { id: "two" }];
  assert.equal(availableProject("two", projects), "two");
  assert.equal(availableProject("removed", projects), "one");
  assert.equal(availableProject("one", []), "");
});
test("a link naming a project selects that project's organization", () => {
  const projects = [{ id: "one", orgId: "first" }, { id: "two", orgId: "second" }];
  assert.equal(projectOrganization(projects, "two"), "second");
  assert.equal(projectOrganization(projects, "removed"), undefined);
  assert.equal(projectOrganization(projects, null), undefined);
});
test("a Knowledge link selects the organization of the project it names", () => {
  const projects = [{ id: "0e6a1c9e-5b8f-4c62-9d55-3a0c0c6f2a11", orgId: "first" }, { id: "1f7b2d0f-6c90-4d73-8e66-4b1d1d7a3b22", orgId: "second" }];
  assert.equal(projectOrganization(projects, knowledgeRoute(`#${knowledgeHash({ project: projects[1].id })}`).project), "second");
});
test("a Settings link naming an organization selects it only for a member", () => {
  const organizations = [{ id: "first" }, { id: "second" }];
  assert.equal(settingsOrganization(organizations, "#settings/usage?organization=second"), "second");
  assert.equal(settingsOrganization(organizations, "#settings/organization-source?control=x&organization=second"), "second");
  assert.equal(settingsOrganization(organizations, "#settings/usage?organization=elsewhere"), undefined);
  assert.equal(settingsOrganization(organizations, "#settings/usage"), undefined);
  assert.equal(settingsOrganization(organizations, "#threads?organization=second"), undefined);
  assert.equal(settingsOrganization(organizations, "#settings-other?organization=second"), undefined);
});
test("a Settings link naming an organization the session does not belong to opens Appearance", () => {
  const organizations = [{ id: "first" }];
  assert.equal(settingsLinkPage(organizations, "#settings/usage?organization=elsewhere", "usage"), "appearance");
  assert.equal(settingsLinkPage(organizations, "#settings/usage?organization=first", "usage"), "usage");
  assert.equal(settingsLinkPage(organizations, "#settings/usage", "usage"), "usage");
  assert.equal(settingsLinkPage(organizations, "#settings", ""), "");
});
