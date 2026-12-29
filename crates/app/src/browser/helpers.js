// Runs in a world of its own in each page: the page cannot see or change it.
(() => {
  if (globalThis.__deck) return;
  const LIMIT = 20000;
  const byRef = new Map();
  const refs = new WeakMap();
  let next = 1;
  const ref = (el) => {
    let n = refs.get(el);
    if (!n) {
      n = next++;
      refs.set(el, n);
      byRef.set(n, new WeakRef(el));
    }
    return n;
  };
  const find = (n) => {
    const el = byRef.get(Number(n))?.deref();
    if (!el || !el.isConnected) throw new Error(`No element [${n}] on this page any more: read the page again.`);
    return el;
  };
  const clean = (text) => (text || "").replace(/\s+/g, " ").trim();
  const style = (el) => (el.ownerDocument.defaultView || window).getComputedStyle(el);
  const shown = (el) => {
    const s = style(el);
    return s.display !== "none" && s.visibility !== "hidden" && !el.hidden && el.getAttribute("aria-hidden") !== "true";
  };
  const name = (el) => {
    const by = (el.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean);
    const labelled = by.map((id) => el.ownerDocument.getElementById(id)?.innerText).join(" ");
    const label = el.labels?.length ? [...el.labels].map((l) => l.innerText).join(" ") : "";
    const own = el.matches("input,textarea,select") ? "" : el.innerText;
    const image = el.querySelector?.("img[alt]")?.alt;
    const button = el.matches("input[type=submit],input[type=button],input[type=reset]") ? el.value : "";
    const pick = [el.getAttribute("aria-label"), labelled, label, own, button, el.placeholder, el.alt, el.title, image, el.name];
    return clean(pick.find((t) => clean(t))).slice(0, 100);
  };
  const ACTS =
    "a[href],button,input:not([type=hidden]),select,textarea,summary,[contenteditable=''],[contenteditable=true]," +
    "[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],[role=option],[role=combobox],[onclick]";
  const role = (el) => {
    const given = el.getAttribute("role");
    if (given) return given;
    const tag = el.tagName.toLowerCase();
    if (tag === "a") return "link";
    if (tag === "input") {
      const type = el.type;
      if (["submit", "button", "reset", "image"].includes(type)) return "button";
      return ["checkbox", "radio", "file", "range"].includes(type) ? type : `textbox(${type})`;
    }
    return { textarea: "textbox", select: "select", summary: "button" }[tag] || (el.isContentEditable ? "textbox" : tag);
  };
  const state = (el) => {
    const out = [];
    if (el.disabled || el.getAttribute("aria-disabled") === "true") out.push("disabled");
    if (el.checked || el.getAttribute("aria-checked") === "true") out.push("checked");
    if (el.getAttribute("aria-selected") === "true") out.push("selected");
    const open = el.getAttribute("aria-expanded");
    if (open) out.push(open === "true" ? "open" : "closed");
    if (el === el.ownerDocument.activeElement) out.push("focused");
    if (el.matches("select")) out.push(`value: ${clean(el.selectedOptions[0]?.text)}`, `options: ${[...el.options].slice(0, 30).map((o) => clean(o.text)).join(" | ")}`);
    else if (el.type === "password") out.push(el.value ? "filled" : "empty");
    else if (el.matches("input:not([type=checkbox]):not([type=radio]):not([type=submit]):not([type=button]),textarea") && el.value) out.push(`value: ${clean(el.value).slice(0, 100)}`);
    if (el.matches(":invalid") && el.validationMessage) out.push(`invalid: ${el.validationMessage}`);
    return out.length ? ` (${out.join(", ")})` : "";
  };
  const read = () => {
    const lines = [];
    let size = 0;
    let text = "";
    const push = (line) => {
      if (!line || size > LIMIT) return;
      size += line.length + 1;
      lines.push(line);
    };
    const flush = (prefix = "") => {
      const line = clean(text);
      text = "";
      if (line) push(prefix + line);
    };
    const walk = (node) => {
      if (size > LIMIT) return;
      if (node.nodeType === Node.TEXT_NODE) {
        text += node.data;
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      const el = node;
      if (el.matches("script,style,noscript,template,head,svg title,svg style") || !shown(el)) return;
      if (el.matches(ACTS)) {
        flush();
        const box = el.getBoundingClientRect();
        if (box.width || box.height || el.type === "file") push(`[${ref(el)}] ${role(el)} "${name(el)}"${state(el)}`);
        return;
      }
      if (el.matches("svg,canvas,video,audio")) return;
      if (el.matches("img")) {
        if (el.alt) text += ` (image: ${el.alt}) `;
        return;
      }
      if (el.matches("iframe")) {
        flush();
        let inside = null;
        try { inside = el.contentDocument?.body; } catch {}
        push(`frame ${el.src}`);
        if (inside) walk(inside);
        return;
      }
      const block = !["inline", "contents"].includes(style(el).display);
      if (block) flush();
      const heading = /^H([1-6])$/.exec(el.tagName);
      for (const child of (el.shadowRoot || el).childNodes) walk(child);
      if (heading) flush("#".repeat(Number(heading[1])) + " ");
      else if (block) flush(el.tagName === "LI" ? "- " : "");
    };
    if (document.body) walk(document.body);
    flush();
    const more = size > LIMIT ? "\n(page cut here: it is longer)" : "";
    const at = `${Math.round(scrollY)} of ${Math.max(0, document.documentElement.scrollHeight - innerHeight)}`;
    return `${lines.join("\n") || "(empty page)"}${more}\n---\nwindow ${innerWidth}x${innerHeight}, scrolled ${at}`;
  };
  const click = (n) => {
    const el = find(n);
    if (el.disabled) throw new Error(`Element [${n}] is disabled.`);
    el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    const box = el.getBoundingClientRect();
    const at = { bubbles: true, cancelable: true, composed: true, view: window, button: 0, clientX: box.x + box.width / 2, clientY: box.y + box.height / 2 };
    const over = document.elementFromPoint(at.clientX, at.clientY);
    const covered = over && !el.contains(over) && !over.contains(el) && !el.shadowRoot;
    for (const type of ["pointerover", "mouseover", "pointerdown", "mousedown"]) {
      el.dispatchEvent(new (type.startsWith("pointer") ? PointerEvent : MouseEvent)(type, { ...at, buttons: type.endsWith("down") ? 1 : 0, pointerId: 1, isPrimary: true }));
    }
    el.focus?.({ preventScroll: true });
    for (const type of ["pointerup", "mouseup"]) {
      el.dispatchEvent(new (type.startsWith("pointer") ? PointerEvent : MouseEvent)(type, { ...at, pointerId: 1, isPrimary: true }));
    }
    el.click ? el.click() : el.dispatchEvent(new MouseEvent("click", at));
    return covered ? `Clicked, but <${over.tagName.toLowerCase()}> "${name(over).slice(0, 40)}" covers it: a person could not click there.` : "Clicked.";
  };
  const type = (n, value, submit) => {
    const el = find(n);
    if (el.disabled || el.readOnly) throw new Error(`Element [${n}] cannot be edited.`);
    el.scrollIntoView({ block: "center", behavior: "instant" });
    el.focus();
    if (el.matches("select")) {
      const option = [...el.options].find((o) => clean(o.text) === clean(value) || o.value === value);
      if (!option) throw new Error(`No option "${value}".`);
      el.value = option.value;
    } else if (el.matches("input[type=checkbox],input[type=radio],input[type=file]")) {
      throw new Error("This field takes no text.");
    } else if (el.matches("input,textarea")) {
      const proto = el.matches("textarea") ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value").set.call(el, value);
    } else if (el.isContentEditable) {
      document.getSelection().selectAllChildren(el);
      document.execCommand("insertText", false, value);
    } else {
      throw new Error(`Element [${n}] is not a field.`);
    }
    if (!el.isContentEditable) {
      el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true, data: value, inputType: "insertReplacementText" }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (submit) {
      const key = { key: "Enter", code: "Enter", keyCode: 13, which: 13, bubbles: true, cancelable: true, composed: true };
      const free = el.dispatchEvent(new KeyboardEvent("keydown", key));
      if (free && el.form && !el.matches("textarea")) el.form.requestSubmit();
      el.dispatchEvent(new KeyboardEvent("keyup", key));
    }
    return submit ? "Typed and sent." : "Typed.";
  };
  const selector = (el) => {
    const parts = [];
    for (let at = el; at && at.nodeType === 1 && parts.length < 6; at = at.parentElement) {
      const test = at.getAttribute("data-testid");
      if (test) { parts.unshift(`[data-testid="${CSS.escape(test)}"]`); break; }
      if (at.id) { parts.unshift(`#${CSS.escape(at.id)}`); break; }
      const tag = at.tagName.toLowerCase();
      if (tag === "body" || tag === "html") { parts.unshift(tag); break; }
      const same = [...(at.parentElement?.children || [])].filter((c) => c.tagName === at.tagName);
      parts.unshift(same.length > 1 ? `${tag}:nth-of-type(${same.indexOf(at) + 1})` : tag);
    }
    return parts.join(" > ");
  };
  let stop = null;
  const pick = (on) => {
    stop?.();
    if (!on) return "";
    const frame = document.createElement("div");
    frame.style.cssText = "all:initial;position:fixed;z-index:2147483647;pointer-events:none;border:2px solid #4c8dff;background:rgba(76,141,255,.16);border-radius:4px;display:none";
    document.documentElement.append(frame);
    const target = (e) => (e.composedPath()[0]?.nodeType === 1 ? e.composedPath()[0] : e.target);
    const move = (e) => {
      const b = target(e).getBoundingClientRect();
      Object.assign(frame.style, { display: "block", left: `${b.x - 2}px`, top: `${b.y - 2}px`, width: `${b.width}px`, height: `${b.height}px` });
    };
    const send = (what) => webkit.messageHandlers.deckPick.postMessage(what ? JSON.stringify(what) : "");
    const mute = (e) => { e.preventDefault(); e.stopImmediatePropagation(); };
    const down = (e) => {
      mute(e);
      if (e.type !== "click") return;
      const el = target(e);
      stop();
      send({ url: location.href, selector: selector(el), tag: el.tagName.toLowerCase(), text: name(el), html: el.outerHTML.slice(0, 300) });
    };
    const key = (e) => { if (e.key === "Escape") { mute(e); stop(); send(null); } };
    const quiet = ["pointerdown", "mousedown", "pointerup", "mouseup", "click"];
    addEventListener("mousemove", move, true);
    addEventListener("keydown", key, true);
    quiet.forEach((t) => addEventListener(t, down, true));
    stop = () => {
      removeEventListener("mousemove", move, true);
      removeEventListener("keydown", key, true);
      quiet.forEach((t) => removeEventListener(t, down, true));
      frame.remove();
      stop = null;
    };
    return "";
  };
  globalThis.__deck = { read, click, type, pick };
})();
