// Runs in the page itself: repeats what it logs, and its errors.
(() => {
  const post = webkit.messageHandlers.deckConsole;
  const show = (v) => {
    if (typeof v === "string") return v;
    if (v instanceof Error) return `${v.name}: ${v.message}`;
    try { return JSON.stringify(v) ?? String(v); } catch { return String(v); }
  };
  const send = (level, parts) => {
    try { post.postMessage(JSON.stringify({ level, text: parts.map(show).join(" ").slice(0, 2000) })); } catch {}
  };
  for (const level of ["log", "info", "warn", "error"]) {
    const real = console[level];
    console[level] = (...parts) => { send(level, parts); real.apply(console, parts); };
  }
  addEventListener("error", (e) => {
    if (e.message) send("error", [`${e.message} (${e.filename}:${e.lineno})`]);
    else if (e.target?.src || e.target?.href) send("error", [`Not loaded: ${e.target.src || e.target.href}`]);
  }, true);
  addEventListener("unhandledrejection", (e) => send("error", ["Unhandled rejection:", e.reason]));
})();
