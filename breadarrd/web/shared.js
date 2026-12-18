/* Shared helpers for the admin console and the request portal: one
   copy spliced into both pages at serve time (see
   api/routes/web.rs). The pages keep their own api() wrappers because
   their auth transports differ (bearer token vs session cookie). */

const PALETTES = {
  bread: { label: 'bread', accent: '#eab672' },
  tokyo: { label: 'tokyo', accent: '#7aa2f7' },
  teal: { label: 'bos-teal', accent: '#2fa3a8' },
  sage: { label: 'sage', accent: '#8ec07c' }
};
let currentPalette = localStorage.getItem('breadarr_palette') || 'bread';
/* Pages that re-render on palette change (the portal) flip this once
   booted; applyPalette stays side effect free before that. */
let breadarrUiReady = false;

function hexLuminance(hex) {
  const h = hex.replace('#', '');
  const lin = (i) => {
    const c = parseInt(h.slice(i, i + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * lin(0) + 0.7152 * lin(2) + 0.0722 * lin(4);
}

function applyPalette(key) {
  const p = PALETTES[key] || PALETTES.bread;
  currentPalette = key in PALETTES ? key : 'bread';
  localStorage.setItem('breadarr_palette', currentPalette);
  const onAcc = hexLuminance(p.accent) > 0.179 ? '#11111b' : '#f5f5f5';
  document.documentElement.style.setProperty('--accent', p.accent);
  document.documentElement.style.setProperty('--on-accent', onAcc);
  /* Static swatches (admin sidebar) toggle in place; rendered
     swatches (portal) pick the active class up on the next render. */
  document.querySelectorAll('.theme-swatch').forEach(b => {
    b.classList.toggle('active', b.dataset.palette === currentPalette);
    b.setAttribute('aria-pressed', String(b.dataset.palette === currentPalette));
  });
  const label = document.getElementById('theme-name-label');
  if (label) label.textContent = p.label;
  if (breadarrUiReady && typeof render === 'function') render();
}

function escHtml(s) {
  return String(s == null ? '' : s)
    .replace(/&/g, '&amp;').replace(/</g, '&lt;')
    .replace(/>/g, '&gt;').replace(/"/g, '&quot;');
}

function fmtBytes(n) {
  if (n == null || !isFinite(n)) return '?';
  if (n >= 1099511627776) return (n / 1099511627776).toFixed(2) + ' TB';
  if (n >= 1073741824) return (n / 1073741824).toFixed(2) + ' GB';
  if (n >= 1048576) return (n / 1048576).toFixed(1) + ' MB';
  if (n >= 1024) return (n / 1024).toFixed(0) + ' KB';
  return n + ' B';
}
function fmtSpeed(bps) {
  if (!bps) return '0 B/s';
  if (bps >= 1048576) return (bps / 1048576).toFixed(1) + ' MB/s';
  if (bps >= 1024) return (bps / 1024).toFixed(0) + ' KB/s';
  return bps + ' B/s';
}
function fmtEta(secs) {
  if (secs == null) return '?';
  if (secs >= 3600) return Math.floor(secs / 3600) + 'h ' + Math.floor((secs % 3600) / 60) + 'm';
  if (secs >= 60) return Math.floor(secs / 60) + 'm ' + String(secs % 60).padStart(2, '0') + 's';
  return secs + 's';
}
function fmtDate(s) {
  if (!s) return '';
  // Rust timestamps carry nanoseconds: drop the fraction for display.
  return String(s).replace('T', ' ').replace(/\.\d+/, '').replace('Z', ' UTC');
}
