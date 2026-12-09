// @ts-check

/**
 * Shared TanStack Query key factories, strictly scoped by `[orgId, projectId, userId]`
 * so organization, project, or account switches never flash another scope's cached data.
 *
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @returns {readonly [string, string, string]}
 */
export function queryScope(orgId, projectId, userId) {
  return [orgId || "", projectId || "", userId || ""];
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 */
export function releasesChangesKey(orgId, projectId, userId) {
  return /** @type {const} */ (["releases", "changes", ...queryScope(orgId, projectId, userId)]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} changeId
 */
export function releasesChangeDetailKey(orgId, projectId, userId, changeId) {
  return /** @type {const} */ (["releases", "change", ...queryScope(orgId, projectId, userId), changeId || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 */
export function releasesSourceProviderKey(orgId, projectId, userId) {
  return /** @type {const} */ (["releases", "source", ...queryScope(orgId, projectId, userId)]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} repositoryId
 */
export function releasesBuildsKey(orgId, projectId, userId, repositoryId) {
  return /** @type {const} */ (["releases", "builds", ...queryScope(orgId, projectId, userId), repositoryId || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} repositoryId
 * @param {string | null | undefined} buildId
 */
export function releasesBuildDetailKey(orgId, projectId, userId, repositoryId, buildId) {
  return /** @type {const} */ (["releases", "build", ...queryScope(orgId, projectId, userId), repositoryId || "", buildId || ""]);
}

/**
 * @param {string | null | undefined} userId
 */
export function systemReleasesKey(userId) {
  return /** @type {const} */ (["system", "releases", userId || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} url
 */
export function signalsQueryKey(orgId, projectId, userId, url) {
  return /** @type {const} */ (["signals", ...queryScope(orgId, projectId, userId), url || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string} section
 * @param {...(string | undefined)} rest
 */
export function settingsQueryKey(orgId, projectId, userId, section, ...rest) {
  return /** @type {const} */ (["settings", ...queryScope(orgId, projectId, userId), section, ...rest]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} threadId
 */
export function threadDetailKey(orgId, projectId, userId, threadId) {
  return /** @type {const} */ (["threads", "detail", ...queryScope(orgId, projectId, userId), threadId || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 */
export function chiefConversationsKey(orgId, projectId, userId) {
  return /** @type {const} */ (["chief", "conversations", ...queryScope(orgId, projectId, userId)]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} conversationId
 */
export function chiefConversationSnapshotKey(orgId, projectId, userId, conversationId) {
  return /** @type {const} */ (["chief", "conversation", ...queryScope(orgId, projectId, userId), conversationId || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} conversationId
 */
export function chiefEndedQuestionsKey(orgId, projectId, userId, conversationId) {
  return /** @type {const} */ (["chief", "ended-questions", ...queryScope(orgId, projectId, userId), conversationId || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} query
 */
export function knowledgeSearchKey(orgId, projectId, userId, query) {
  return /** @type {const} */ (["knowledge", "search", ...queryScope(orgId, projectId, userId), query || ""]);
}

/**
 * @param {string | null | undefined} orgId
 * @param {string | null | undefined} projectId
 * @param {string | null | undefined} userId
 * @param {string | null | undefined} conversationId
 */
export function intelligencePresentationKey(orgId, projectId, userId, conversationId) {
  return /** @type {const} */ (["intelligence", "presentation", ...queryScope(orgId, projectId, userId), conversationId || ""]);
}
