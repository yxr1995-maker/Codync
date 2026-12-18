/** Zero-intrusion base stylesheet served at `codync-plugin://<id>/_codync/base.css`. */
export function generatePluginBaseCss(): string {
  return `/* Codync plugin base — consume --codync-* / legacy tokens; no remote fonts. */
:root {
  color-scheme: light dark;
  font-family: var(--codync-font-sans, var(--font, system-ui, sans-serif));
  color: var(--codync-color-text, var(--text, #111));
  background: var(--codync-color-bg, var(--background, #fff));
}
html, body {
  margin: 0;
  min-height: 100%;
  background: var(--codync-color-bg, var(--background, transparent));
}
* { box-sizing: border-box; }
body {
  font-size: var(--text-body, 14px);
  line-height: 1.45;
}
button, input, select, textarea {
  font: inherit;
  color: inherit;
}
button {
  appearance: none;
  border: 1px solid var(--codync-color-border, var(--border, #ccc));
  background: var(--codync-color-surface, var(--surface, #f6f6f6));
  border-radius: var(--codync-radius-m, var(--radius-m, 8px));
  padding: 0.4rem 0.75rem;
  cursor: pointer;
}
button:focus-visible, a:focus-visible, input:focus-visible, select:focus-visible, textarea:focus-visible {
  outline: 2px solid var(--codync-color-accent, var(--accent, #0a7));
  outline-offset: 2px;
}
a { color: var(--codync-color-accent, var(--accent, #0a7)); }
.codync-surface, .surface {
  background: var(--codync-color-surface, var(--surface, #f6f6f6));
  border: 1px solid var(--codync-color-border, var(--border, #ddd));
  border-radius: var(--codync-radius-l, var(--radius-l, 12px));
}
.codync-card, .card {
  background: var(--codync-color-panel, var(--panel, #fff));
  border: 1px solid var(--codync-color-border, var(--border, #ddd));
  border-radius: var(--codync-radius-l, var(--radius-l, 12px));
  padding: 12px;
}
.codync-muted, .muted { color: var(--codync-color-text-secondary, var(--secondary, #666)); }
::-webkit-scrollbar { width: 10px; height: 10px; }
::-webkit-scrollbar-thumb {
  background: color-mix(in srgb, var(--codync-color-text, var(--text, #111)) 25%, transparent);
  border-radius: 999px;
}
`
}
