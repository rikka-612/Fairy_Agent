(() => {
  if (globalThis.fairyWorkflowInstalled) return;
  globalThis.fairyWorkflowInstalled = true;

  const sensitive = element => element.matches?.(
    'input[type="password" i], [autocomplete*="password" i], [autocomplete*="cc-" i], [autocomplete~="one-time-code" i]'
  );
  const loginField = element => element.matches?.(
    'input[type="password" i], [autocomplete*="password" i], [autocomplete~="one-time-code" i]'
  );
  // Elements inside a same-origin iframe belong to another JS realm, so `instanceof`
  // checks against this window's classes fail for them; test node types instead.
  const isElement = node => (typeof Element !== "undefined" && node instanceof Element) || node?.nodeType === 1;
  const tag = el => el?.tagName?.toUpperCase?.() || "";
  const styleOf = el => {
    const view = el.ownerDocument?.defaultView;
    return view ? view.getComputedStyle(el) : getComputedStyle(el);
  };
  const visible = element => element.getClientRects().length > 0 && styleOf(element).visibility === "visible";
  const short = (value, limit = 160) => (value || "").replace(/\s+/g, " ").trim().slice(0, limit);
  const textOf = element => short(element.innerText ?? element.textContent);
  // Controls a person can act on. Landmark and structural roles (main, dialog,
  // list...) are deliberately absent: clicking inside them is not clicking them.
  const ROLES = ["button", "link", "checkbox", "radio", "switch", "tab", "menuitem", "menuitemcheckbox",
    "menuitemradio", "option", "combobox", "textbox", "searchbox", "treeitem", "gridcell", "slider",
    "spinbutton", "listbox"];
  const interactive = 'a[href],button,input,select,textarea,summary,[contenteditable]:not([contenteditable="false" i]),'
    + '[onclick],[tabindex]:not([tabindex="-1"]),' + ROLES.map(role => `[role="${role}" i]`).join(",");
  const editable = '[contenteditable]:not([contenteditable="false" i])';
  const esc = CSS.escape;
  const isShadowRoot = node => typeof ShadowRoot !== "undefined" && node instanceof ShadowRoot || node?.nodeType === 11 && !!node.host;
  const roleOf = el => el.getAttribute("role") || ({
    A: "link", BUTTON: "button", SELECT: "combobox", TEXTAREA: "textbox",
    INPUT: ({ checkbox: "checkbox", radio: "radio", submit: "button", button: "button", reset: "button" })[el.type] || "textbox",
    FORM: "form",
  })[tag(el)];
  const ariaOf = el => short(el.getAttribute("aria-label"));
  // What a field tells the user about its value (format, unit): placeholder, title,
  // or the text aria-describedby points at. Not used to find the field.
  const hintOf = el => {
    if (!el.matches?.("input, textarea, select, [contenteditable]")) return "";
    const described = (el.getAttribute("aria-describedby") || "").split(/\s+/).filter(Boolean)
      .map(id => el.ownerDocument.getElementById(id)?.textContent).filter(Boolean).join(" ");
    return short(el.getAttribute("placeholder") || el.getAttribute("title") || described, 120);
  };
  const nameOf = el => {
    const referenced = (el.getAttribute("aria-labelledby") || "").split(/\s+/)
      .map(id => el.getRootNode().getElementById?.(id)).filter(Boolean).map(textOf).join(" ");
    return ariaOf(el) || short(referenced) || short(Array.from(el.labels || [], labelText).join(" ")) || textOf(el);
  };
  // A label's own words, without the text of controls nested in it (a <select>'s
  // options would otherwise become part of its name and change with them).
  function labelText(label) {
    const copy = label.cloneNode(true);
    for (const control of copy.querySelectorAll("select,textarea,input,button")) control.remove();
    return short(copy.textContent);
  }

  // A document plus every open shadow root under it, so pages built from web
  // components replay as well as they record.
  function roots(doc = document) {
    const out = [doc];
    for (let i = 0; i < out.length && out.length < 500; i++) {
      for (const el of out[i].querySelectorAll("*")) if (el.shadowRoot) out.push(el.shadowRoot);
    }
    return out;
  }
  function queryAll(selector, scopes = roots()) {
    return scopes.flatMap(root => {
      try { return Array.from(root.querySelectorAll(selector)); } catch { return []; }
    });
  }
  // `>>>` separates the path inside each shadow root from its host's path.
  function queryCss(css, doc = document) {
    let scopes = [doc];
    const parts = css.split(" >>> ");
    for (const [index, part] of parts.entries()) {
      const found = queryAll(part, scopes);
      if (index === parts.length - 1) return found;
      scopes = found.map(el => el.shadowRoot).filter(Boolean);
    }
    return [];
  }
  function composedParent(node) {
    return node.parentNode && isShadowRoot(node.parentNode) ? node.parentNode.host : node.parentNode;
  }
  function composedContains(ancestor, node) {
    for (let current = node; current; current = composedParent(current)) if (current === ancestor) return true;
    return false;
  }

  // Same-origin frames: their documents are reachable from here, so the recorder
  // listens in them and locators say which frame a control is in.
  function frameDocs(doc = document, out = []) {
    for (const frame of queryAll("iframe,frame", roots(doc))) {
      let inner;
      try { inner = frame.contentDocument; } catch {}
      if (inner && !out.includes(inner)) { out.push(inner); frameDocs(inner, out); }
    }
    return out;
  }
  function framePath(el) {
    const path = [];
    for (let doc = el.ownerDocument; doc && doc !== document;) {
      const frame = doc.defaultView?.frameElement;
      if (!frame) break;
      path.unshift(cssPath(frame));
      doc = frame.ownerDocument;
    }
    return path;
  }
  function frameDoc(frames = []) {
    let doc = document;
    for (const selector of frames) {
      const frame = queryCss(selector, doc)[0];
      try { doc = frame?.contentDocument; } catch { doc = null; }
      if (!doc) return null;
    }
    return doc;
  }

  function cssPath(el) {
    const path = [];
    for (let node = el; node && path.length < 12; node = node.parentElement) {
      if (node.id) {
        path.unshift("#" + esc(node.id));
        break;
      }
      let index = 1;
      for (let sibling = node.previousElementSibling; sibling; sibling = sibling.previousElementSibling) {
        if (sibling.localName === node.localName) index++;
      }
      path.unshift(esc(node.localName) + ":nth-of-type(" + index + ")");
    }
    const local = path.join(" > ");
    const root = el.getRootNode();
    return isShadowRoot(root) ? cssPath(root.host) + " >>> " + local : local;
  }

  // The row or list item a control sits in. Tables and feeds repeat the same button
  // ("编辑", "收藏") on every row; the row's text tells them apart.
  function rowOf(el) {
    const row = el.closest?.('tr,li,[role="row"],[role="listitem"],article');
    return row && row !== el ? row : null;
  }
  function contextOf(el) {
    const row = rowOf(el);
    if (!row) return "";
    const text = textOf(row);
    return text && text !== textOf(el) ? text : "";
  }
  // Which record a row is: its first non-empty cell besides the control's own (a
  // name, an order number), else its text without the control's label. Later
  // columns (status, counts, times) change between runs; the record stays the same.
  function rowKeyOf(el) {
    const row = rowOf(el);
    if (!row) return "";
    const own = textOf(el);
    const cells = Array.from(row.children).filter(cell => /^(TD|TH)$/.test(tag(cell)) || /^(cell|gridcell|rowheader)$/.test(cell.getAttribute("role") || ""));
    for (const cell of cells) {
      if (cell.contains(el)) continue;
      const text = textOf(cell);
      if (text && text !== own) return text;
    }
    const line = String(row.innerText ?? row.textContent ?? "").split("\n").map(part => short(part)).find(part => part && part !== own) || "";
    return short(own && line.endsWith(own) ? line.slice(0, -own.length) : line);
  }

  function locator(el) {
    const testid = ["data-testid", "data-test", "data-qa"].map(attr => el.getAttribute(attr)).find(Boolean);
    const frames = framePath(el);
    return Object.fromEntries(Object.entries({
      role: roleOf(el), name: nameOf(el), testid: short(testid), id: short(el.id),
      ariaLabel: ariaOf(el), text: textOf(el), css: cssPath(el), context: contextOf(el), row: rowKeyOf(el),
      hint: hintOf(el), frames: frames.length ? frames : undefined,
    }).filter(([, value]) => value));
  }

  let recording = null;
  let host;
  let count;
  let status;
  let pending;
  let pendingKey;
  let lastDown;
  let emitted = new WeakMap();
  let lastInput;
  let lastSubmitControl;
  let loginMarked;

  function send(payload) {
    return chrome.runtime.sendMessage(payload).catch(() => null);
  }

  function emit(step) {
    if (!recording) return;
    if (step.op !== "wait_for") checkPicker();
    if (count) count.textContent = ++recording.count;
    void send({ type: "record_event", recordingId: recording.id, step });
  }

  // A field the user cannot type into (a date or region picker's read-only input)
  // gets its value from clicks in a panel ("16" in a calendar). Record the value it
  // ends up with, so replay can check it got the same (a calendar a month later
  // would pick another date).
  let picker;
  function checkPicker() {
    const watched = picker;
    if (!watched || !recording) return;
    const value = String(watched.el.value ?? "").trim();
    if (!watched.el.isConnected || !value || value === watched.before) return;
    picker = null;
    if (count) count.textContent = ++recording.count;
    void send({ type: "record_event", recordingId: recording.id,
      step: { id: crypto.randomUUID(), op: "wait_for", locator: locator(watched.el), value: value.slice(0, 4000) } });
  }
  // Clicked, but not for typing: read-only, disabled for the keyboard, or inputmode=none.
  const pickerField = el => el.matches?.("input,textarea") && !el.matches('input[type="file"]')
    && (el.readOnly || el.getAttribute("inputmode") === "none");

  function flush() {
    if (!pending) return;
    const item = pending;
    pending = null;
    if (sensitive(item.el)) {
      emit({ op: "wait_for_login" });
      return;
    }
    const target = locator(item.el);
    const op = tag(item.el) === "SELECT" ? "select" : "fill";
    const value = op === "select" && item.el.multiple
      ? Array.from(item.el.selectedOptions, option => option.value)
      : item.el.matches(editable) ? item.el.innerText ?? item.el.textContent : item.el.value;
    const clipped = Array.isArray(value) ? value.slice(0, 50).map(v => v.slice(0, 4000)) : (value || "").slice(0, 4000);
    // A field reports its value again on blur ("change"); recording the same value a
    // second time would, on replay, overwrite whatever a parameter put there.
    const key = JSON.stringify(clipped);
    if (emitted.get(item.el) === key) return;
    emitted.set(item.el, key);
    const id = crypto.randomUUID();
    emit({ id, op, locator: target, value: clipped });
    lastInput = id;
  }

  function markLogin() {
    if (!loginMarked) {
      loginMarked = true;
      emit({ op: "wait_for_login" });
    }
  }

  const fieldSelector = 'input:not([type="button"]):not([type="submit"]):not([type="reset"]):not([type="hidden"]):not([type="checkbox"]):not([type="radio"]):not([type="file"]),select,textarea,' + editable;
  const fileInput = 'input[type="file" i]';

  // Uploads. The browser never reveals local paths, so only the file names are kept
  // (to describe the parameter); replay gets the files from Fairy.
  let lastClick = null;
  let chooserOpener = null;
  // A styled button that opens the file chooser calls input.click(): that click on
  // the hidden input is not trusted. The button click before it only opened the
  // chooser; replay sets the file directly, and replaying the click would stall on
  // the system dialog.
  function recordChooser(event) {
    const el = event.composedPath()[0];
    if (recording && !event.isTrusted && isElement(el) && el.matches(fileInput)
        && lastClick && performance.now() - lastClick.at < 1500) chooserOpener = lastClick.id;
  }
  function recordUpload(event) {
    if (!recording || !event.isTrusted) return;
    const el = event.composedPath()[0];
    if (!isElement(el) || !el.matches(fileInput)) return;
    const files = Array.from(el.files || []);
    if (!files.length) return;
    flush();
    emit({ id: crypto.randomUUID(), op: "upload", locator: locator(el), types: el.getAttribute("accept") || "",
      multiple: el.multiple, fileNames: files.slice(0, 10).map(file => file.name.slice(0, 120)), opener: chooserOpener || undefined });
    chooserOpener = null;
  }
  function recordDrop(event) {
    if (!recording || !event.isTrusted) return;
    const files = Array.from(event.dataTransfer?.files || []);
    const el = event.composedPath().find(isElement);
    if (!files.length || !el || el.matches(fileInput)) return;
    flush();
    emit({ id: crypto.randomUUID(), op: "upload", drop: true, locator: locator(el), multiple: files.length > 1,
      fileNames: files.slice(0, 10).map(file => file.name.slice(0, 120)) });
  }

  function recordInput(event) {
    if (!recording || !event.isTrusted) return;
    const el = event.composedPath()[0];
    if (!isElement(el)) return;
    // Typing inside a rich editor targets the editing host, not a child node.
    const field = el.matches(fieldSelector) ? el : el.closest?.(editable);
    if (!field) return;
    // Everything typed into a login form (the user name too) belongs to the login,
    // which replay leaves to the browser or the user, never to a recorded step.
    if (sensitive(field) || loginInput(field)) {
      flush();
      markLogin();
      lastInput = null;
      return;
    }
    if (pending?.el !== field) flush();
    pending = { el: field };
    if (event.type === "change") flush();
  }

  // Which steps need the user's approval, and which clicks only lead to signing in,
  // is decided by the model when the recording is compiled, from what each control
  // says and where it is. The recorder only reports what happened.

  function associatedForm(el) {
    return el.form || el.closest?.("form");
  }

  function submits(el) {
    return !!associatedForm(el) && el.matches('button[type="submit" i], input[type="submit" i], input[type="image" i], button:not([type])');
  }

  function sensitiveControl(el) {
    const form = associatedForm(el);
    return form && Array.from(form.elements).some(sensitive);
  }

  // A field that is part of signing in: in a form with a password or one-time
  // code, or marked as a user name (identifier-first logins ask for it alone).
  function loginInput(el) {
    return !!sensitiveControl(el) || !!el.matches?.('[autocomplete~="username" i], [autocomplete~="webauthn" i]');
  }

  function actionLabel(el) {
    return short([nameOf(el), el.id, el.getAttribute("title"), el.getAttribute("data-testid"),
      el.matches('input[type="submit" i], input[type="button" i]') && !sensitive(el) ? el.value : ""].filter(Boolean).join(" "));
  }

  // Judge a control by what the person sees on it (not its internal id). A large
  // container's text mentions every button inside it, so only its explicit labels count.
  function ownLabel(el) {
    const label = short([nameOf(el), el.getAttribute("title"),
      el.matches('input[type="submit" i], input[type="button" i]') && !sensitive(el) ? el.value : ""].filter(Boolean).join(" "));
    if (el.matches(interactive) || label.length <= 40) return label;
    return short([ariaOf(el), el.getAttribute("title")].filter(Boolean).join(" "));
  }

  // Where the press began. If pressing changes the layout (a dropdown opening), the
  // release lands elsewhere and the browser fires `click` on the common ancestor;
  // the control the person pressed is the one that matters.
  function recordDown(event) {
    if (recording && event.isTrusted) lastDown = { path: event.composedPath(), at: performance.now() };
  }

  function recordClick(event) {
    if (!recording || !event.isTrusted) return;
    let path = event.composedPath();
    if (lastDown && performance.now() - lastDown.at < 2000 && lastDown.path[0] !== path[0] && lastDown.path.includes(path[0])) {
      path = lastDown.path;
    }
    lastDown = null;
    if (path.includes(host)) return;
    flush();
    const elements = path.filter(isElement);
    let el = elements.find(node => node.matches(interactive));
    let incidental = false;
    if (!el && elements[0]) {
      // Clicking a label clicks its control too; that second click is recorded.
      if (elements[0].closest("label")) return;
      // Sites often wire clicks to plain elements; a pointer cursor is the usual tell.
      const doc = elements[0].ownerDocument;
      el = elements.find(node => node !== doc.body && node !== doc.documentElement
        && styleOf(node).cursor === "pointer") || elements[0];
      incidental = styleOf(el).cursor !== "pointer";
    }
    if (!el) return;
    if (sensitive(el) || (sensitiveControl(el) && submits(el))) {
      markLogin();
      return;
    }
    if (el.matches(fieldSelector) && pickerField(el)) {
      // Opening a picker is a click to replay; the value it ends up with is checked.
      checkPicker();
      picker = { el, before: String(el.value ?? "").trim() };
    } else if (el.matches(fieldSelector) || el.matches("input[type=file]")) return;
    if (submits(el)) lastSubmitControl = { form: associatedForm(el), at: performance.now() };
    const anchor = el.closest("a[href]");
    const id = crypto.randomUUID();
    lastClick = { id, at: performance.now() };
    // A link that opens another tab: the recording stays here, so note where it led.
    const target = anchor && (anchor.target || anchor.ownerDocument.querySelector("base[target]")?.target);
    const opens = target && target.toLowerCase() !== "_self" && !anchor.hasAttribute("download") ? anchor.href : undefined;
    emit({ id, op: "click", locator: locator(el), opens,
      navigation: !!anchor || submits(el),
      expectDownload: !!anchor?.hasAttribute("download"), incidental });
  }

  function recordSubmit(event) {
    if (!recording || !event.isTrusted) return;
    pendingKey = null;
    flush();
    if (sensitiveControl(event.target)) {
      markLogin();
      return;
    }
    if (lastSubmitControl?.form === event.target && performance.now() - lastSubmitControl.at < 500) return;
    emit({ id: crypto.randomUUID(), op: "submit", locator: locator(event.target), navigation: true });
  }

  // Enter that a page handles itself (search boxes without a form, chat composers).
  // A native form submission is recorded by the submit listener instead.
  function recordKey(event) {
    if (!recording || !event.isTrusted || event.key !== "Enter" || event.isComposing || event.keyCode === 229) return;
    const target = event.composedPath()[0];
    if (!isElement(target)) return;
    const el = target.matches(fieldSelector) ? target : target.closest?.(editable);
    if (!el || tag(el) === "SELECT" || sensitive(el) || sensitiveControl(el)) return;
    flush();
    const item = { el };
    pendingKey = item;
    setTimeout(() => {
      if (pendingKey !== item || !recording) return;
      pendingKey = null;
      const multiline = el.matches("textarea") || el.matches(editable);
      // In a multi-line field a plain Enter is just a new line unless the page took it.
      if (multiline && !event.defaultPrevented) return;
      emit({ id: crypto.randomUUID(), op: "press", key: "Enter", locator: locator(el), multiline, navigation: true });
    }, 0);
  }

  const listened = new WeakSet();
  function listen(doc) {
    if (!doc || listened.has(doc)) return;
    listened.add(doc);
    // Rich editors often cancel the native edit and update the page themselves, so
    // the only trusted event is beforeinput; the value is read at flush time.
    for (const [type, handler] of [["beforeinput", recordInput], ["input", recordInput], ["change", recordInput],
      ["pointerdown", recordDown], ["mousedown", recordDown], ["click", recordClick], ["submit", recordSubmit],
      ["keydown", recordKey], ["focusout", () => flush()], ["click", recordChooser], ["change", recordUpload],
      ["drop", recordDrop]]) {
      doc.addEventListener(type, handler, true);
    }
    // Frames come and go (and reload into new documents): follow them.
    const hook = () => { for (const inner of frameDocs(doc)) listen(inner); };
    hook();
    if (typeof MutationObserver !== "undefined" && doc.documentElement) {
      new MutationObserver(hook).observe(doc.documentElement, { childList: true, subtree: true });
    }
    doc.addEventListener("load", event => { if (tag(event.target) === "IFRAME" || tag(event.target) === "FRAME") hook(); }, true);
  }
  listen(document);
  window.addEventListener("pagehide", () => flush(), true);

  // Native dialogs (confirm, alert, prompt) are answered by a small shim the
  // extension installs in the page's own world; it reports what the user answered
  // while recording and answers the same way during replay.
  const dialogMode = mode => {
    const root = document.documentElement;
    if (!root?.dataset) return;
    if (mode) root.dataset.fairyDialogs = mode; else delete root.dataset.fairyDialogs;
  };
  window.addEventListener("message", event => {
    const dialog = event.source === window && event.data?.fairyDialog;
    if (!dialog || !recording || dialog.type !== "confirm") return;
    emit({ op: "dialog", dialogType: dialog.type, accept: dialog.accept === true });
  });

  function checkLoginForm() {
    if (recording && queryAll("input").some(el => loginField(el) && visible(el))) markLogin();
  }

  // `frame`: this recorder runs inside a cross-origin iframe; the page's own recorder
  // shows the recording bar.
  function startRecording(id, initialCount, frame = false) {
    if (recording?.id === id) return;
    stopRecording();
    recording = { id, count: initialCount };
    loginMarked = false;
    lastInput = null;
    lastSubmitControl = null;
    pendingKey = null;
    lastDown = null;
    emitted = new WeakMap();
    if (frame) {
      // No bar here, but the frame's own confirm dialogs are recorded like the page's.
      dialogMode("record");
      checkLoginForm();
      return;
    }
    host = document.createElement("div");
    host.style.cssText = "all:initial!important;position:fixed!important;top:10px!important;right:12px!important;z-index:2147483647!important";
    const root = host.attachShadow({ mode: "closed" });
    const style = document.createElement("style");
    style.textContent = `
      .bar{display:flex;align-items:center;gap:7px;background:#a51d32;color:white;padding:6px 8px;border-radius:8px;box-shadow:0 2px 10px #0004;font:12px system-ui,sans-serif}
      button{border:1px solid #ffffff60;border-radius:4px;background:#ffffff1a;color:white;padding:3px 6px;cursor:pointer;font:inherit}
      button:focus-visible{outline:2px solid white;outline-offset:2px}.status{font-size:11px}
    `;
    const bar = document.createElement("div");
    bar.className = "bar";
    const label = document.createElement("span");
    label.append("● 录制中 · ");
    count = document.createElement("b");
    count.textContent = initialCount;
    label.append(count, " 步");
    status = document.createElement("span");
    status.className = "status";
    status.setAttribute("aria-live", "polite");
    bar.append(label, status);
    const button = (label, fn) => {
      const node = document.createElement("button");
      node.textContent = label;
      node.addEventListener("click", event => { if (event.isTrusted) fn(); });
      bar.append(node);
    };
    button("标为参数", () => {
      flush();
      if (lastInput) {
        void send({ type: "mark_parameter", recordingId: id, eventId: lastInput });
        status.textContent = "已标为参数";
      } else status.textContent = "请先填写要标记的字段";
    });
    button("插确认点", () => {
      flush();
      emit({ op: "checkpoint", message: "执行示范中标记的操作" });
    });
    button("结束并保存", () => {
      flush();
      void send({ type: "stop_record", recordingId: id });
    });
    root.append(style, bar);
    // The recorder can attach while the page is still loading.
    const mount = () => {
      const parent = document.documentElement;
      if (!parent) return false;
      if (host && !host.isConnected) parent.append(host);
      dialogMode("record");
      return true;
    };
    if (!mount()) document.addEventListener("readystatechange", mount, { once: true });
    checkLoginForm();
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", checkLoginForm, { once: true });
    window.addEventListener("load", checkLoginForm, { once: true });
  }

  function stopRecording() {
    flush();
    checkPicker();
    picker = null;
    recording = null;
    host?.remove();
    host = null;
    dialogMode(null);
  }

  function generatedId(id) {
    return /^:|^(?:ember|ext-gen|yui_|react-|mui-|radix-|headlessui-)|\d{4,}|[0-9a-f]{8,}/i.test(id);
  }

  // Loosely equal: ignores spacing, case and changing numbers ("收件箱 (3)").
  function similar(a, b) {
    if (!a || !b) return false;
    if (a === b) return true;
    const norm = s => s.toLowerCase().replace(/\d+/g, "#").replace(/\s+/g, "");
    const [x, y] = [norm(a), norm(b)];
    if (x === y) return true;
    const [shorter, longer] = x.length <= y.length ? [x, y] : [y, x];
    return shorter.length >= 4 && longer.includes(shorter) && shorter.length / longer.length >= 0.6;
  }

  // Gather every element any part of the locator points at, then pick the one that
  // agrees with the most of it. A stale or generated id, or a shifted CSS path, can
  // then no longer pull in a different control on its own.
  function resolve(target, { hidden = false } = {}) {
    if (!target) return null;
    const doc = frameDoc(target.frames || []);
    if (!doc) return null;
    const scopes = roots(doc);
    const candidates = new Set();
    // File inputs are usually hidden behind a styled button; an upload may target one.
    const add = nodes => { for (const node of nodes) if (hidden || visible(node)) candidates.add(node); };
    if (target.testid) {
      const value = esc(target.testid);
      add(queryAll(`[data-testid=${value}],[data-test=${value}],[data-qa=${value}]`, scopes));
    }
    if (target.id) add(queryAll("#" + esc(target.id), scopes));
    const cssMatches = new Set(target.css ? queryCss(target.css, doc) : []);
    add(cssMatches);
    if (target.name || target.ariaLabel || target.text) {
      add(queryAll(interactive + ",form,[role]", scopes).filter(node =>
        similar(ariaOf(node), target.ariaLabel) || similar(nameOf(node), target.name) || similar(textOf(node), target.text)));
    }
    let best = null;
    let second = -1;
    for (const node of candidates) {
      // A positional selector cannot identify a record once its row is gone: the
      // candidate must sit in the same record (older recordings: the same row text).
      if (target.row ? rowKeyOf(node) !== target.row : target.context && contextOf(node) !== target.context) continue;
      let score = 0;
      let semantic = 0;
      let semanticAsked = 0;
      const field = (expected, actual, exact, loose) => {
        if (!expected) return;
        semanticAsked++;
        if (expected === actual) { score += exact; semantic++; } else if (similar(expected, actual)) { score += loose; semantic++; }
      };
      if (target.testid) {
        semanticAsked++;
        if (["data-testid", "data-test", "data-qa"].some(attr => node.getAttribute(attr) === target.testid)) { score += 4; semantic++; }
      }
      field(target.ariaLabel, ariaOf(node), 3, 1.5);
      field(target.name, nameOf(node), 3, 1.5);
      field(target.text, textOf(node), 2, 1);
      const stableId = target.id && !generatedId(target.id) && node.id === target.id;
      if (target.id && node.id === target.id) score += stableId ? 2.5 : 0.5;
      if (target.role && roleOf(node) === target.role) score += 1;
      if (cssMatches.has(node)) score += 1;
      // Two rows of the same record name: prefer the one that also reads the same.
      if (target.context && contextOf(node) === target.context) score += 2;
      // When the recording described the control in words, at least one of them
      // must still fit; otherwise this is probably another control.
      if (semanticAsked && !semantic && !stableId) continue;
      if (!best || score > best.score) {
        second = best ? best.score : second;
        best = { node, score };
      } else if (score > second) second = score;
    }
    // Two equally good matches: refuse to guess, let the repair step decide.
    return best && best.score > second ? best.node : null;
  }

  // The target may simply not be loaded yet (infinite feeds, lazy lists): scroll the
  // page, or its biggest scrolling panel, one screen further. Returns whether
  // anything moved.
  function loadMore() {
    const panels = [document.scrollingElement, ...queryAll("*").filter(el => {
      const style = styleOf(el);
      return /(auto|scroll)/.test(style.overflowY) && el.scrollHeight > el.clientHeight + 20 && el.clientHeight > 100;
    }).sort((a, b) => b.clientHeight - a.clientHeight).slice(0, 1)].filter(Boolean);
    let moved = false;
    for (const panel of panels) {
      const before = panel.scrollTop;
      const atBottom = before + panel.clientHeight >= panel.scrollHeight - 2;
      // Already at the bottom: lazy lists load when their "more" marker comes into
      // view, so move away and come back, as a person would.
      panel.scrollTop = atBottom ? before - panel.clientHeight : before + Math.max(200, panel.clientHeight * 0.9);
      moved ||= panel.scrollTop !== before;
    }
    return moved;
  }

  function inputEvent(el, data) {
    el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true, inputType: "insertText", data }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function opensAnotherContext(el, target) {
    const effective = target || el.ownerDocument.querySelector("base[target]")?.target;
    return effective && effective.toLowerCase() !== "_self";
  }

  function deepElementFromPoint(doc, x, y) {
    let hit = doc.elementFromPoint(x, y);
    while (hit?.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    return hit;
  }

  // Bring the control into view and make sure nothing (a banner, a modal) sits on
  // top of it, as a person would before clicking. Styled checkboxes and radios hide
  // the real input under their label; allow clicks on those labels too.
  function reach(el) {
    el.scrollIntoView({ block: "center", inline: "center" });
    const rect = el.getBoundingClientRect();
    const x = rect.left + rect.width / 2;
    const y = rect.top + rect.height / 2;
    const hit = deepElementFromPoint(el.ownerDocument, x, y);
    const ownLabelHit = hit && Array.from(el.labels || []).some(label => composedContains(label, hit));
    if (hit && !ownLabelHit && !composedContains(el, hit) && !composedContains(hit, el)) return null;
    let frameX = x, frameY = y;
    for (let frame = el.ownerDocument.defaultView.frameElement; frame; frame = frame.ownerDocument.defaultView.frameElement) {
      const box = frame.getBoundingClientRect();
      frameX += box.left + frame.clientLeft;
      frameY += box.top + frame.clientTop;
      if (deepElementFromPoint(frame.ownerDocument, frameX, frameY) !== frame) return null;
    }
    return { x, y, top: { x: frameX, y: frameY } };
  }

  // The nearest enclosing element that is shown: the part of a hover menu to point at.
  function visibleAncestor(el) {
    for (let node = el.parentElement; node && node !== node.ownerDocument.body; node = node.parentElement) {
      const box = node.getBoundingClientRect();
      if (box.width > 0 && box.height > 0 && node.checkVisibility?.({ visibilityProperty: true }) !== false) return node;
    }
    return null;
  }

  // An element's center in the tab's top-level viewport (through same-origin frames).
  function screenCenter(el) {
    el.scrollIntoView({ block: "center", inline: "nearest" });
    const box = el.getBoundingClientRect();
    let x = box.left + Math.min(box.width / 2, 40), y = box.top + box.height / 2;
    for (let frame = el.ownerDocument.defaultView.frameElement; frame; frame = frame.ownerDocument.defaultView.frameElement) {
      const f = frame.getBoundingClientRect();
      x += f.left + frame.clientLeft;
      y += f.top + frame.clientTop;
    }
    return { x, y };
  }

  // A full pointer sequence, not just `click()`: many menus and widgets open on
  // pointerdown or mousedown and ignore a bare click event.
  function pointerClick(el, point) {
    const view = el.ownerDocument.defaultView;
    const base = { bubbles: true, cancelable: true, composed: true, clientX: point.x, clientY: point.y, view };
    const down = { ...base, button: 0, buttons: 1 };
    const up = { ...base, button: 0, buttons: 0 };
    el.dispatchEvent(new view.PointerEvent("pointerover", base));
    el.dispatchEvent(new view.MouseEvent("mouseover", base));
    el.dispatchEvent(new view.PointerEvent("pointerdown", { ...down, pointerType: "mouse", isPrimary: true }));
    el.dispatchEvent(new view.MouseEvent("mousedown", down));
    if (el.isConnected && typeof el.focus === "function") el.focus({ preventScroll: true });
    el.dispatchEvent(new view.PointerEvent("pointerup", { ...up, pointerType: "mouse", isPrimary: true }));
    el.dispatchEvent(new view.MouseEvent("mouseup", up));
    if (el.isConnected) el.click();
  }

  function pressKey(el, key) {
    if (typeof el.focus === "function") el.focus({ preventScroll: true });
    const view = el.ownerDocument.defaultView;
    const init = { key, code: key, bubbles: true, cancelable: true, composed: true, view };
    const fire = type => {
      const event = new view.KeyboardEvent(type, init);
      // Older handlers still read keyCode/which, which a constructed event leaves at 0.
      for (const prop of ["keyCode", "which"]) Object.defineProperty(event, prop, { get: () => 13 });
      return el.dispatchEvent(event);
    };
    if (fire("keydown")) fire("keypress");
    fire("keyup");
  }

  // The control found now reads differently from the demonstration (a redesign, or
  // another control behind a stable id). Fairy then asks whether it is still the same
  // action, and whether it now needs the user's approval.
  function labelChanged(target, el) {
    const recorded = [target?.name, target?.text, target?.ariaLabel].filter(Boolean);
    if (!recorded.length) return false;
    const now = [nameOf(el), textOf(el), ariaOf(el)].filter(Boolean);
    return !recorded.some(was => now.some(is => similar(was, is)));
  }

  const loginVisible = () => [document, ...frameDocs()].some(doc => queryAll("input", roots(doc)).some(el => sensitive(el) && visible(el)));

  // Act, answering any native dialog the action opens the way the demonstration did.
  // A confirm the demonstration never saw is declined and reported: the page may be
  // asking something new, and saying yes blindly is not safe.
  function armDialogs(step) {
    const root = document.documentElement;
    root.dataset.fairyAnswer = step.dialog === true ? "accept" : "dismiss";
    delete root.dataset.fairySeen;
  }

  function withDialogs(step, act) {
    armDialogs(step);
    return dialogOutcome(step, act());
  }

  // What the page asked in a dialog during the action, and whether that is acceptable.
  function dialogOutcome(step, result) {
    const root = document.documentElement;
    const seen = root.dataset.fairySeen && JSON.parse(root.dataset.fairySeen);
    delete root.dataset.fairySeen;
    root.dataset.fairyAnswer = "dismiss";
    if (seen?.type === "prompt") {
      return { error: `网页需要手动输入「${short(seen.message, 80)}」。请在保留的标签页中重新触发并填写。` };
    }
    if (seen && seen.type !== "alert" && step.dialog === undefined) {
      return { error: `网页弹出了示范时没有出现的确认框「${short(seen.message, 80)}」，已自动取消。请确认网站流程后重新示范。` };
    }
    return result;
  }

  // Put the files Fairy sent into the page: on the file input itself, or as a drop on
  // the area the user dropped files onto.
  function upload(step) {
    const el = resolve(step.locator, { hidden: !step.drop });
    if (!el) {
      if (loginVisible()) return { error: "网站要求重新登录", code: "login_required" };
      return { error: "找不到上传位置", code: "locator_missing", scrolled: loadMore() };
    }
    const view = el.ownerDocument.defaultView;
    const files = (step.files || []).map(file => {
      const binary = atob(file.data);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
      return new view.File([bytes], file.name, { type: file.type || "" });
    });
    if (!files.length) return { error: "没有要上传的文件" };
    const transfer = new view.DataTransfer();
    for (const file of files) transfer.items.add(file);
    if (step.drop) {
      if (!reach(el)) return { error: "上传区域被其他内容遮挡", code: "not_ready" };
      for (const type of ["dragenter", "dragover", "drop"]) {
        el.dispatchEvent(new view.DragEvent(type, { bubbles: true, cancelable: true, composed: true, dataTransfer: transfer }));
      }
      return { ok: true };
    }
    if (!el.matches(fileInput)) return { error: "目标不是文件上传框" };
    if (!el.multiple && files.length > 1) return { error: "这个上传框一次只能上传一个文件" };
    el.files = transfer.files;
    el.dispatchEvent(new view.Event("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new view.Event("change", { bubbles: true }));
    return { ok: true };
  }

  function step(message) {
    if (message.step.op === "upload") return upload(message.step);
    const { step } = message;
    if (step.loginReady && loginVisible()) {
      return { ok: false, login: true };
    }
    if (step.op === "wait_for" && !step.locator) return { ok: document.readyState === "complete" };
    const el = step.op === "extract" && !step.locator ? document.body : resolve(step.locator);
    if (!el && message.trusted && step.op === "click") {
      // Present but hidden: often an item of a menu that opens on hover.
      const hidden = resolve(step.locator, { hidden: true });
      const shown = hidden && visibleAncestor(hidden);
      if (shown) return { code: "hover_needed", point: screenCenter(shown) };
    }
    if (!el || (step.op !== "extract" && el.matches(":disabled,[aria-disabled=true]"))) {
      // A login form instead of the expected page: the session ran out mid-run.
      if (!el && loginVisible()) return { error: "网站要求重新登录", code: "login_required" };
      const scrolled = !el && ["click", "fill", "select", "press"].includes(step.op) && loadMore();
      return { error: "找不到可用的目标元素", code: "locator_missing", scrolled };
    }
    if (sensitive(el) || (["click", "submit"].includes(step.op) && sensitiveControl(el) && (submits(el) || step.op === "submit"))) {
      return { error: "该步骤涉及敏感字段，请通过登录等待步骤由浏览器或用户处理" };
    }
    if (["click", "press", "submit"].includes(step.op) && !step.labelAccepted && labelChanged(step.locator, el)) {
      return { error: "目标上的文字和示范时不同", code: "label_changed", label: ownLabel(el) || actionLabel(el) };
    }
    switch (step.op) {
      case "wait_for": {
        // A picker field must show what it showed in the demonstration (or what the
        // run asked for); otherwise stop before anything is submitted with it.
        if (step.value === undefined || step.value === null) return { ok: true };
        const want = String(step.value).trim(), now = String(el.value ?? el.textContent ?? "").trim();
        if (now === want) return { ok: true };
        return { code: "not_ready", error: `「${ownLabel(el) || "字段"}」现在是「${now}」，不是要求的「${want}」，为避免提交错误的值已停止` };
      }
      case "click": {
        const point = reach(el);
        if (!point) return { error: "目标元素被其他内容遮挡", code: "not_ready" };
        const link = el.closest("a[href]");
        const target = link?.target || el.ownerDocument.querySelector("base[target]")?.target;
        if (link && !step.frames && target && target.toLowerCase() !== "_self" && !link.hasAttribute("download")) {
          return { navigateInTab: link.href };
        }
        if (submits(el) && opensAnotherContext(el, el.getAttribute("formtarget") || associatedForm(el).target)) {
          return { error: "该表单会打开另一个浏览上下文" };
        }
        if (typeof el.click !== "function") return { error: "此元素无法点击" };
        // Real input: Fairy clicks at this point with the actual mouse; the answer to
        // any dialog the click raises is set now and checked afterwards (dialog_result).
        if (message.trusted) {
          armDialogs(step);
          return { realClick: point.top };
        }
        return withDialogs(step, () => { pointerClick(el, point); return { ok: true }; });
      }
      case "press": {
        if (step.key !== "Enter") return { error: "不支持的按键" };
        if (!reach(el)) return { error: "目标元素被其他内容遮挡", code: "not_ready" };
        return withDialogs(step, () => { pressKey(el, step.key); return { ok: true }; });
      }
      case "submit":
        if (tag(el) !== "FORM") return { error: "目标元素不是表单" };
        if (opensAnotherContext(el, el.target)) return { error: "该表单会打开另一个浏览上下文" };
        return withDialogs(step, () => { HTMLFormElement.prototype.requestSubmit.call(el); return { ok: true }; });
      case "fill": {
        if (el.matches('input[type="file"],input[type="hidden"],input[type="checkbox"],input[type="radio"],[readonly]')) return { error: "此字段无法填写" };
        const proto = tag(el) === "INPUT" ? HTMLInputElement.prototype : tag(el) === "TEXTAREA" ? HTMLTextAreaElement.prototype : null;
        el.scrollIntoView({ block: "center" });
        if (typeof el.focus === "function") el.focus({ preventScroll: true });
        if (proto) {
          Object.getOwnPropertyDescriptor(proto, "value").set.call(el, step.value);
          inputEvent(el, step.value);
        } else if (el.matches(editable)) {
          // Rich editors keep their own model and only follow real editing commands.
          const doc = el.ownerDocument;
          const range = doc.createRange();
          range.selectNodeContents(el);
          const selection = doc.getSelection();
          selection.removeAllRanges();
          selection.addRange(range);
          // Editors built on beforeinput (Lexical, Slate...) apply the edit to their
          // model and cancel the event; editing commands never send beforeinput.
          const before = new doc.defaultView.InputEvent("beforeinput", { bubbles: true, cancelable: true, composed: true,
            inputType: step.value ? "insertText" : "deleteContentBackward", data: step.value || null });
          if (el.dispatchEvent(before)) {
            const inserted = step.value ? doc.execCommand("insertText", false, step.value) : doc.execCommand("delete");
            const firstLine = step.value.split("\n")[0].trim().slice(0, 50);
            if (!inserted || !(el.innerText ?? el.textContent).includes(firstLine)) {
              el.textContent = step.value;
              inputEvent(el, step.value);
            }
          }
        } else return { error: "目标元素不是输入框" };
        return { ok: true };
      }
      case "select": {
        if (tag(el) !== "SELECT") return { error: "目标元素不是选项列表" };
        const values = [].concat(step.value);
        if (!values.length && !el.multiple || values.some(value => !Array.from(el.options).some(option => option.value === value))) {
          return { error: "找不到要选择的选项" };
        }
        if (el.multiple) {
          const set = Object.getOwnPropertyDescriptor(HTMLOptionElement.prototype, "selected").set;
          for (const option of el.options) set.call(option, values.includes(option.value));
        } else Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set.call(el, values[0]);
        el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        el.dispatchEvent(new Event("change", { bubbles: true }));
        return { ok: true };
      }
      case "extract": {
        if (step.format === "table") {
          const rows = Array.from(el.querySelectorAll("tr")).slice(0, 100);
          return { ok: true, output: rows.map(row => Array.from(row.cells).slice(0, 20).map(cell => short(cell.innerText, 100))) };
        }
        if (step.format === "links") {
          const links = el.matches("a[href]") ? [el] : Array.from(el.querySelectorAll("a[href]"));
          return { ok: true, output: links.slice(0, 50).filter(link => /^https?:/.test(link.href))
            .map(link => ({ text: textOf(link), url: link.href.slice(0, 1000) })) };
        }
        return { ok: true, output: short(el.innerText, 12000) };
      }
      default:
        return { error: "未知的工作流步骤" };
    }
  }

  chrome.runtime.onMessage.addListener((message, sender, reply) => {
    if (sender.id !== chrome.runtime.id) return;
    if (message.type === "start_record") startRecording(message.recordingId, message.count, !!message.frame);
    else if (message.type === "stop_record") stopRecording();
    // Hand the page back to the user whatever its address is now (a single-page app
    // may have changed it since the last step).
    else if (message.type === "end_run") dialogMode(null);
    else if (!message.expectedUrl || message.expectedUrl !== location.href) return reply({ error: "目标网页已更改", code: "page_changed" });
    else if (message.type === "dialog_result") {
      return reply(dialogOutcome(message.step, { ok: true }));
    } else if (message.type === "run_step") {
      // During a run, dialogs never block the page and leaving it is never held up.
      dialogMode("replay");
      try { return reply(step(message)); } catch { return reply({ error: "网页拒绝执行该操作" }); }
    } else if (message.type === "settle") {
      // Resolve once the DOM has been quiet for `ms`, or after `max` at the latest.
      const quiet = Math.min(message.ms ?? 400, 2000);
      const deadline = Date.now() + Math.min(message.max ?? 3000, 10000);
      let last = Date.now();
      const observer = new MutationObserver(() => { last = Date.now(); });
      observer.observe(document.documentElement, { childList: true, subtree: true, characterData: true, attributes: true });
      const check = () => {
        if (Date.now() - last >= quiet || Date.now() >= deadline) {
          observer.disconnect();
          reply({ ok: true });
        } else setTimeout(check, 100);
      };
      setTimeout(check, Math.min(quiet, 200));
      return true;
    } else if (message.type === "probe") {
      return reply({ login: loginVisible(), ready: document.readyState === "complete" });
    } else if (message.type === "download_intent") {
      const el = resolve(message.locator);
      const link = el?.closest("a[href]");
      return reply({ url: link?.href });
    } else if (message.type === "dom_snapshot") {
      const elements = [document, ...frameDocs()].flatMap(doc => queryAll(interactive, roots(doc)))
        .filter(el => !sensitive(el) && visible(el)).slice(0, 150).map(locator);
      return reply({ elements, url: location.href, title: document.title });
    }
    reply({ ok: true });
  });
})();
