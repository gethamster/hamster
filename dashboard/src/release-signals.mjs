export function releaseSignalsFor(thread) {
  return thread.records.signals === undefined ? [] : thread.records.signals;
}
export function validReleaseSignals(thread) {
  const signals = releaseSignalsFor(thread);
  return Array.isArray(signals) && signals.length <= 200 &&
    new Set(signals.map(signal => signal?.id)).size === signals.length &&
    signals.every(signal => signal && typeof signal.id === 'string' && signal.id.length > 0 && signal.id.length <= 200 &&
      typeof signal.text === 'string' && signal.text.trim().length > 0 && signal.text.length <= 4000 &&
      typeof signal.at === 'string' && Number.isFinite(Date.parse(signal.at)) &&
      thread.records.releases.some(release => release.id === signal.releaseId && release.revision === signal.revision));
}
export function addReleaseSignal(thread, text) {
  const release = thread.records.releases.find(item => item.revision === thread.revision);
  if (thread.phase !== 'released' || !release) throw new Error('Release this version before recording an observation.');
  if (typeof text !== 'string' || !text.trim() || text.length > 4000) throw new Error('Enter an observation of up to 4,000 characters.');
  const signals = releaseSignalsFor(thread);
  if (signals.length >= 200) throw new Error('This thread has reached its observation limit.');
  const signal = {id: crypto.randomUUID(), text: text.trim(), releaseId: release.id, revision: release.revision, at: new Date().toISOString()};
  return {...thread, records: {...thread.records, signals: [...signals, signal]}};
}
