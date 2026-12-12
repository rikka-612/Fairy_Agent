import { after, before, describe, it } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

/**
 * Minimal strict XML DOMParser/XMLSerializer shim for Node test environments
 * without happy-dom/jsdom, so sanitizeSvg() runs end-to-end with zero extra deps.
 */
function installXmlShim() {
  if (typeof globalThis.DOMParser !== "undefined") return () => {};

  class TextNode {
    constructor(text) {
      this.nodeType = 3;
      this.textContent = text;
    }
  }

  class ElementNode {
    constructor(tagName) {
      this.nodeType = 1;
      this.tagName = tagName;
      this.localName = tagName.includes(":") ? tagName.split(":").pop() : tagName;
      this._attrs = new Map();
      this.childNodes = [];
    }
    get attributes() {
      return Array.from(this._attrs.entries()).map(([name, value]) => ({ name, value }));
    }
    getAttribute(name) {
      return this._attrs.has(name) ? this._attrs.get(name) : null;
    }
    setAttribute(name, value) {
      this._attrs.set(name, String(value));
    }
    removeAttribute(name) {
      this._attrs.delete(name);
    }
    removeChild(child) {
      const i = this.childNodes.indexOf(child);
      if (i >= 0) this.childNodes.splice(i, 1);
    }
  }

  class XmlDoc {
    constructor(root, hasError = false) {
      this.documentElement = root;
      this._hasError = hasError;
    }
    getElementsByTagName(name) {
      if (name === "parsererror") return this._hasError ? [new ElementNode("parsererror")] : [];
      const out = [];
      const walk = (n) => {
        if (!n || n.nodeType !== 1) return;
        if (n.tagName === name) out.push(n);
        for (const c of n.childNodes) walk(c);
      };
      walk(this.documentElement);
      return out;
    }
  }

  function parseXml(src) {
    const s = src.trim();
    let i = 0;
    const stack = [];
    let root = null;

    const fail = () => new XmlDoc(new ElementNode("parsererror"), true);

    while (i < s.length) {
      if (s[i] === "<") {
        if (s.startsWith("<!--", i)) {
          const end = s.indexOf("-->", i + 4);
          if (end < 0) return fail();
          i = end + 3;
          continue;
        }
        if (s.startsWith("</", i)) {
          const end = s.indexOf(">", i + 2);
          if (end < 0) return fail();
          const name = s.slice(i + 2, end).trim();
          const top = stack.pop();
          if (!top || top.tagName !== name) return fail();
          i = end + 1;
          continue;
        }
        const m = s.slice(i).match(/^<([A-Za-z_][\w:.-]*)((?:\s+[^<>]*?)?)(\/?)>/);
        if (!m) return fail();
        const [, tagName, rawAttrs, selfClosing] = m;
        const el = new ElementNode(tagName);
        const attrRe = /([A-Za-z_:][\w:.-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')/g;
        let am;
        while ((am = attrRe.exec(rawAttrs)) !== null) {
          el.setAttribute(am[1], am[2] ?? am[3] ?? "");
        }
        if (stack.length > 0) {
          stack[stack.length - 1].childNodes.push(el);
        } else {
          if (root) return fail();
          root = el;
        }
        if (!selfClosing) stack.push(el);
        i += m[0].length;
      } else {
        const next = s.indexOf("<", i);
        const text = next < 0 ? s.slice(i) : s.slice(i, next);
        if (stack.length > 0) {
          stack[stack.length - 1].childNodes.push(new TextNode(text));
        } else if (text.trim()) {
          return fail();
        }
        i = next < 0 ? s.length : next;
      }
    }
    if (stack.length !== 0 || !root) return fail();
    return new XmlDoc(root, false);
  }

  function serialize(node) {
    if (node.nodeType === 3) return node.textContent;
    const attrs = Array.from(node._attrs.entries())
      .map(([k, v]) => ` ${k}="${v.replace(/&/g, "&amp;").replace(/"/g, "&quot;")}"`)
      .join("");
    if (node.childNodes.length === 0) return `<${node.tagName}${attrs}/>`;
    return `<${node.tagName}${attrs}>${node.childNodes.map(serialize).join("")}</${node.tagName}>`;
  }

  globalThis.DOMParser = class {
    parseFromString(str) {
      return parseXml(str);
    }
  };
  globalThis.XMLSerializer = class {
    serializeToString(node) {
      return serialize(node);
    }
  };

  return () => {
    delete globalThis.DOMParser;
    delete globalThis.XMLSerializer;
  };
}

let server;
let sanitizeSvg;
let uninstallShim;

before(async () => {
  uninstallShim = installXmlShim();
  server = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)),
    server: { middlewareMode: true, hmr: false, ws: false },
    appType: "custom",
    logLevel: "error",
  });
  ({ sanitizeSvg } = await server.ssrLoadModule("/src/plot/sanitize.ts"));
});

after(async () => {
  await server?.close();
  uninstallShim?.();
});

