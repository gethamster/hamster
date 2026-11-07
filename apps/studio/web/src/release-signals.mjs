export function releaseSignalsFor(thread) {
  return thread.records.signals === undefined ? [] : thread.records.signals;
}
export function addReleaseSignal(thread, text) {
  const release = thread.records.releases.find(item => item.revision === thread.revision);
  const verified = thread.lifecycle?.release.status === 'verified';
  const version = verified && thread.lifecycle.versions.find(item => item.id === thread.lifecycle.release.versionId);
  if (!verified && (thread.phase !== 'released' || !release)) throw new Error('Release this version before recording an observation.');
  if (typeof text !== 'string' || !text.trim() || text.length > 4000) throw new Error('Enter an observation of up to 4,000 characters.');
  const signals = releaseSignalsFor(thread);
  if (signals.length >= 200) throw new Error('This thread has reached its observation limit.');
  const signal = {id: crypto.randomUUID(), text: text.trim(), releaseId: version ? `lifecycle:${version.id}` : release.id, revision: version ? version.number : release.revision, ...(version ? {versionId: version.id} : {}), at: new Date().toISOString()};
  return {...thread, records: {...thread.records, signals: [...signals, signal]}};
}
