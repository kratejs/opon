// Reading aids for the docs, from the docs of Krate. All links and articles work without them.
(() => {
  if (window.oponDocsReader) return;
  window.oponDocsReader = true;
  const $ = (selector, parent = document) => parent.querySelector(selector);
  const all = (selector, parent = document) => Array.from(parent.querySelectorAll(selector));
  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text) node.textContent = text;
    return node;
  }
  function link(label, href) {
    const a = el("a", "", label);
    a.href = href;
    return a;
  }
  function button(label, handler) {
    const b = el("button", "", label);
    b.type = "button";
    b.onclick = handler;
    return b;
  }
  function setting(key, fallback) {
    try { return localStorage.getItem("docs." + key) || fallback; } catch { return fallback; }
  }
  function save(key, value) {
    try { localStorage.setItem("docs." + key, value); } catch { /* private browsing */ }
  }
  async function copy(b, value) {
    const label = b.textContent;
    try {
      await navigator.clipboard.writeText(await value);
      b.textContent = "Copied";
    } catch { b.textContent = "Copy failed"; }
    setTimeout(() => { b.textContent = label; }, 1600);
  }
  function menu(title) {
    const details = el("details", "reader-menu");
    const summary = el("summary", "", title);
    const panel = el("div", "reader-panel");
    details.append(summary, panel);
    return { details, panel };
  }
  function articleTools(main, slug) {
    const head = $(".docs-page-head", main);
    if (!head) return;
    $(".reader-tools", head)?.remove();
    const platform = slug.startsWith("embedding/") || slug === "embedding" ? "Embedding" : "Engine";
    const home = platform === "Embedding" ? "/docs/embedding/" : "/docs/";
    const crumb = $(".breadcrumbs", head) || el("nav", "breadcrumbs");
    const active = $(".sidebar-nav a.active");
    const group = active?.closest(".sidebar-section");
    const groupName = group && $(".sidebar-label", group).textContent;
    const page = $(".breadcrumbs .current", head)?.textContent || $("h1", main)?.textContent;
    crumb.replaceChildren(link(platform, home));
    if (group && groupName !== page) {
      const first = $("a", group);
      if (first && first !== active) crumb.append(el("span","sep"," / "),link(groupName,first.href));
    }
    if (page && location.pathname !== home) crumb.append(el("span","sep"," / "),el("span","current",page));
    if (!crumb.parentNode) head.prepend(crumb);
    const tools = el("div", "reader-tools");
    head.append(tools);
    const wide = button("Wide", () => {
      const on = main.classList.toggle("reader-wide");
      wide.textContent = on ? "Standard" : "Wide";
      wide.setAttribute("aria-pressed", String(on));
      save("wide", String(on));
    });
    wide.title = "Reading width";
    wide.className = "reader-width";
    if (setting("wide") === "true") wide.click();
    tools.append(wide);
    const { details, panel } = menu("Page");
    tools.append(details);
    // Every page is there as Markdown, too.
    const raw = location.pathname.replace(/\/?$/, "/") + "index.md";
    panel.append(button("Copy Markdown", e => copy(e.currentTarget, fetch(raw).then(r => {
      if (!r.ok) throw new Error("Markdown unavailable");
      return r.text();
    }))), link("View Markdown", raw));
    panel.append(button("Copy page link", e => copy(e.currentTarget, location.href)),
      link("AI index · llms.txt", "/llms.txt"),link("Full text", "/llms-full.txt"));
  }

  const names = { sh: "Terminal", js: "JavaScript", ts: "TypeScript", rust: "Rust", toml: "Cargo.toml", json: "JSON", text: "Output" };
  function codeBlocks(main) {
    for (const block of all(".krate-code-block",main)) {
      const code = $("pre code",block), header = $(".krate-code-header",block);
      if (!code || !header) continue;
      const source = code.textContent;
      const lang = code.className.replace("language-","");
      const title = $(".krate-code-title",header);
      const file = source.match(/^\s*\/\/\s*([\w./-]+\.\w+)(?:\s|$)/)?.[1];
      if (title && !title.textContent.trim()) title.textContent = file || (names[lang] || lang);
      if (title) title.dataset.kind = /^(bash|sh|shell)$/.test(lang) ? "shell" : "code";
      const lines = source.split("\n");
      if (lang === "diff" && !$(".added,.removed",code)) code.replaceChildren(...lines.map((line,i)=>el("span",line.startsWith("+")?"added":line.startsWith("-")?"removed":"",line + (i===lines.length-1?"":"\n"))));
      if (lines.length > 22 && !$(".reader-expand",block)) {
        block.classList.add("reader-folded");
        const toggle = button("Show all " + lines.length + " lines", () => {
          const folded = block.classList.toggle("reader-folded");
          toggle.textContent = folded ? "Show all " + lines.length + " lines" : "Collapse";
          toggle.setAttribute("aria-expanded",String(!folded));
        });
        toggle.className = "reader-expand";
        toggle.setAttribute("aria-expanded","false");
        block.append(toggle);
      }
    }
  }

  function explore(main,slug) {
    const mount = $(".docs-content:not(.docs-title)",main);
    if (!mount) return;
    if (slug === "embedding" || slug === "index") {
      main.classList.add("reader-home");
      const list = $("ul",mount);
      list?.classList.add("reader-cards");
      if (list) for (const li of list.children) {
        const a = $("a",li);
        if (!a || $("span",a)) continue;
        const desc = li.textContent.slice(a.textContent.length).replace(/^\s*·\s*/,"");
        a.append(el("span","",desc));
        li.replaceChildren(a);
      }
    }
  }
  // Krate takes out what it did not make itself when it brings the page to life.
  function isDone(main) {
    return $(".reader-tools", main) && all(".krate-code-title", main).every(title => title.textContent) &&
      (!main.classList.contains("reader-home") || $(".reader-cards a span", main));
  }
  function init() {
    const main = $(".docs-main");
    if (!main) return;
    const slug = location.pathname.replace(/^\/docs\/?/,"").replace(/\/$/,"") || "index";
    if (main.dataset.enhanced !== slug) main.classList.remove("reader-home");
    else if (isDone(main)) return;
    main.dataset.enhanced = slug;
    articleTools(main,slug);
    codeBlocks(main);
    explore(main,slug);
  }
  document.addEventListener("click",e=>{
    for (const details of all(".reader-menu[open]")) if (!details.contains(e.target)) details.open=false;
  });
  document.addEventListener("keydown",e=>{
    if (e.key === "Escape") {
      for(const d of all(".reader-menu[open]")) {d.open=false; $("summary",d).focus();}
    }
    if (!e.altKey || !e.shiftKey || e.metaKey || e.ctrlKey || e.defaultPrevented ||
        e.target.closest("input,textarea,select,[contenteditable],dialog") || $("dialog[open]")) return;
    const anchor = e.key==="ArrowLeft" ? $(".docs-nav .nav-prev") : e.key==="ArrowRight" ? $(".docs-nav .nav-next") : null;
    if (anchor) { e.preventDefault(); anchor.click(); }
  });
  let waiting = false;
  const scheduleInit = () => {
    if (waiting) return;
    waiting = true;
    requestAnimationFrame(() => { waiting = false; init(); });
  };
  new MutationObserver(scheduleInit).observe(document.documentElement, { childList: true, subtree: true });
  window.addEventListener("krate:navigate", scheduleInit);
  window.addEventListener("krate:navigate-end", scheduleInit);
  window.addEventListener("pageshow", init);
  if (document.readyState==="loading") document.addEventListener("DOMContentLoaded",init);
  else init();
})();
