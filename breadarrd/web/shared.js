/* Shared helpers for the admin console and the request portal: one
   copy spliced into both pages at serve time (see
   api/routes/web.rs). The pages keep their own api() wrappers because
   their auth transports differ (bearer token vs session cookie). */

const PALETTES = {
  bread: { label: 'bread', accent: '#f0a84e' },
  tokyo: { label: 'tokyo', accent: '#7aa2f7' },
  teal: { label: 'bos-teal', accent: '#2fa3a8' },
  sage: { label: 'sage', accent: '#8ec07c' }
};
let currentPalette = localStorage.getItem('breadarr_palette') || 'bread';
/* Pages that re-render on palette change flip this once booted;
   applyPalette stays side effect free before that. */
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
  /* The swatches live only in the admin sidebar footer (ARR-46):
     household portal users no longer pick a palette here. */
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

// The browser loads only known artwork CDNs, with no Referer. Breadarr
// does not proxy arbitrary URLs or store images. The tile remains usable
// offline, and a missing or failed image leaves the same size fallback.
function catalogPoster(url, title, size = 'catalog-poster-full') {
  let artwork = '';
  try {
    const u = new URL(url);
    const pathPrefix = { 'https://image.tmdb.org': '/t/p/', 'https://artworks.thetvdb.com': '/banners/', 'https://thetvdb.com': '/banners/' }[u.origin];
    if (pathPrefix && u.pathname.startsWith(pathPrefix) && !u.username && !u.password) {
      u.search = '';
      u.hash = '';
      artwork = `<img src="${escHtml(u.href)}" alt="" loading="lazy" decoding="async" referrerpolicy="no-referrer" onerror="this.remove()">`;
    }
  } catch (_) { /* No usable artwork. */ }
  const name = String(title || '?');
  const shades = ['#17686a', '#765019', '#584078', '#873d5a', '#394c71'];
  const shade = shades[Array.from(name).reduce((n, c) => (n + c.codePointAt(0)) % shades.length, 0)];
  const label = size === 'catalog-poster-sm' ? Array.from(name)[0] : name;
  return `<div class="catalog-poster ${size}" style="--poster-color:${shade}" aria-hidden="true"><span>${escHtml(label)}</span>${artwork}</div>`;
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

function fmtRelativeDate(s, now = Date.now()) {
  if (!s) return '';
  const raw = String(s).trim();
  let iso = raw.replace(' ', 'T').replace(/\.\d+/, '').replace(/ UTC$/, 'Z');
  // SQLite emits UTC without an offset. Never interpret it as local time.
  if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}$/.test(iso)) iso += 'Z';
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return fmtDate(raw);
  const secs = Math.max(0, Math.floor((now - then) / 1000));
  if (secs < 60) return 'just now';
  for (const [unit, width] of [['day', 86400], ['hour', 3600], ['minute', 60]]) {
    if (secs < width) continue;
    if (secs < 30 * 86400) {
      const count = Math.floor(secs / width);
      return `${count} ${unit}${count === 1 ? '' : 's'} ago`;
    }
    break;
  }
  return new Date(then).toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
}

function readHashRoute(hash = location.hash) {
  const raw = hash.replace(/^#\/?/, '');
  const separator = raw.indexOf('?');
  return {
    path: separator < 0 ? raw : raw.slice(0, separator),
    params: new URLSearchParams(separator < 0 ? '' : raw.slice(separator + 1))
  };
}

function writeHashRoute(path, params, push) {
  const query = params.toString();
  const hash = '#/' + path + (query ? '?' + query : '');
  if (hash !== location.hash) history[push ? 'pushState' : 'replaceState'](null, '', hash);
}

const dialogOpeners = new WeakMap();
const dialogControls = 'button, input, select, textarea, a[href]';

function visibleDialogControls(dialog) {
  return [...dialog.querySelectorAll(dialogControls)].filter(el =>
    !el.disabled && el.tabIndex >= 0 && el.getClientRects().length > 0);
}

function openDialog(dialog, background, initialFocus) {
  if (dialog.classList.contains('open')) return;
  dialogOpeners.set(dialog, document.activeElement);
  dialog.classList.add('open');
  background.inert = true;
  (dialog.querySelector(initialFocus || '[autofocus]') || visibleDialogControls(dialog)[0])?.focus();
}

function closeDialog(dialog, background, fallbackFocus) {
  if (!dialog.classList.contains('open')) return false;
  dialog.classList.remove('open');
  background.inert = false;
  const opener = dialogOpeners.get(dialog);
  dialogOpeners.delete(dialog);
  let target = opener;
  if (!opener?.isConnected || opener.disabled || opener.closest('[hidden]')) {
    target = typeof fallbackFocus === 'function' ? fallbackFocus() : fallbackFocus;
  }
  if (target && !target.disabled && !target.closest('[hidden]')) target.focus();
  return true;
}

function trapDialogTab(event, dialog) {
  if (event.key !== 'Tab' || !dialog) return false;
  const controls = visibleDialogControls(dialog);
  const index = controls.indexOf(document.activeElement);
  if (index < 0 || (event.shiftKey ? index === 0 : index === controls.length - 1)) {
    event.preventDefault();
    (event.shiftKey ? controls.at(-1) : controls[0])?.focus();
  }
  return true;
}
