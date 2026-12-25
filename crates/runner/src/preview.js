// What an agent reads and points at in a page. It runs in a world of its own: the page sees
// neither this object nor its numbers.
globalThis.dar ??= (() => {
  const numbers = new WeakMap();
  const elements = new Map();
  let last = 0;
  const number = (e) => {
    let n = numbers.get(e);
    if (!n) {
      n = ++last;
      numbers.set(e, n);
      elements.set(n, new WeakRef(e));
    }
    return n;
  };
  const get = (n) => {
    const e = elements.get(n)?.deref();
    if (!e?.isConnected) throw `There is no element ${n} any more. Look again.`;
    return e;
  };

  const plain = (text, max) => {
    text = (text ?? "").replace(/\s+/g, " ").trim();
    return text.length > max ? `${text.slice(0, max)}…` : text;
  };
  const USES =
    "a[href],button,input:not([type=hidden]),select,textarea,summary,[contenteditable]:not([contenteditable=false])," +
    "[onclick],[tabindex]:not([tabindex='-1'])," +
    ["button", "link", "tab", "checkbox", "switch", "menuitem", "option", "radio", "combobox", "textbox", "slider"]
      .map((r) => `[role=${r}]`)
      .join();
  const INPUTS = { checkbox: "checkbox", radio: "radio", range: "slider", button: "button", submit: "button", reset: "button", image: "button", file: "file" };
  const role = (e) => {
    const own = e.getAttribute("role");
    if (own) return own;
    switch (e.localName) {
      case "a": return "link";
      case "button": case "summary": return "button";
      case "input": return INPUTS[e.type] ?? "textbox";
      case "textarea": return "textbox";
      case "select": return "combobox";
      default: return e.isContentEditable ? "textbox" : e.localName;
    }
  };
  const name = (e) => {
    const by = (e.getAttribute("aria-labelledby") ?? "").split(/\s+/).filter(Boolean);
    const named = by.map((id) => e.getRootNode().getElementById?.(id)?.textContent).join(" ");
    const field = ["input", "textarea", "select"].includes(e.localName);
    const own = field || e.isContentEditable ? "" : e.innerText || e.textContent;
    const labels = field ? [...(e.labels ?? [])].map((l) => l.innerText).join(" ") : "";
    const button = e.localName === "input" && INPUTS[e.type] === "button" ? e.value : "";
    const image = e.querySelector?.("img[alt],svg title");
    return plain(
      named.trim() || e.getAttribute("aria-label") || labels || own || button || e.getAttribute("alt") ||
        e.placeholder || e.title || image?.alt || image?.textContent || e.getAttribute("name"),
      120,
    );
  };
  const state = (e) => {
    const said = [];
    if (e.localName === "select") said.push(`= "${plain(e.selectedOptions[0]?.text, 80)}" of ${[...e.options].slice(0, 30).map((o) => `"${plain(o.text, 40)}"`).join(", ")}`);
    else if (e.type === "password") said.push(e.value ? "filled" : "empty");
    else if (role(e) === "textbox") said.push(`= "${plain(e.value ?? e.innerText, 200)}"`);
    if (e.checked || e.getAttribute("aria-checked") === "true") said.push("checked");
    for (const [is, word] of [["selected", "selected"], ["expanded", "open"], ["pressed", "pressed"], ["current", "current"]]) {
      const value = e.getAttribute(`aria-${is}`);
      if (value && value !== "false") said.push(word);
    }
    if (e.disabled || e.getAttribute("aria-disabled") === "true") said.push("disabled");
    if (e.getRootNode().activeElement === e && e !== document.body) said.push("focused");
    return said.length ? ` ${said.join(" ")}` : "";
  };

  const outline = () => {
    const MAX = 24000;
    const lines = [];
    let size = 0;
    let line = "";
    const put = (text) => {
      if (size <= MAX) lines.push(text);
      size += text.length + 1;
    };
    const flush = () => {
      const text = plain(line, 2000);
      line = "";
      if (text) put(text);
    };
    const inside = (e) => {
      for (const child of (e.shadowRoot ?? e).childNodes) walk(child);
      if (e.localName === "slot") for (const child of e.assignedNodes()) walk(child);
    };
    const walk = (node) => {
      if (size > MAX) return;
      if (node.nodeType === 3) return void (line += node.data);
      if (node.nodeType !== 1) return;
      const e = node;
      if (["script", "style", "noscript", "template", "head"].includes(e.localName)) return;
      const style = e.ownerDocument.defaultView.getComputedStyle(e);
      if (style.display === "contents") return inside(e);
      if (!e.checkVisibility({ visibilityProperty: true })) return;
      const pointer = style.cursor === "pointer" && e.parentElement && e.ownerDocument.defaultView.getComputedStyle(e.parentElement).cursor !== "pointer";
      if (e.matches(USES) || (pointer && e.localName !== "label")) {
        flush();
        const many = e.localName !== "select" && e.querySelector(USES);
        const said = many ? plain(e.getAttribute("aria-label"), 120) : name(e);
        put(`[${number(e)}] ${role(e)} "${said}"${state(e)}`);
        if (many) inside(e);
        return flush();
      }
      if (e.localName === "iframe") {
        flush();
        let body;
        try { body = e.contentDocument?.body; } catch { /* another site */ }
        return body ? walk(body) : put(`frame ${e.src}`);
      }
      if (e.localName === "br") return flush();
      if (e.localName === "svg") return;
      if (e.localName === "img") return void (e.alt && (line += ` (picture: ${plain(e.alt, 120)}) `));
      if (e.localName === "canvas" || e.localName === "video") {
        flush();
        const box = place(e);
        return put(`${e.localName} ${Math.round(box.width)}x${Math.round(box.height)} at ${Math.round(box.x)},${Math.round(box.y)}`);
      }
      const heading = /^h([1-6])$/.exec(e.localName);
      const inline = style.display.startsWith("inline") && !heading;
      if (!inline) flush();
      if (heading) line = `${"#".repeat(+heading[1])} `;
      if (e.localName === "li") line = "- ";
      inside(e);
      if (e.localName === "td" || e.localName === "th") line += " | ";
      else if (!inline) flush();
    };
    if (document.body) walk(document.body);
    flush();
    if (size > MAX) lines.push("… (the rest is left out)");
    const page = document.scrollingElement ?? document.documentElement;
    return {
      text: lines.join("\n"), title: document.title,
      top: Math.round(scrollY), height: page.scrollHeight, width: innerWidth, window: innerHeight,
    };
  };

  // Where an element is in the window, also from inside frames.
  const place = (e) => {
    const { x, y, width, height } = e.getBoundingClientRect();
    const box = { x, y, width, height };
    for (let frame = e.ownerDocument.defaultView?.frameElement; frame; frame = frame.ownerDocument.defaultView?.frameElement) {
      const outer = frame.getBoundingClientRect();
      box.x += outer.x + frame.clientLeft;
      box.y += outer.y + frame.clientTop;
    }
    return box;
  };
  const at = (n) => {
    const e = get(n);
    e.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    const own = e.getBoundingClientRect();
    if (!own.width || !own.height) throw `Element ${n} has no size.`;
    const root = e.getRootNode();
    const hit = root.elementFromPoint?.(own.x + own.width / 2, own.y + own.height / 2);
    const label = hit?.closest("label");
    if (hit && !e.contains(hit) && !hit.contains(e) && label?.control !== e && !label?.contains(e)) {
      throw `Element ${n} is covered by ${describe(hit)}.`;
    }
    const box = place(e);
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  };

  // Makes a field ready for new text. A choice is made here at once.
  const fill = (n, text) => {
    const e = get(n);
    e.scrollIntoView({ block: "center", behavior: "instant" });
    if (e.localName === "select") {
      const option = [...e.options].find((o) => o.text.trim() === text.trim() || o.value === text);
      if (!option) throw `Element ${n} has no choice "${text}".`;
      e.value = option.value;
      for (const kind of ["input", "change"]) e.dispatchEvent(new Event(kind, { bubbles: true }));
      return true;
    }
    if (["date", "time", "datetime-local", "month", "week", "color", "range"].includes(e.type)) {
      e.value = text;
      if (e.value !== text) throw `Element ${n} does not take "${text}".`;
      for (const kind of ["input", "change"]) e.dispatchEvent(new Event(kind, { bubbles: true }));
      return true;
    }
    if (!e.isContentEditable && !["input", "textarea"].includes(e.localName)) throw `Element ${n} takes no text.`;
    if (e.disabled || e.readOnly) throw `Element ${n} cannot be changed.`;
    e.focus();
    if (e.select) e.select();
    else e.ownerDocument.defaultView.getSelection().selectAllChildren(e);
    return false;
  };

  // The cursor goes behind the last letter of a field.
  const caret = (n) => {
    const e = get(n);
    e.scrollIntoView({ block: "center", behavior: "instant" });
    if (e.disabled || e.readOnly) throw `Element ${n} cannot be changed.`;
    e.focus();
    if (typeof e.selectionStart === "number") e.setSelectionRange(e.value.length, e.value.length);
    else if (e.isContentEditable) {
      const selection = e.ownerDocument.defaultView.getSelection();
      selection.selectAllChildren(e);
      selection.collapseToEnd();
    }
  };
  const choose = (n, values) => {
    const e = get(n);
    if (e.localName !== "select") throw `Element ${n} is no <select>. Click it, then the choice.`;
    const chosen = (Array.isArray(values) ? values : []).map((v) => {
      const option = [...e.options].find((o) => o.value === v || o.text.trim() === v.trim());
      if (!option) throw `Element ${n} has no choice "${v}".`;
      return option;
    });
    if (!e.multiple && chosen.length !== 1) throw `Element ${n} takes one choice.`;
    for (const option of e.options) option.selected = chosen.includes(option);
    for (const kind of ["input", "change"]) e.dispatchEvent(new Event(kind, { bubbles: true }));
  };

  // Everything in the page, also in frames of the same site and in shadow trees.
  const every = function* (root = document) {
    for (const e of root.querySelectorAll("*")) {
      yield e;
      if (e.shadowRoot) yield* every(e.shadowRoot);
      if (e.localName === "iframe") {
        let inner;
        try { inner = e.contentDocument; } catch { /* another site */ }
        if (inner) yield* every(inner);
      }
    }
  };
  const visible = (e) => e.checkVisibility({ visibilityProperty: true }) && e.getClientRects().length > 0;
  const quoted = (text) => /^(["']).*\1$/s.exec(text) ? [text.slice(1, -1), true] : [text, false];
  const fits = (text, [wanted, whole]) =>
    whole ? plain(text, 1e5) === plain(wanted, 1e5) : plain(text, 1e5).toLowerCase().includes(plain(wanted, 1e5).toLowerCase());
  // Those a locator names, in the order of the page.
  const named = (locator) => {
    const [, kind, rest] = /^(aria-ref|css|text|role)=(.*)$/s.exec(locator.trim()) ?? [, "css", locator.trim()];
    if (kind === "aria-ref") {
      const e = elements.get(Number(rest.replace(/^e/, "")))?.deref();
      return e?.isConnected ? [e] : [];
    }
    if (kind === "css") {
      try { document.querySelector(rest); } catch { throw `${rest} is no selector.`; }
      return [...every()].filter((e) => e.matches(rest));
    }
    if (kind === "text") {
      const wanted = quoted(rest);
      const all = [...every()].filter((e) => !["script", "style", "head", "title"].includes(e.localName) && fits(e.innerText ?? "", wanted));
      // The innermost ones say it; what is around them says it too.
      return all.filter((e) => !all.some((other) => other !== e && e.contains(other)));
    }
    const [, wanted, , said] = /^([\w-]+)\s*(\[name=(.*)\])?$/s.exec(rest) ?? [];
    if (!wanted) throw `${locator} is no locator.`;
    const heading = (e) => (/^h[1-6]$/.test(e.localName) ? "heading" : e.localName === "img" ? "img" : e.localName === "li" ? "listitem" : role(e));
    return [...every()].filter((e) => heading(e) === wanted && (!said || fits(name(e), quoted(said))));
  };
  const find = (locator) => {
    const all = named(locator);
    const e = all.find(visible) ?? all.find((e) => e.type === "file") ?? all[0];
    if (!e) throw `Nothing on the page is ${locator}. Look again with preview_snapshot.`;
    return number(e);
  };
  const there = (locator) => named(locator).some(visible);
  const says = (text) => (document.body?.innerText ?? "").includes(text);
  // The middle of an element, also when something lies over it.
  const spot = (n) => {
    const e = get(n);
    e.scrollIntoView({ block: "nearest", inline: "nearest", behavior: "instant" });
    const box = place(e);
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  };

  const describe = (e) => {
    const said = plain(e.getAttribute("aria-label") || e.innerText || e.getAttribute("alt") || e.placeholder, 60);
    return said ? `<${e.localName}> “${said}”` : `<${e.localName}>`;
  };
  const selector = (e) => {
    const root = e.getRootNode();
    const only = (s) => root.querySelectorAll(s).length === 1;
    const parts = [];
    for (let at = e; at?.nodeType === 1; at = at.parentElement) {
      if (at.id && only(`#${CSS.escape(at.id)}`)) return [`#${CSS.escape(at.id)}`, ...parts].join(" > ");
      const test = at.getAttribute("data-testid");
      if (test && only(`[data-testid="${CSS.escape(test)}"]`)) return [`[data-testid="${test}"]`, ...parts].join(" > ");
      const same = [...(at.parentElement?.children ?? [])].filter((s) => s.localName === at.localName);
      const classes = [...at.classList].slice(0, 2).map((c) => `.${CSS.escape(c)}`).join("");
      parts.unshift(same.length > 1 ? `${at.localName}${classes}:nth-of-type(${same.indexOf(at) + 1})` : `${at.localName}${classes}`);
      if (only(parts.join(" > "))) break;
    }
    return parts.join(" > ");
  };
  const pick = (x, y) => {
    let e = document.elementFromPoint(x, y);
    for (let left = x, top = y; e; ) {
      let deeper;
      if (e.shadowRoot) deeper = e.shadowRoot.elementFromPoint(left, top);
      else if (e.localName === "iframe") {
        const box = e.getBoundingClientRect();
        left -= box.x + e.clientLeft;
        top -= box.y + e.clientTop;
        try { deeper = e.contentDocument?.elementFromPoint(left, top); } catch { /* another site */ }
      }
      if (!deeper || deeper === e) break;
      e = deeper;
    }
    if (!e) return null;
    const html = e.outerHTML;
    return {
      selector: selector(e), label: describe(e),
      html: html.length > 1500 ? `${html.slice(0, 1500)}…` : html,
      ...place(e),
    };
  };
  const selection = () => {
    const e = document.activeElement;
    if (e && typeof e.selectionStart === "number" && e.selectionEnd > e.selectionStart && e.type !== "password") {
      return e.value.slice(e.selectionStart, e.selectionEnd);
    }
    return getSelection().toString();
  };
  // A failure as a value, so that it can be told from one of the page.
  const tried = (act) => (...args) => {
    try {
      return { ok: act(...args) };
    } catch (e) {
      return { error: typeof e === "string" ? e : String(e?.message ?? e) };
    }
  };
  return { outline: tried(outline), at: tried(at), fill: tried(fill), pick: tried(pick), selection: tried(selection),
    caret: tried(caret), choose: tried(choose), find: tried(find), there: tried(there), says: tried(says), spot: tried(spot), get };
})();