describe("sanitizeSvg", () => {
  it("strips dangerous elements, handlers, style, and external URLs", () => {
    const dirty = `
      <svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" onload="alert(1)">
        <script>alert("xss")</script>
        <foreignObject width="100" height="50"><body xmlns="http://www.w3.org/1999/xhtml"><img src="https://evil.example/a.png"/></body></foreignObject>
        <image href="https://evil.example/leak.png" width="10" height="10" />
        <use href="https://evil.example/sprite.svg#a" />
        <a href="javascript:alert(1)"><rect x="0" y="0" width="10" height="10" /></a>
        <style>.x { background: url(https://evil.example/bg.png); }</style>
        <rect x="10" y="10" width="50" height="30" class="card" style="background:url(https://evil.example/s)" onclick="evil()" fill="currentColor" />
      </svg>
    `;
    const out = sanitizeSvg(dirty);
    assert.ok(!out.includes("<script"));
    assert.ok(!out.includes("onload"));
    assert.ok(!out.includes("onclick"));
    assert.ok(!out.includes("foreignObject"));
    assert.ok(!out.includes("<image"));
    assert.ok(!out.includes("<use"));
    assert.ok(!out.includes("<style"));
    assert.ok(!out.includes("style="));
    assert.ok(!out.includes('class="card"'), "classes outside the design system are dropped");
    assert.ok(/<svg[^>]*class="fig"/.test(out));
    assert.ok(!out.includes("evil.example"));
    assert.ok(!out.includes("javascript:"));
    assert.ok(out.includes("<rect"));
    assert.ok(out.includes('viewBox="0 0 200 100"'));
    // Sized by its viewBox (1:1), whatever width/height the model wrote.
    assert.ok(/<svg[^>]*\bwidth="200"/.test(out));
    assert.ok(/<svg[^>]*\bheight="100"/.test(out));
  });

  it("keeps design-system classes and filters the rest", () => {
    const out = sanitizeSvg(
      `<svg viewBox="0 0 480 80"><g class="c-blue evil"><rect class="box" x="16" y="16" width="80" height="40"/><text class="th x" x="56" y="36">A</text></g></svg>`,
    );
    assert.ok(out.includes('class="c-blue"'));
    assert.ok(out.includes('class="box"'));
    assert.ok(out.includes('class="th"'));
    assert.ok(!out.includes("evil"));
    assert.ok(!/class="[^"]*\bx\b/.test(out));
  });

  it("supplies the built-in arrowhead only when url(#arrow) is used and undefined", () => {
    const used = sanitizeSvg(`<svg viewBox="0 0 480 80"><line class="arr" x1="0" y1="0" x2="10" y2="0" marker-end="url(#arrow)"/></svg>`);
    const ref = used.match(/marker-end="url\(#([^)]+)\)"/)?.[1];
    assert.ok(ref && ref.endsWith("arrow"));
    assert.ok(used.includes(`<marker id="${ref}"`), "marker injected under the prefixed id");
    assert.ok(used.includes('class="arrowhead"'));
    const unused = sanitizeSvg(`<svg viewBox="0 0 480 80"><line x1="0" y1="0" x2="10" y2="0"/></svg>`);
    assert.ok(!unused.includes("<marker"));
  });

  it("preserves arrow markers and prefixes ids and url(#...) references uniquely", () => {
    const svg = `
      <svg viewBox="0 0 200 80">
        <defs>
          <marker id="arrow" markerWidth="8" markerHeight="8" refX="6" refY="4" orient="auto">
            <path d="M0,0 L8,4 L0,8 Z" fill="currentColor" />
          </marker>
        </defs>
        <line x1="10" y1="40" x2="180" y2="40" stroke="currentColor" stroke-width="2" marker-end="url(#arrow)" />
      </svg>
    `;
    const out1 = sanitizeSvg(svg);
    const out2 = sanitizeSvg(svg);

    const m1 = out1.match(/id="(svg\d+-arrow)"/);
    const m2 = out2.match(/id="(svg\d+-arrow)"/);
    assert.ok(m1, "first SVG should have prefixed arrow id");
    assert.ok(m2, "second SVG should have prefixed arrow id");
    assert.notEqual(m1[1], m2[1], "each SVG should get a unique id prefix");
    assert.ok(out1.includes(`marker-end="url(#${m1[1]})"`));
    assert.ok(out1.includes('xmlns="http://www.w3.org/2000/svg"'));
  });

  it("drops external url(...) inside presentation attributes", () => {
    const svg = `<svg viewBox="0 0 100 100"><rect x="0" y="0" width="50" height="50" fill="url(https://evil.example/g#1)" /></svg>`;
    const out = sanitizeSvg(svg);
    assert.ok(!out.includes("evil.example"));
    assert.ok(!out.includes("fill="));
  });

  it("returns error box for invalid XML or non-svg root", () => {
    assert.ok(sanitizeSvg("<div>not svg</div>").includes("plot-error"));
    assert.ok(sanitizeSvg("<svg><rect></svg>").includes("plot-error"));
  });
});
