import test from 'node:test';
import assert from 'node:assert/strict';
import { mediaCards, messageMediaCard, referencedMedia, screenshotsOutsideMedia, videoPreviewSrc, walkthroughCard } from './media-card.mjs';

const at = (m, s = 0) => `2026-01-01T00:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}Z`;
const max = 'u-max';
const ana = 'u-ana';
const item = (id, minute, extra = {}) => ({ id, kind: 'image', caption: `Shot ${id}`, source: 'upload', byId: max, by: 'Max', at: at(minute), ...extra });
const names = ({ card }) => card.rows.map(row => row.map(tile => tile.name));

test('image tiles keep the uploaded proportions when both dimensions are known', () => {
  const [placed] = mediaCards([], [item('wide', 1, { width: 1440, height: 900 }), item('legacy', 1, { width: 640 })]);
  const [wide, legacy] = placed.card.rows.flat();
  assert.deepEqual([wide.width, wide.height], [1440, 900]);
  assert.deepEqual([legacy.width, legacy.height], [undefined, undefined]);
});

test('one person\'s uploads within two minutes share a card placed at the newest', () => {
  const messages = [{ at: at(0) }, { at: at(1, 30) }, { at: at(10) }];
  const placed = mediaCards(messages, [item('a', 1), item('b', 2), item('c', 3, { at: at(3, 1) })]);
  assert.equal(placed.length, 2);
  assert.deepEqual(names(placed[0]), [['Shot a'], ['Shot b']]);
  assert.equal(placed[0].index, 2);
  assert.equal(placed[0].card.by, 'Max');
  assert.equal(placed[0].card.label, null);
  assert.deepEqual(names(placed[1]), [['Shot c']]);
});

test('a timeline line between two uploads splits the card, so each sits at its own time', () => {
  const placed = mediaCards([{ at: at(0) }], [item('a', 1), item('b', 2)], new Set(), [at(1, 30), null]);
  assert.deepEqual(placed.map(names), [[['Shot a']], [['Shot b']]]);
  assert.deepEqual(placed.map(entry => entry.at), [at(1), at(2)]);
  // A line before both, or at the first upload's own time, keeps them together.
  assert.equal(mediaCards([{ at: at(0) }], [item('a', 1), item('b', 2)], new Set(), [at(0, 30), at(1)]).length, 1);
});

test('another person\'s upload starts its own card', () => {
  const placed = mediaCards([], [item('a', 1), item('b', 1, { byId: ana, by: 'Ana', at: at(1, 10) }), item('c', 1, { at: at(1, 20) })]);
  assert.deepEqual(placed.map(p => p.card.by), ['Max', 'Ana', 'Max']);
});

test('a pair key puts Before and After side by side whatever their order', () => {
  const [placed] = mediaCards([], [
    item('x', 1, { side: 'after', pair: 'button' }),
    item('y', 1, { at: at(1, 5) }),
    item('z', 1, { at: at(1, 10), side: 'before', pair: 'button' }),
  ]);
  assert.deepEqual(names(placed), [['Before · Shot z', 'After · Shot x'], ['Shot y']]);
});

test('a repeated pair key keeps each comparison and each unmatched item', () => {
  const shot = (id, side, pair = 'evidence') => item(id, 1, { side, pair });
  const [placed] = mediaCards([], [
    shot('a1', 'after'), shot('a2', 'after'), shot('note'), shot('b1', 'before'),
    shot('b2', 'before'), shot('b3', 'before'), shot('a3', 'after', 'other'),
  ]);
  assert.deepEqual(placed.card.rows.map(row => row.map(tile => tile.key)), [
    ['b1', 'a1'], ['b2', 'a2'], ['note'], ['b3'], ['a3'],
  ]);
});

test('a caption that already says its side is not prefixed with it again', () => {
  const [placed] = mediaCards([], [item('b', 1, { side: 'before', caption: 'Before: the list' }), item('a', 1, { side: 'after', caption: 'the list, folded' })]);
  assert.deepEqual(names(placed), [['Before: the list', 'After · the list, folded']]);
});

test('a walkthrough generation is one card labelled Walkthrough, in index order', () => {
  const placed = mediaCards([], [
    item('w2', 5, { source: 'walkthrough', generation: 3, index: 1, side: 'after' }),
    item('w1', 5, { source: 'walkthrough', generation: 3, index: 0, side: 'before' }),
    item('u', 5, { at: at(5, 30) }),
  ]);
  assert.equal(placed[0].card.label, 'Walkthrough');
  assert.deepEqual(names(placed[0]), [['Before · Shot w1', 'After · Shot w2']]);
  assert.equal(placed[1].card.label, null);
});

