export function artifactVersions(artifact) {
  return [...(artifact.versions || []), { ...artifact, version: artifact.version || 1 }];
}
