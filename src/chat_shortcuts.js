// LiteChat keyboard shortcuts, injected into web.whatsapp.com on load.
//
//   Alt + Down  or  Ctrl + Tab           opens the next chat in the list
//   Alt + Up    or  Ctrl + Shift + Tab   opens the previous chat
//   Alt + 1                              goes back to the first chat
//
// It never reads or touches messages: it finds the rows of the chat list and
// "clicks" the neighbour of the open one, exactly as the mouse would.
(() => {
  const wait = (ms) => new Promise((done) => setTimeout(done, ms));

  // Rows of the chat list, top to bottom as seen on screen.
  // WhatsApp only renders the rows that fit (plus a few) and positions them
  // with transforms, so DOM order is useless: sort by on-screen position.
  // Several roles are tried in case WhatsApp changes its markup.
  function rows() {
    const pane = document.querySelector('#pane-side');
    if (!pane) return [];
    for (const role of ['row', 'option', 'listitem']) {
      const found = [...pane.querySelectorAll(`[role="${role}"]`)].filter(
        (el) => el.getBoundingClientRect().height > 0,
      );
      if (found.length) {
        const top = (el) => el.getBoundingClientRect().top;
        return found.sort((a, b) => top(a) - top(b));
      }
    }
    return [];
  }

  // Last row we opened: fallback in case WhatsApp does not mark the open one.
  let last = null;

  // WhatsApp marks the open chat with aria-selected="true".
  function currentIndex(list) {
    const i = list.findIndex(
      (row) =>
        row.getAttribute('aria-selected') === 'true' ||
        row.querySelector('[aria-selected="true"]'),
    );
    return i >= 0 ? i : list.indexOf(last);
  }

  // Where a real click would land: the centre of the row (the name, away from
  // the avatar, which opens the status). If something covers it, centre the
  // row and try again.
  function clickPoint(row) {
    for (const block of ['nearest', 'center']) {
      row.scrollIntoView({ block });
      const r = row.getBoundingClientRect();
      const x = r.left + r.width / 2;
      const y = r.top + r.height / 2;
      const el = document.elementFromPoint(x, y);
      // Small buttons inside the row (mute, menu arrow) are not a valid target.
      const button = el && el.closest('button, [role="button"]');
      const smallButton =
        button && row.contains(button) && button.getBoundingClientRect().width < r.width / 2;
      if (el && row.contains(el) && !smallButton) return { el, x, y };
    }
    const r = row.getBoundingClientRect();
    return { el: row, x: r.left + r.width / 2, y: r.top + r.height / 2 };
  }

  // The same event sequence the browser sends for a mouse click.
  function open(row) {
    const { el, x, y } = clickPoint(row);
    const base = {
      bubbles: true,
      cancelable: true,
      composed: true,
      view: window,
      clientX: x,
      clientY: y,
      button: 0,
    };
    const pointer = { ...base, pointerId: 1, pointerType: 'mouse', isPrimary: true };
    el.dispatchEvent(new PointerEvent('pointerdown', { ...pointer, buttons: 1 }));
    el.dispatchEvent(new MouseEvent('mousedown', { ...base, buttons: 1 }));
    el.dispatchEvent(new PointerEvent('pointerup', pointer));
    el.dispatchEvent(new MouseEvent('mouseup', base));
    el.dispatchEvent(new MouseEvent('click', base));
    last = row;
  }

  let busy = false;

  async function move(step) {
    if (busy) return; // key held down: do not stack jumps
    busy = true;
    try {
      let list = rows();
      if (!list.length) return;
      let i = currentIndex(list);
      if (i < 0) {
        open(list[0]); // no chat open yet: start with the first one
        return;
      }
      if (!list[i + step]) {
        // The neighbour is not rendered yet: centre the current row so it appears.
        list[i].scrollIntoView({ block: 'center' });
        await wait(120);
        list = rows();
        i = currentIndex(list);
      }
      const target = i >= 0 ? list[i + step] : undefined;
      if (target) open(target); // otherwise we are already at the first/last chat
    } finally {
      busy = false;
    }
  }

  // The element that scrolls the chat list: #pane-side today, but look around
  // the rows in case WhatsApp moves the scrolling somewhere else.
  function scroller(pane) {
    for (let el = rows()[0]; el && pane.contains(el); el = el.parentElement) {
      if (el.scrollTop > 0) return el;
    }
    return pane;
  }

  // Back to the top of the list, then open the first chat.
  async function first() {
    if (busy) return;
    busy = true;
    try {
      const pane = document.querySelector('#pane-side');
      if (!pane) return;
      scroller(pane).scrollTop = 0;
      // Wait until WhatsApp has rendered the top rows: until then the rows we
      // see are still the old ones, far below the top of the list.
      for (let tries = 0; tries < 20; tries++) {
        await wait(50);
        const top = rows()[0];
        const r = top && top.getBoundingClientRect();
        if (r && r.top < pane.getBoundingClientRect().top + r.height) {
          open(top);
          return;
        }
      }
    } finally {
      busy = false;
    }
  }

  // Which shortcut is this key press, if any.
  function shortcut(e) {
    if (e.metaKey || e.isComposing) return null;
    if (e.altKey && !e.ctrlKey && !e.shiftKey) {
      if (e.key === 'ArrowDown') return () => move(1);
      if (e.key === 'ArrowUp') return () => move(-1);
      if (e.key === '1' || e.code === 'Digit1') return first;
    }
    // With Shift held, some engines (WebKitGTK) do not report the key as
    // "Tab", so the physical key is checked too.
    if (e.ctrlKey && !e.altKey && (e.key === 'Tab' || e.code === 'Tab')) {
      return () => move(e.shiftKey ? -1 : 1);
    }
    return null;
  }

  // Capture phase on window: we see the key before WhatsApp does and swallow
  // it so nothing else reacts to it. Every other key is left alone.
  window.addEventListener(
    'keydown',
    (e) => {
      const run = shortcut(e);
      if (!run) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      run();
    },
    true,
  );
})();
