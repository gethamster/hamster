// Studio's own thread page for the threads the MCP card fixtures hold, so the card's full page can be put beside the
// page it is drawn after. Each card fixture's read becomes the thread detail Studio's page reads (the read is the
// `teamWork` Studio's projection holds; its conversation, sessions, origin and media sit beside it), and the page must
// tell the same people's messages and the same lines the card's model does (`cardTimeline`). Screenshots of each,
// light and dark at 1280 × 800, with `--evidence-dir=<dir>`.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';
import { shapedResult } from '../src/mcp-apps-fixtures.mjs';
import { cardStatus, cardTimeline } from '../src/thread-card-timeline.mjs';
import { mediaFromMeta } from '../src/mcp-apps-cards.mjs';

const fixtures = new URL('../src/mcp-apps/fixtures/', import.meta.url);
const walkthrough = JSON.parse(await readFile(new URL('walkthrough.json', fixtures), 'utf8'));

/** A card fixture as Studio's thread detail: the read as its team work, and what Studio's page reads beside it. */
async function studioThread(name, base) {
  const result = shapedResult(await readFile(new URL(`${name}.shaped.json`, fixtures), 'utf8'), { origin: base, project: 'project', walkthrough });
  const read = result.structuredContent;
  const shell = threadSnapshot({ state: read.state, stage: read.attention?.stage ?? '', progress: read.progress ?? '' });
  const thread = {
    ...shell, title: read.title, messages: [],
    teamWork: { ...read, activity: read.activity ?? shell.teamWork.activity },
    conversation: read.conversation ?? [],
    localSessions: read.involved?.localSessions ?? [],
    origin: read.origin ? { ...read.origin, conversationId: null } : null,
    media: read.media ?? [],
    members: read.involved?.members ?? [],
  };
  const inline = mediaFromMeta(result._meta, new URL(base).origin).images;
  return { thread, read, inline };
}

const fixture = await createActivityFixture();
const errors = [];
let browser;
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2 })).newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  const detail = page.locator('.detail-pane');
  const conversation = detail.getByRole('region', { name: 'Conversation' });

  for (const [state, name] of [['studio-thin', 'thread-working'], ['studio-rich', 'thread-conversation']]) {
    const { thread, read, inline } = await studioThread(name, fixture.base);
    // Studio's media route answers with the picture the card shows inline.
    await page.unroute('**/api/v1/media/**');
    await page.route('**/api/v1/media/**', route => {
      const id = decodeURIComponent(new URL(route.request().url()).pathname.split('/')[4] ?? '');
      const [, type, data] = inline.find(image => image.id === id)?.src.match(/^data:([^;]+);base64,(.*)$/) ?? [];
      return data ? route.fulfill({ contentType: type, body: Buffer.from(data, 'base64') }) : route.fulfill({ status: 404 });
    });
    fixture.setList(null);
    fixture.set(thread);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await detail.getByRole('heading', { name: thread.title }).first().waitFor();
    // Studio's work panel has no place in the card (it is closable in Studio too), so the page shows without it. Once
    // closed it stays closed for the next thread.
    const close = page.getByRole('button', { name: 'Close page', exact: true });
    await close.waitFor({ timeout: 2000 }).then(() => close.click(), () => {});

    const model = cardTimeline(read, inline);
    if (model.messages.length) await conversation.locator('.chat-message').first().waitFor();
    const authors = await conversation.locator('.chat-message-author').evaluateAll(nodes => nodes.map(node => node.textContent.trim()));
    assert.deepEqual(authors, model.messages.map(message => message.author), `${name}: the page and the card tell the same people's messages`);
    const lines = await conversation.locator('.timeline-event-line').evaluateAll(nodes => nodes.map(node => {
      const copy = node.cloneNode(true);
      copy.querySelector('time')?.remove();
      return copy.textContent.replace(/\s+/g, ' ').trim();
    }));
    const told = model.events.map(({ event }) => event.kind === 'question' ? 'The delivery sandbox asked a question' : event.text);
    let from = 0;
    for (const text of told) {
      const at = lines.findIndex((line, index) => index >= from && line.startsWith(text));
      assert.ok(at >= 0, `${name}: the page tells “${text}” where the card does: ${JSON.stringify(lines)}`);
      from = at + 1;
    }
    const strip = await detail.locator('[data-thread-activity="conversation"] [aria-live]').first().textContent().catch(() => '');
    assert.equal(strip.trim(), cardStatus(read).label, `${name}: the page and the card show the same status of the work`);
    await evidenceThemes(page, state, { fullPage: false });
    console.log(`PASS ${name}: ${authors.length} messages and ${told.length} lines, as the card tells them.`);
  }

  assert.deepEqual(errors, []);
  console.log('thread card parity checks passed');
} finally {
  await browser?.close();
  await fixture.close();
}
