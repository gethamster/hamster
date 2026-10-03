const discoveryKinds = new Set(['brief', 'criteria', 'plan']);
const deliveryKinds = new Set(['implementation', 'evidence']);

/** Resolve legacy workflow milestones to their persisted artifact versions. */
export function artifactTimeline(messages, artifacts) {
  return messages.reduce((state, message) => {
    const native = !message.sourceId && message.author === 'System · demo';
    const brief = native && message.text.startsWith('Brief agreed.');
    const prototype = native && message.text.startsWith('Prototype ready.');
    const feedback = native && message.text.startsWith('Feedback saved for the next version.');
    const revision = prototype ? 1 : feedback ? state.revision + 1 : state.revision;
    const files = artifacts.filter(file =>
      !state.used.includes(file.id) && (
        (brief && discoveryKinds.has(file.kind)) ||
        ((prototype || feedback) && deliveryKinds.has(file.kind) && file.revision === revision)
      )
    );
    return {
      revision,
      used: [...state.used, ...files.map(file => file.id)],
      rows: [...state.rows, files],
    };
  }, { revision: 0, used: [], rows: [] }).rows;
}
