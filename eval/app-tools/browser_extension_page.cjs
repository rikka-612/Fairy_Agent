const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const source = fs.readFileSync(path.join(__dirname, "../../browser-extension/background.js"), "utf8");
const title = "Fixture page";
const url = "https://example.test/";
const tab = { id: 14, windowId: 3, url, title };

function browser({ tabs = [tab, tab], allowed = true, pageURL = url } = {}) {
  const chrome = {};
  let reads = 0;
  for (const [, area, event] of source.matchAll(/chrome\.(\w+)\.(\w+)\.addListener/g)) {
    (chrome[area] ??= {})[event] = { addListener() {} };
  }
  chrome.storage = { local: { get: async () => ({}) } };
  chrome.alarms.create = async () => {};
  chrome.permissions.contains = async () => allowed;
  chrome.tabs.query = async () => [tabs.shift()];
  chrome.scripting = { executeScript: async ({ target, func, args }) => {
    assert.equal(target.tabId, 14);
    reads++;
    return [{ result: func(...args) }];
  } };
  const context = vm.createContext({
    URL, chrome, navigator: { userAgent: "Chrome" }, location: { href: pageURL },
    document: {
      title, baseURI: url, body: { innerText: "正文" },
      querySelectorAll: () => [
        { innerText: "详情", href: url + "details" },
        { innerText: "脚本", href: "javascript:void(0)" },
      ],
      images: [{ alt: "海报", currentSrc: url + "poster.png", naturalWidth: 640, naturalHeight: 480 }],
    },
  });
  vm.runInContext(source, context);
  return { read: () => context.command({ type: "read_observed_tab", title }), reads: () => reads };
}

test("reads page text, usable links and image metadata from the observed tab", async () => {
  const fixture = browser();
  const page = JSON.parse(JSON.stringify(await fixture.read()));
  assert.equal(page.text, "正文");
  assert.deepEqual(page.links, [{ label: "详情", url: url + "details" }]);
  assert.deepEqual(page.images, [{ alt: "海报", url: url + "poster.png", width: 640, height: 480 }]);
});

test("ignores the wrong tab and pages lacking existing site access", async () => {
  const wrong = browser({ tabs: [{ ...tab, title: "Private tab" }] });
  await assert.rejects(wrong.read(), /不一致/);
  assert.equal(wrong.reads(), 0);
  const denied = browser({ allowed: false });
  await assert.rejects(denied.read(), /无法读取/);
  assert.equal(denied.reads(), 0);
});

test("discards data if navigation or a tab switch races the read", async () => {
  await assert.rejects(browser({ pageURL: url + "next" }).read(), /已变化/);
  await assert.rejects(browser({ tabs: [tab, { ...tab, id: 15 }] }).read(), /已变化/);
});
