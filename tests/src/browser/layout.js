() => {
  // Finds what a layout gets wrong on the page as it is now: text and buttons that are cut off, stick
  // out of their box or lie on each other, columns too narrow to read, and panes that scroll sideways.
  // Returns [{ what, where, text, px }]. `data-layout-ok` on an element leaves it and its content out.
  const found = new Map();
  const name = (el) => {
    const parts = [];
    for (let e = el; e && e !== document.body && parts.length < 4; e = e.parentElement) {
      const cls = [...e.classList].filter((c) => !/^is-/.test(c)).slice(0, 2).map((c) => "." + c).join("");
      parts.unshift(e.localName + cls);
    }
    return parts.join(" > ");
  };
  const say = (what, el, text, px) => {
    const where = name(el);
    const old = found.get(what + where);
    if (!old || old.px < px) found.set(what + where, { what, where, text: text.trim().slice(0, 50), px: Math.round(px) });
  };
  const styles = new Map();
  const style = (el) => styles.get(el) ?? (styles.set(el, getComputedStyle(el)), styles.get(el));
  const up = (el) => el.parentElement;
  const skip = "[data-layout-ok], .calendar-slot-hit, .note-canvas-stage, canvas, svg, pre, code, .cm-editor, .katex, .xterm, [hidden], [inert]";
  const shown = (el) => {
    if (el.closest(skip) || !el.checkVisibility({ opacityProperty: true, visibilityProperty: true })) return false;
    for (let e = el; e; e = up(e)) {
      const s = style(e);
      if (s.clipPath !== "none" || (s.clip !== "auto" && s.position === "absolute")) return false;
      // Words for screen readers only.
      if (s.overflowX !== "visible" && e.clientWidth <= 2 && e !== document.documentElement) return false;
    }
    return true;
  };
  // The part of `el` that its ancestors let through; what `el` is fixed or absolute in is skipped.
  const holders = (el) => {
    const list = [];
    let free = style(el).position;
    for (let e = up(el); e && e !== document.documentElement; e = up(e)) {
      const s = style(e);
      const holds = free === "fixed" ? s.transform !== "none" : free !== "absolute" || s.position !== "static" || s.transform !== "none";
      if (holds) {
        list.push(e);
        free = s.position;
      }
    }
    return list;
  };
  const inner = (e) => {
    const r = e.getBoundingClientRect();
    if (style(e).display === "inline") return r;
    return { left: r.left + e.clientLeft, right: r.left + e.clientLeft + e.clientWidth, top: r.top, bottom: r.bottom };
  };
  const boxed = (s) =>
    (parseFloat(s.borderLeftWidth) > 0 && s.borderLeftStyle !== "none" && !/, 0\)|transparent/.test(s.borderLeftColor)) ||
    (s.backgroundColor !== "rgba(0, 0, 0, 0)" && s.backgroundColor !== "transparent");

  // What can be seen of a rectangle of `el`: scrolled away or cut off parts are left out.
  const seenOf = (el, rect) => {
    const seen = { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom };
    for (const e of [el, ...holders(el)]) {
      const s = style(e);
      if (s.overflowX === "visible" && s.overflowY === "visible") continue;
      const r = inner(e);
      seen.left = Math.max(seen.left, r.left);
      seen.right = Math.min(seen.right, r.right);
      seen.top = Math.max(seen.top, r.top);
      seen.bottom = Math.min(seen.bottom, r.bottom);
    }
    return seen.right - seen.left >= 1 && seen.bottom - seen.top >= 1 ? seen : null;
  };

  const check = (el, rect, text) => {
    if (rect.width < 1 || rect.height < 1) return false;
    if (rect.right <= 0 || rect.left >= innerWidth || rect.bottom <= 0 || rect.top >= innerHeight) return false;
    const seen = seenOf(el, rect);
    if (seen && seen.right > innerWidth + 1) say("off the page", el, text, seen.right - innerWidth);
    let box = false;
    for (const e of [el, ...holders(el)]) {
      const s = style(e);
      const r = inner(e);
      if (s.textOverflow === "ellipsis" || s.webkitLineClamp !== "none") {
        // Shortened on purpose, but something must be left to read.
        if (e.clientWidth < 26 && e.scrollWidth > e.clientWidth + 1) say("nothing left of", e, text, e.scrollWidth - e.clientWidth);
        return true;
      }
      const over = Math.max(rect.right - r.right, r.left - rect.left);
      if (s.overflowX !== "visible") {
        if (/auto|scroll/.test(s.overflowX)) {
          return rect.right > r.left && rect.left < r.right && rect.bottom > r.top && rect.top < r.bottom;
        }
        if (over > 1.5) say("cut off", el, text, over);
        const down = rect.bottom - r.bottom;
        if (/auto|scroll/.test(s.overflowY)) return over <= 1.5 && rect.bottom > r.top && rect.top < r.bottom;
        if (s.overflowY === "hidden" && e.clientHeight > 20 && down > 4) say("cut off below", e, text, down);
        if (rect.top >= r.bottom || rect.bottom <= r.top) return false;
        if (over > 1.5) return true;
      } else if (!box && (boxed(s) || e.localName === "button")) {
        box = true;
        const down = Math.max(rect.bottom - r.bottom, r.top - rect.top);
        if (over > 3) say("sticks out of its box", el, text, over);
        else if (down > 3) say("sticks out below its box", el, text, down);
      }
    }
    return true;
  };

  const texts = [];
  for (const el of document.body.querySelectorAll("*")) {
    if (["SCRIPT", "STYLE", "OPTION"].includes(el.tagName)) continue;
    const own = [...el.childNodes].filter((n) => n.nodeType === 3 && n.data.trim());
    const control = /^(BUTTON|INPUT|SELECT|TEXTAREA)$/.test(el.tagName);
    if ((!own.length && !control) || !shown(el)) continue;
    if (control && !/radio|checkbox|range|file/.test(el.type)) {
      check(el, el.getBoundingClientRect(), el.ariaLabel || el.textContent || el.placeholder || el.tagName);
    }
    if (el.tagName === "INPUT" && el.placeholder && !el.value && el.scrollWidth > el.clientWidth + 2) {
      say("cut off", el, el.placeholder, el.scrollWidth - el.clientWidth);
    }
    if (!own.length) continue;
    const range = document.createRange();
    for (const node of own) {
      range.selectNodeContents(node);
      const lines = [...range.getClientRects()];
      let seen = false;
      for (const rect of lines) {
        if (check(el, rect, node.data)) {
          seen = true;
          const part = seenOf(el, rect);
          if (part) texts.push({ el, rect: part, text: node.data });
        }
      }
      const width = Math.max(0, ...lines.map((r) => r.width));
      const rows = new Set(lines.map((r) => Math.round(r.top))).size;
      if (seen && style(el).webkitLineClamp === "none" && rows >= 5 && width < 110 && node.data.trim().length > 20) say("squeezed", el, node.data, rows);
    }
  }

  // Words on words, in the same layer.
  const layer = (el) => {
    for (let e = el; e; e = up(e)) if (/fixed|absolute|sticky/.test(style(e).position)) return e;
    return null;
  };
  const layers = texts.map((t) => layer(t.el));
  texts.forEach(({ el, rect, text }, i) => {
    const [x, y] = [rect.right - Math.min(4, (rect.right - rect.left) / 2), (rect.top + rect.bottom) / 2];
    const top = document.elementFromPoint(x, y);
    if (!top || top.contains(el) || el.contains(top)) return;
    const r = top.getBoundingClientRect();
    // A menu or a dialog may lie over the page, and a link may be stretched over its card.
    if (x < r.left || x > r.right || y < r.top || y > r.bottom) return;
    if (style(el).pointerEvents === "none") return;
    const over = layer(top);
    if (over === null || over === layers[i]) say("covered", el, text.trim().slice(0, 24) + " / under " + name(top).split(" > ").pop(), 1);
  });
  for (let i = 0; i < texts.length && texts.length < 3000; i++) {
    for (let j = i + 1; j < texts.length; j++) {
      const [a, b] = [texts[i], texts[j]];
      if (layers[i] !== layers[j] || a.el === b.el) continue;
      const x = Math.min(a.rect.right, b.rect.right) - Math.max(a.rect.left, b.rect.left);
      const y = Math.min(a.rect.bottom, b.rect.bottom) - Math.max(a.rect.top, b.rect.top);
      if (x > 3 && y > 5) say("lies on other text", a.el, a.text.trim().slice(0, 24) + " / " + b.text.trim(), x);
    }
  }

  for (const el of document.body.querySelectorAll("*")) {
    if (el.scrollWidth <= el.clientWidth + 1 || el.clientWidth < 3 || !shown(el)) continue;
    const s = style(el);
    // A row of tabs, chips or covers may be dragged sideways; a pane that also scrolls down may not.
    // So may a table of numbers.
    if (s.display === "flex" && s.flexDirection === "row") continue;
    if (el.firstElementChild?.localName === "table") continue;
    if (/auto|scroll/.test(s.overflowX) && /auto|scroll/.test(s.overflowY) && el.clientHeight > 120) {
      // The widest thing in it, the innermost if several end there.
      const ends = [...el.querySelectorAll("*")].map((e) => [e, e.getBoundingClientRect().right]);
      const widest = ends.reduce((a, b) => (b[1] >= a[1] ? b : a), [el, 0])[0];
      say("scrolls sideways", el, "by " + name(widest).split(" > ").slice(-2).join(" > "), el.scrollWidth - el.clientWidth);
    }
  }
  if (document.documentElement.scrollWidth > innerWidth + 1) {
    say("scrolls sideways", document.body, "the page", document.documentElement.scrollWidth - innerWidth);
  }
  return [...found.values()];
}
