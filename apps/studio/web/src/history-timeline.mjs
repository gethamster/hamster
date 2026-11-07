import { displayTitle } from "./display-title.mjs";
import { memberName } from "./member-name.mjs";
const deliveryKinds = new Set(['implementation', 'evidence']);
function createdBy(event, file) {
  if (event.at !== file.at || event.revision !== file.revision) return false;
  return deliveryKinds.has(file.kind) && (
    event.title === `Prototype v${file.revision} ready` ||
    event.title === `Feedback recorded · prototype v${file.revision}`
  );
}
/**
 * Keep each artifact with its creation event; older snapshots may lack that event.
 * @param {any[]} events
 * @param {any[]} artifacts
 * @param {any[]} [customArtifacts]
 * @param {{ approvals?: unknown[], signoffs?: unknown[], members?: { id: string, name: string }[], lifecycleEvents?: unknown[] }} [related]
 */
export function historyTimeline(events, artifacts, customArtifacts = [], { approvals = [], signoffs = [], members = [], lifecycleEvents = [] } = {}) {
  const effective = new Map([...artifacts, ...customArtifacts].map(file => [file.id, file]));
  artifacts = artifacts.filter(file => !customArtifacts.some(custom => custom.id === file.id));
  const artifactReviewRows = [...effective.values()].flatMap(file => [...(file.versions || []), file].flatMap(version => {
    const reviews = version.reviewEvents || (version.reviews || (version.approvedAt ? [{reviewerId: version.approverId, status: "approved", approvedAt: version.approvedAt}] : []))
      .filter(review => ["approved", "changes_requested", "cancelled"].includes(review.status));
    const verbs = {approved: "approved", changes_requested: "requested changes to", cancelled: "cancelled review of", withdrawn: "withdrew review of", requested: "was asked to review"};
    return reviews.map(review => ({
      id: `artifact-review:${file.id}:${version.version || 1}:${review.id || `${review.reviewerId}:${review.status}`}`,
      title: `${memberName(members, review.reviewerId)} ${verbs[review.status]} ${displayTitle({ title: version.title, path: file.path })} v${version.version || 1}`,
      at: review.id ? review.at : review.decidedAt || review.approvedAt || review.cancelledAt,
      comment: review.comment || "",
      files: [{...version, id: file.id}],
    })).filter(row => Number.isFinite(Date.parse(row.at)));
  }));
  const assigned = artifacts.map(file => ({file, eventIndex: events.findIndex(event => createdBy(event, file))}));
  const rows = events.map((event, index) => ({
    ...event,
    id: `event:${index}`,
    files: assigned.filter(item => item.eventIndex === index).map(item => item.file),
  }));
  const linked = new Set(rows.flatMap(row => row.files.map(file => file.id)));
  const unlinked = [...artifacts.filter(file => !linked.has(file.id)), ...customArtifacts];
  const recorded = approvals.filter(approval => approval.status === 'approved').flatMap(approval =>
    approval.signoffs || [{ actor: approval.approvedBy, revision: approval.revision, at: approval.approvedAt }]);
  const uniqueSignoffs = [...new Map([...recorded, ...signoffs].map(signoff =>
    [`${signoff.revision}:${signoff.actor}:${signoff.at}`, signoff])).values()];
  const approvalRows = uniqueSignoffs.filter(signoff => signoff.actor && Number.isFinite(Date.parse(signoff.at))).map(signoff => ({
    id: `approval:${signoff.revision}:${signoff.actor}:${signoff.at}`,
    title: `${memberName(members, signoff.actor)} approved release v${signoff.revision}`,
    at: signoff.at,
    files: [],
  }));
  const lifecycleRows = [...new Map(lifecycleEvents.map(event => [event.id, event])).values()]
    .filter(event => Number.isFinite(Date.parse(event.at)))
    .map(event => ({id: `lifecycle:${event.id}`, title: event.text, at: event.at, versionId: event.versionId, files: []}));
  return [...rows, ...artifactReviewRows, ...approvalRows, ...lifecycleRows, ...unlinked.map(file => ({
    id: `artifact:${file.id}`,
    title: `${displayTitle(file)} created`,
    at: file.at,
    files: [file],
  }))]
    .map((row, index) => ({ ...row, order: index }))
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at) || b.order - a.order);
}

export function formatHistoryDate(value) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '';
  const day = date.getDate();
  const suffix = day % 100 >= 11 && day % 100 <= 13 ? 'th' : ({1:'st',2:'nd',3:'rd'}[day % 10] || 'th');
  const month = date.toLocaleString('en-GB', { month: 'short' });
  const time = `${date.getHours() % 12 || 12}:${String(date.getMinutes()).padStart(2, '0')}${date.getHours() < 12 ? 'AM' : 'PM'}`;
  return `${day}${suffix} ${month} ${String(date.getFullYear()).slice(-2)}, ${time}`;
}
