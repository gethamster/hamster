export function queryScope(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
): readonly [string, string, string];

export function releasesChangesKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
): readonly ["releases", "changes", string, string, string];

export function releasesChangeDetailKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  changeId: string | null | undefined,
): readonly ["releases", "change", string, string, string, string];

export function releasesSourceProviderKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
): readonly ["releases", "source", string, string, string];

export function releasesBuildsKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  repositoryId: string | null | undefined,
): readonly ["releases", "builds", string, string, string, string];

export function releasesBuildDetailKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  repositoryId: string | null | undefined,
  buildId: string | null | undefined,
): readonly ["releases", "build", string, string, string, string, string];

export function systemReleasesKey(
  userId: string | null | undefined,
): readonly ["system", "releases", string];

export function signalsQueryKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  url: string | null | undefined,
): readonly ["signals", string, string, string, string];

export function settingsQueryKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  section: string,
  ...rest: (string | undefined)[]
): readonly ["settings", string, string, string, string, ...(string | undefined)[]];

export function threadDetailKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  threadId: string | null | undefined,
): readonly ["threads", "detail", string, string, string, string];

export function chiefConversationsKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
): readonly ["chief", "conversations", string, string, string];

export function chiefConversationSnapshotKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  conversationId: string | null | undefined,
): readonly ["chief", "conversation", string, string, string, string];

export function chiefEndedQuestionsKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  conversationId: string | null | undefined,
): readonly ["chief", "ended-questions", string, string, string, string];

export function knowledgeSearchKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  query: string | null | undefined,
): readonly ["knowledge", "search", string, string, string, string];

export function intelligencePresentationKey(
  orgId: string | null | undefined,
  projectId: string | null | undefined,
  userId: string | null | undefined,
  conversationId: string | null | undefined,
): readonly ["intelligence", "presentation", string, string, string, string];
