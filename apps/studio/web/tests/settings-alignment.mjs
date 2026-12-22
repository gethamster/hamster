import assert from 'node:assert/strict';

export async function checkSettingsAlignment(page, sectionName) {
  const section = page.getByRole('region', { name: sectionName, exact: true });
  await section.locator('.card-surface').first().waitFor();
  const original = page.viewportSize();
  for (const width of [1280, 390]) {
    await page.setViewportSize({ ...original, width });
    const edges = await section.evaluate(element => {
      // Measure the text itself so padding inside a full-width heading or note is visible.
      const textLeft = node => {
        const range = document.createRange();
        range.selectNodeContents(node);
        return range.getClientRects()[0].left;
      };
      return {
        title: textLeft(element.closest('[data-slot="settings-page"]').querySelector('.panel-content-heading h2')),
        heading: textLeft(element.querySelector('[data-slot="settings-section-heading"] h3')),
        note: textLeft(element.querySelector('[data-slot="settings-note"]')),
        card: element.querySelector('.card-surface').getBoundingClientRect().left,
      };
    });
    assert.ok(Object.values(edges).every(x => Math.abs(x - edges.title) <= 1),
      `${sectionName} should share the title’s left edge at ${width}px: ${JSON.stringify(edges)}`);
  }
  await page.setViewportSize(original);
}
