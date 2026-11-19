const SPACING = [4, 8, 12, 16, 24, 32, 48, 64];
const SURFACES = [
  { name: "Shell", token: "--brand-shell" },
  { name: "Panel", token: "--brand-panel" },
  { name: "Raised", token: "--brand-raised" },
  { name: "Hairline", token: "--brand-hairline" },
  { name: "Ink", token: "--brand-ink" },
  { name: "Muted", token: "--brand-muted" },
];

/** The brand guide's type and surface tokens, used by this same workspace. */
export function JourneyBrand() {
  return <div className="journey-brand">
    <header className="journey-brand-heading"><h2>Hamster</h2><a href="https://brand.tryhamster.com" target="_blank" rel="noreferrer">Brand guidelines ↗</a></header>
    <section className="journey-brand-section" aria-labelledby="brand-type">
      <h3 id="brand-type">Typography</h3>
      <div className="journey-type-specimens">
        <div className="journey-type-display"><p className="journey-token-label">Agrandir · 500 · 80% width</p><p>Make room<br />for the work.</p><span>Display 36–56 / 1.2 · Headline 24–36 / 1.2</span></div>
        <div className="journey-type-ui"><p className="journey-token-label">System UI</p><h4>Bring the team along</h4><p>Conversations, decisions, and the next step. Familiar type gives the work room to speak.</p><span>Title 18 / 1.4 · Body 16 / 1.75 · Label 14 / 1.25</span></div>
      </div>
    </section>
    <section className="journey-brand-section" aria-labelledby="brand-spacing">
      <h3 id="brand-spacing">Spacing</h3>
      <div className="journey-spacing-scale">{SPACING.map(size => <div key={size}><div className="journey-spacing-measure"><span style={{ width: size, height: size }} /></div><span>{size}</span></div>)}</div>
      <dl className="journey-spacing-roles"><div><dt>Message inset</dt><dd>16px</dd></div><div><dt>Conversation gap</dt><dd>24px</dd></div><div><dt>Artboard inset</dt><dd>48px</dd></div><div><dt>Artboard gap</dt><dd>64px</dd></div></dl>
    </section>
    <section className="journey-brand-section" aria-labelledby="brand-surfaces">
      <h3 id="brand-surfaces">Surfaces</h3>
      <div className="journey-brand-swatches">{SURFACES.map(surface => <div key={surface.token}><div style={{ background: `var(${surface.token})` }} /><span>{surface.name}</span><code>{surface.token}</code></div>)}</div>
      <div className="journey-brand-depth"><div>Shell<div>Panel<div>Raised surface</div></div></div><p>1px hairline · 0.65rem radius</p></div>
    </section>
  </div>;
}