test('video plays from the original and shows its poster only when it has one; URLs come from ids', () => {
  const [placed] = mediaCards([], [
    item('v', 1, { kind: 'video', posterId: 'p' }),
    item('n', 1, { kind: 'video' }),
    item('bad', 1, { kind: 'audio' }),
    item('', 1),
    item('blank', 1, { caption: '  ' }),
  ]);
  assert.deepEqual(placed.card.rows, [
    [{ key: 'v', kind: 'video', name: 'Shot v', src: '/api/v1/media/v', poster: '/api/v1/media/v/preview' }],
    [{ key: 'n', kind: 'video', name: 'Shot n', src: '/api/v1/media/n' }],
  ]);
});

test('items a message refers to show under that message, not on their own card', () => {
  const messages = [{ id: 'm1', at: at(1), mediaIds: ['b', 'gone'] }];
  const media = [item('a', 1), item('b', 1)];
  const shown = referencedMedia(messages);
  assert.deepEqual(mediaCards(messages, media, shown).map(names), [[['Shot a']]]);
  assert.deepEqual(messageMediaCard(messages[0], media).rows.map(row => row.map(t => t.key)), [['b']]);
  assert.equal(messageMediaCard({ id: 'm2', mediaIds: ['gone'] }, media), null);
  assert.equal(messageMediaCard({ id: 'm3' }, media), null);
});

test('an older walkthrough record draws as the same card', () => {
  const card = walkthroughCard({ key: '2', rows: [[{ index: 0, name: 'A', src: '/s/a' }]] });
  assert.deepEqual(card, { key: 'screenshots:2', label: 'Walkthrough', by: null, count: 1, rows: [[{ key: '0', kind: 'image', name: 'A', src: '/s/a' }]] });
});

test('a walkthrough screenshot that is a media item shows once, from media; one not moved yet shows from screenshots', () => {
  const shot = (id, index) => ({ id, index, caption: `Shot ${id}`, generation: 1, at: at(index) });
  const screenshots = [shot('w0', 0), shot('w1', 1), shot('old', 2)];
  const media = [item('w0', 0, { source: 'walkthrough', generation: 1, index: 0 }), item('w1', 1, { source: 'walkthrough', generation: 1, index: 1 })];
  assert.deepEqual(screenshotsOutsideMedia(screenshots, media).map(shot => shot.id), ['old']);
  assert.deepEqual(screenshotsOutsideMedia(screenshots, undefined).map(shot => shot.id), ['w0', 'w1', 'old'], 'no media read: all of them');
  assert.deepEqual(screenshotsOutsideMedia(undefined, media), []);
  const cards = mediaCards([{ at: at(0) }], media);
  assert.equal(cards.length, 1);
  assert.equal(cards[0].card.label, 'Walkthrough');
  assert.deepEqual(names(cards[0]).flat(), ['Shot w0', 'Shot w1']);
});

test('an HTML page opens Studio\'s shell from its id, with its picture only when it has one', () => {
  const [placed] = mediaCards([], [
    item('h', 1, { kind: 'html', posterId: 'p' }),
    item('g', 1, { kind: 'html' }),
  ]);
  assert.deepEqual(placed.card.rows, [
    [{ key: 'h', kind: 'html', name: 'Shot h', src: '/api/v1/media/h', poster: '/api/v1/media/h/preview' }],
    [{ key: 'g', kind: 'html', name: 'Shot g', src: '/api/v1/media/g' }],
  ]);
});

test('videoPreviewSrc appends #t=0.001 only when no poster or fragment is present', () => {
  assert.equal(videoPreviewSrc('/api/v1/media/v1', undefined), '/api/v1/media/v1#t=0.001');
  assert.equal(videoPreviewSrc('/api/v1/media/v1', null), '/api/v1/media/v1#t=0.001');
  assert.equal(videoPreviewSrc('/api/v1/media/v1', ''), '/api/v1/media/v1#t=0.001');
  assert.equal(videoPreviewSrc('https://foundry.tryhamster.dev/m/v1/original/1/sig', ''), 'https://foundry.tryhamster.dev/m/v1/original/1/sig#t=0.001');
  assert.equal(videoPreviewSrc('/api/v1/media/v1', '/api/v1/media/v1/preview'), '/api/v1/media/v1');
  assert.equal(videoPreviewSrc('/api/v1/media/v1#t=5', undefined), '/api/v1/media/v1#t=5');
  assert.equal(videoPreviewSrc('data:video/mp4;base64,AAAA', undefined), 'data:video/mp4;base64,AAAA');
  assert.equal(videoPreviewSrc('', undefined), '');
});
