// Taskbar Jump List bridge (see jumplist.rs).
// - Reports the first chats of the chat list (name + round 32x32 avatar) to
//   LiteChat, which turns them into Jump List entries.
// - Runs the Jump List actions: open a chat, "New chat" and "New call".
// WhatsApp Web class names are obfuscated, so only stable hooks are used:
// data-testid, ARIA roles/state and the icon names in <svg><title>.
(() => {
  if (window.__litechatJump) return;
  const MAX_CHATS = 5;
  const ICON = 32;

  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const post = (m) => window.ipc && window.ipc.postMessage(m);
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
  const unhex = (s) => dec.decode(new Uint8Array((s.match(/../g) || []).map((h) => parseInt(h, 16))));
  // Chat titles may carry bidi control marks.
  const clean = (s) => (s || '').replace(/[‎‏‪-‮⁦-⁩]/g, '').trim();

  const iconName = (el) => el.querySelector('svg title')?.textContent || '';
  const visible = (el) => !!(el && el.offsetParent);
  const findButton = (test) =>
    [...document.querySelectorAll('button, [role="button"]')].find((b) => visible(b) && test(iconName(b)));
  const navButton = (test) =>
    [...document.querySelectorAll('button[data-navbar-item]')].find((b) => test(iconName(b)));
  const searchBox = () => document.querySelector('#side input[role="textbox"]');
  const rowTitle = (row) =>
    clean(row.querySelector('[data-testid="cell-frame-title"] span[title]')?.getAttribute('title'));

  async function waitFor(fn, ms) {
    const end = Date.now() + ms;
    for (;;) {
      const v = fn();
      if (v || Date.now() > end) return v || null;
      await sleep(100);
    }
  }

  // Chat rows react to a real pointer sequence, not to element.click().
  function press(el) {
    const r = el.getBoundingClientRect();
    const o = {
      bubbles: true, cancelable: true, view: window, button: 0, buttons: 1,
      clientX: r.x + r.width / 2, clientY: r.y + r.height / 2,
      pointerId: 1, pointerType: 'mouse', isPrimary: true,
    };
    el.dispatchEvent(new PointerEvent('pointerdown', o));
    el.dispatchEvent(new MouseEvent('mousedown', o));
    el.dispatchEvent(new PointerEvent('pointerup', { ...o, buttons: 0 }));
    el.dispatchEvent(new MouseEvent('mouseup', { ...o, buttons: 0 }));
    el.dispatchEvent(new MouseEvent('click', { ...o, buttons: 0 }));
  }

  // The search box is a React-controlled <input>: set it through the native setter.
  function setSearch(text) {
    const box = searchBox();
    if (!box) return;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(box, text);
    box.dispatchEvent(new Event('input', { bubbles: true }));
  }

  async function showChats() {
    const nav = navButton((n) => /chat/.test(n));
    if (nav && nav.getAttribute('data-navbar-item-selected') !== 'true') nav.click();
    return waitFor(() => document.querySelector('#pane-side'), 3000);
  }

  const findRow = (name) => [...document.querySelectorAll('#side [role="row"]')].find((r) => rowTitle(r) === name);

  async function openChat(name) {
    if (!name || !(await showChats())) return;
    let row = !searchBox()?.value && findRow(name);
    let searched = false;
    if (!row) {
      // Not on screen (the list is virtualized): look it up with the search box.
      setSearch(name);
      searched = true;
      row = await waitFor(() => findRow(name), 4000);
    }
    if (row) press(row.querySelector('[data-testid="cell-frame-container"]') || row);
    if (searched) {
      await sleep(300);
      setSearch('');
    }
  }

  async function newChat() {
    if (!(await showChats())) return;
    findButton((n) => n === 'ic-add')?.click();
  }

  async function newCall() {
    const nav = navButton((n) => /^ic-call/.test(n));
    if (!nav) return;
    if (nav.getAttribute('data-navbar-item-selected') !== 'true') nav.click();
    (await waitFor(() => findButton((n) => /^ic-add-call/.test(n)), 3000))?.click();
  }

  // --- Chat list -> Jump List ------------------------------------------------

  const avatars = new Map(); // avatar URL (or "#name") -> RGBA hex

  function firstLetter(name) {
    const seg = window.Intl && Intl.Segmenter ? [...new Intl.Segmenter().segment(name)][0]?.segment : [...name][0];
    return (seg || '?').toUpperCase();
  }

  // 32x32 round avatar as RGBA hex: the profile photo, or an initial on a colored circle.
  async function avatar(src, name) {
    const key = src || '#' + name;
    if (avatars.has(key)) return avatars.get(key);
    const c = new OffscreenCanvas(ICON, ICON);
    const g = c.getContext('2d');
    let photo = false;
    if (src) {
      try {
        const res = await fetch(src, { mode: 'cors', credentials: 'omit' });
        if (res.ok) {
          const bmp = await createImageBitmap(await res.blob());
          g.drawImage(bmp, 0, 0, ICON, ICON);
          bmp.close();
          photo = true;
        }
      } catch {}
    }
    if (!photo) {
      let h = 0;
      for (const ch of name) h = (h * 31 + ch.codePointAt(0)) >>> 0;
      g.fillStyle = `hsl(${h % 360} 40% 42%)`;
      g.fillRect(0, 0, ICON, ICON);
      g.fillStyle = '#fff';
      g.font = `600 ${ICON / 2}px "Segoe UI", sans-serif`;
      g.textAlign = 'center';
      g.textBaseline = 'middle';
      g.fillText(firstLetter(name), ICON / 2, ICON / 2 + 1);
    }
    // Round mask (anti-aliased).
    g.globalCompositeOperation = 'destination-in';
    g.beginPath();
    g.arc(ICON / 2, ICON / 2, ICON / 2, 0, Math.PI * 2);
    g.fill();
    const px = hex(g.getImageData(0, 0, ICON, ICON).data);
    if (photo || !src) {
      if (avatars.size > 64) avatars.clear();
      avatars.set(key, px);
    }
    return px;
  }

  let lastSig = '';
  let busy = false;

  async function scan() {
    // Only the plain chat list reflects the real order (no filter, no search).
    if (busy || !document.querySelector('#all-filter[aria-pressed="true"]') || searchBox()?.value) return;
    const grid = document.querySelector('#pane-side [role="grid"]');
    if (!grid) return;
    const total = Number(grid.getAttribute('aria-rowcount')) || 0;
    const rows = new Map();
    for (const r of grid.querySelectorAll('[role="row"]')) {
      const m = /^list-item-(\d+)$/.exec(r.getAttribute('data-testid') || '');
      if (m) rows.set(Number(m[1]), r);
    }
    const chats = [];
    for (let i = 0; i < total && chats.length < MAX_CHATS; i++) {
      const r = rows.get(i);
      if (!r) return; // list scrolled: keep the current Jump List
      const name = rowTitle(r);
      if (name) chats.push({ name, src: r.querySelector('img')?.src || '' });
    }
    const sig = chats.map((c) => c.name + '\u0001' + c.src).join('\u0002');
    if (sig === lastSig) return;
    busy = true;
    try {
      const lines = [];
      for (const c of chats) lines.push(hex(enc.encode(c.name)) + '\t' + (await avatar(c.src, c.name)));
      lastSig = sig;
      post('jumplist\n' + lines.join('\n'));
    } finally {
      busy = false;
    }
  }

  let ready = false;
  setInterval(() => {
    if (!document.querySelector('#pane-side')) return;
    if (!ready) {
      ready = true;
      post('jump-ready');
    }
    scan().catch(() => {});
  }, 2000);

  window.__litechatJump = {
    run(kind, arg) {
      const job =
        kind === 'chat' ? openChat(unhex(arg)) :
        kind === 'newchat' ? newChat() :
        kind === 'newcall' ? newCall() : null;
      job?.catch(() => {});
    },
  };
})();
