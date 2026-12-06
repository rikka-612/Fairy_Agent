(() => {
  if (globalThis.fairyWorkflowInstalled) return;
  globalThis.fairyWorkflowInstalled = true;

  const sensitive = element => element.matches?.(
    'input[type="password" i], [autocomplete*="password" i], [autocomplete*="cc-" i], [autocomplete~="one-time-code" i]'
  );
  const loginField = element => element.matches?.(
    'input[type="password" i], [autocomplete*="password" i], [autocomplete~="one-time-code" i]'
  );
  const visible = element => element.getClientRects().length > 0 && getComputedStyle(element).visibility === "visible";
  const short = (value, limit = 160) => (value || "").replace(/\s+/g, " ").trim().slice(0, limit);
  const textOf = element => short(element.innerText);
  const interactive = 'a[href],button,input,select,textarea,summary,[role],[contenteditable="true"]';
  const esc = CSS.escape;
  const roleOf = el => el.getAttribute("role") || ({
    A: "link", BUTTON: "button", SELECT: "combobox", TEXTAREA: "textbox",
    INPUT: ({ checkbox: "checkbox", radio: "radio", submit: "button", button: "button", reset: "button" })[el.type] || "textbox",
    FORM: "form",
  })[el.tagName];
  const ariaOf = el => short(el.getAttribute("aria-label"));
  const nameOf = el => {
    const referenced = (el.getAttribute("aria-labelledby") || "").split(/\s+/)
      .map(id => el.getRootNode().getElementById?.(id)).filter(Boolean).map(textOf).join(" ");
    return ariaOf(el) || short(referenced) || short(Array.from(el.labels || [], textOf).join(" ")) || textOf(el);
  };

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
    return path.join(" > ");
  }

  function locator(el) {
    const testid = ["data-testid", "data-test", "data-qa"].map(attr => el.getAttribute(attr)).find(Boolean);
    return Object.fromEntries(Object.entries({
      role: roleOf(el), name: nameOf(el), testid: short(testid), id: short(el.id),
      ariaLabel: ariaOf(el), text: textOf(el), css: cssPath(el),
    }).filter(([, value]) => value));
  }

  let recording = null;
  let host;
  let count;
  let status;
  let pending;
  let lastInput;
  let lastSubmitControl;
  let loginMarked;

  function send(payload) {
    return chrome.runtime.sendMessage(payload).catch(() => null);
  }

  function emit(step) {
    if (!recording) return;
    count.textContent = ++recording.count;
    void send({ type: "record_event", recordingId: recording.id, step });
  }

  function flush() {
    if (!pending) return;
    const item = pending;
    pending = null;
    if (sensitive(item.el)) {
      emit({ op: "wait_for_login" });
      return;
    }
    const target = locator(item.el);
    const op = item.el instanceof HTMLSelectElement ? "select" : "fill";
    const value = op === "select" && item.el.multiple
      ? Array.from(item.el.selectedOptions, option => option.value)
      : item.el.matches("[contenteditable=true]") ? item.el.textContent : item.el.value;
    const id = crypto.randomUUID();
    emit({ id, op, locator: target, value: Array.isArray(value) ? value.slice(0, 50).map(v => v.slice(0, 4000)) : (value || "").slice(0, 4000) });
    lastInput = id;
  }

  function markLogin() {
    if (!loginMarked) {
      loginMarked = true;
      emit({ op: "wait_for_login" });
    }
  }

  const fieldSelector = 'input:not([type="button"]):not([type="submit"]):not([type="reset"]):not([type="hidden"]):not([type="checkbox"]):not([type="radio"]),select,textarea,[contenteditable="true"]';

  function recordInput(event) {
    if (!recording || !event.isTrusted) return;
    const el = event.composedPath()[0];
    if (!(el instanceof Element) || !el.matches(fieldSelector)) return;
    if (sensitive(el)) {
      flush();
      markLogin();
      lastInput = null;
      return;
    }
    if (pending?.el !== el) flush();
    pending = { el };
    if (event.type === "change") flush();
  }

  const risky = /(?:\b(?:save|submit|send|delete|remove|pay|purchase|checkout|publish|confirm|approve|transfer|upload|place order|create|update|apply changes)\b|保存|提交|发送|删除|移除|付款|支付|下单|发布|确认|批准|转账|上传|新建|更改)/i;
  const loginText = /(?:\b(?:sign[ -]?in|log[ -]?in|passkey|authenticate)\b|登录|登入|通行密钥)/i;

  function associatedForm(el) {
    return el.form || el.closest("form");
  }

  function submits(el) {
    return !!associatedForm(el) && el.matches('button[type="submit" i], input[type="submit" i], input[type="image" i], button:not([type])');
  }

  function sensitiveControl(el) {
    const form = associatedForm(el);
    return form && Array.from(form.elements).some(sensitive);
  }

  function actionLabel(el) {
    return short([nameOf(el), el.id, el.getAttribute("title"), el.getAttribute("data-testid"),
      el.matches('input[type="submit" i], input[type="button" i]') && !sensitive(el) ? el.value : ""].filter(Boolean).join(" "));
  }

  function recordClick(event) {
    if (!recording || !event.isTrusted) return;
    const path = event.composedPath();
    if (path.includes(host)) return;
    flush();
    let el = path.find(node => node instanceof Element && node.matches(interactive));
    if (!el && path[0] instanceof Element) el = path[0].closest("label") ? null : path[0];
    if (!el) return;
    if (sensitive(el) || (sensitiveControl(el) && submits(el)) || loginText.test(actionLabel(el))) {
      markLogin();
      return;
    }
    if (el.matches(fieldSelector) || el.matches("input[type=file]")) return;
    if (submits(el)) lastSubmitControl = { form: associatedForm(el), at: performance.now() };
    const anchor = el.closest("a[href]");
    emit({ id: crypto.randomUUID(), op: "click", locator: locator(el),
      risky: submits(el) || risky.test(actionLabel(el)), navigation: !!anchor || submits(el),
      expectDownload: !!anchor?.hasAttribute("download") });
  }

  function recordSubmit(event) {
    if (!recording || !event.isTrusted) return;
    flush();
    if (sensitiveControl(event.target)) {
      markLogin();
      return;
    }
    if (lastSubmitControl?.form === event.target && performance.now() - lastSubmitControl.at < 500) return;
    emit({ id: crypto.randomUUID(), op: "submit", locator: locator(event.target), risky: true, navigation: true });
  }

  document.addEventListener("input", recordInput, true);
  document.addEventListener("change", recordInput, true);
  document.addEventListener("click", recordClick, true);
  document.addEventListener("submit", recordSubmit, true);
  document.addEventListener("focusout", () => flush(), true);
  window.addEventListener("pagehide", () => flush(), true);

  function startRecording(id, initialCount) {
    if (recording?.id === id) return;
    stopRecording();
    recording = { id, count: initialCount };
    loginMarked = false;
    lastInput = null;
    lastSubmitControl = null;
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
    document.documentElement.append(host);
    if (Array.from(document.querySelectorAll("input")).some(el => loginField(el) && visible(el))) markLogin();
  }

  function stopRecording() {
    flush();
    recording = null;
    host?.remove();
    host = null;
  }

  function resolve(target) {
    if (!target) return null;
    const unique = nodes => {
      const matches = Array.from(nodes).filter(visible);
      return matches.length === 1 ? matches[0] : null;
    };
    const query = selector => {
      try { return unique(document.querySelectorAll(selector)); } catch { return null; }
    };
    if (target.testid) {
      const value = esc(target.testid);
      const el = query(`[data-testid=${value}],[data-test=${value}],[data-qa=${value}]`);
      if (el) return el;
    }
    if (target.id) {
      const el = query("#" + esc(target.id));
      if (el) return el;
    }
    if (target.role && target.name || target.ariaLabel) {
      const el = unique(Array.from(document.querySelectorAll(interactive + ",form")).filter(node =>
        target.ariaLabel && ariaOf(node) === target.ariaLabel || target.role === roleOf(node) && target.name === nameOf(node)));
      if (el) return el;
    }
    if (target.text) {
      const el = unique(Array.from(document.querySelectorAll(interactive)).filter(node => textOf(node) === target.text));
      if (el) return el;
    }
    return target.css ? query(target.css) : null;
  }

  const notifyInput = el => {
    el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };

  function opensAnotherContext(target) {
    const effective = target || document.querySelector("base[target]")?.target;
    return effective && effective.toLowerCase() !== "_self";
  }

  function step(message) {
    const { step, approved } = message;
    if (step.loginReady && Array.from(document.querySelectorAll("input")).some(el => sensitive(el) && visible(el))) {
      return { ok: false };
    }
    if (step.op === "wait_for" && !step.locator) return { ok: document.readyState === "complete" };
    const el = step.op === "extract" && !step.locator ? document.body : resolve(step.locator);
    if (!el || (step.op !== "extract" && el.matches(":disabled,[aria-disabled=true]"))) {
      return { error: "找不到可用的目标元素", code: "locator_missing" };
    }
    if (sensitive(el) || (["click", "submit"].includes(step.op) && sensitiveControl(el) && (submits(el) || step.op === "submit"))) {
      return { error: "该步骤涉及敏感字段，请通过登录等待步骤由浏览器或用户处理" };
    }
    if (!approved && (step.op === "submit" || step.op === "click" && (submits(el) || risky.test(actionLabel(el))))) {
      return { error: "此网页操作需要确认", code: "approval_required", label: actionLabel(el) };
    }
    switch (step.op) {
      case "wait_for":
        return { ok: true };
      case "click": {
        const link = el.closest("a[href]");
        const target = link?.target || document.querySelector("base[target]")?.target;
        if (link && target && target.toLowerCase() !== "_self" && !link.hasAttribute("download")) {
          return { navigateInTab: link.href };
        }
        if (submits(el) && opensAnotherContext(el.getAttribute("formtarget") || associatedForm(el).target)) {
          return { error: "该表单会打开另一个浏览上下文" };
        }
        if (typeof el.click !== "function") return { error: "此元素无法点击" };
        el.click();
        return { ok: true };
      }
      case "submit":
        if (!(el instanceof HTMLFormElement)) return { error: "目标元素不是表单" };
        if (opensAnotherContext(el.target)) return { error: "该表单会打开另一个浏览上下文" };
        HTMLFormElement.prototype.requestSubmit.call(el);
        return { ok: true };
      case "fill": {
        if (el.matches('input[type="file"],input[type="hidden"],input[type="checkbox"],input[type="radio"],[readonly]')) return { error: "此字段无法填写" };
        const proto = el instanceof HTMLInputElement ? HTMLInputElement.prototype : el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : null;
        if (proto) Object.getOwnPropertyDescriptor(proto, "value").set.call(el, step.value);
        else if (el.matches('[contenteditable="true"]')) el.textContent = step.value;
        else return { error: "目标元素不是输入框" };
        notifyInput(el);
        return { ok: true };
      }
      case "select": {
        if (!(el instanceof HTMLSelectElement)) return { error: "目标元素不是选项列表" };
        const values = [].concat(step.value);
        if (!values.length && !el.multiple || values.some(value => !Array.from(el.options).some(option => option.value === value))) {
          return { error: "找不到要选择的选项" };
        }
        if (el.multiple) {
          const set = Object.getOwnPropertyDescriptor(HTMLOptionElement.prototype, "selected").set;
          for (const option of el.options) set.call(option, values.includes(option.value));
        } else Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set.call(el, values[0]);
        notifyInput(el);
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
    if (message.type === "start_record") startRecording(message.recordingId, message.count);
    else if (message.type === "stop_record") stopRecording();
    else if (!message.expectedUrl || message.expectedUrl !== location.href) return reply({ error: "目标网页已更改", code: "page_changed" });
    else if (message.type === "run_step") {
      try { return reply(step(message)); } catch { return reply({ error: "网页拒绝执行该操作" }); }
    } else if (message.type === "download_intent") {
      const el = resolve(message.locator);
      const link = el?.closest("a[href]");
      return reply({ url: link?.href });
    } else if (message.type === "dom_snapshot") {
      const elements = Array.from(document.querySelectorAll(interactive))
        .filter(el => !sensitive(el) && visible(el)).slice(0, 100).map(locator);
      return reply({ elements });
    }
    reply({ ok: true });
  });
})();
