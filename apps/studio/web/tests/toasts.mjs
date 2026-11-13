/** The sonner toast (`li[data-sonner-toast]`, with its `data-type`) whose text contains `text`. */
export const toastWith = (page, text) => page.locator('li[data-sonner-toast]').filter({ hasText: text });
