import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { HtmlFrame } from '../src/components/HtmlFrame';
import '../src/index.css';

// ?frames=hostile,chart&gap=1 renders an HtmlFrame per name, each opening /media-test/<name>
// (the browser test serves Studio's shell for it); `gap` puts a tall spacer before the last.
const params = new URLSearchParams(location.search);
const names = (params.get('frames') ?? '').split(',').filter(Boolean);
const gap = params.get('gap') === '1';
if (params.get('theme') === 'dark') {
  document.documentElement.classList.add('dark');
  document.documentElement.style.colorScheme = 'dark';
}

createRoot(document.getElementById('root')!).render(<StrictMode>
  <main className="grid gap-6 p-4">
    {names.map((name, index) => <section key={name} data-case={name} className="grid gap-2">
      {gap && index === names.length - 1 && <div data-spacer className="h-[300vh]" />}
      <HtmlFrame src={`/media-test/${name}`} title={name} />
    </section>)}
  </main>
</StrictMode>);
