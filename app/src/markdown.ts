import MarkdownIt from "markdown-it";
import texmath from "markdown-it-texmath";
import katex from "katex";

export const md = new MarkdownIt({ linkify: true, breaks: true }).use(texmath, {
  engine: katex,
  delimiters: "dollars",
  katexOptions: { throwOnError: false },
});
// Model output can be steered by what it read (web pages, files, later email), so it
// must not make the panel load anything by itself: an image `![](https://x/?d=…)`
// would send data out the moment it renders. Images stay as plain text.
md.disable("image");

/** The host of an http(s) URL, or null. */
export const hostOf = (href: string) => {
  try {
    const u = new URL(href);
    return u.protocol === "http:" || u.protocol === "https:" ? u.host : null;
  } catch {
    return null;
  }
};

// Links: only http(s) and mailto are kept; each shows its real host after the text
// when the text does not already say it ("[官方通知](https://evil.example)" →
// "官方通知 (evil.example)"). Clicks open in the system browser (see `Markdown`).
md.core.ruler.push("link_host", (state) => {
  for (const block of state.tokens) {
    const ch = block.children;
    if (block.type !== "inline" || !ch) continue;
    for (let i = 0; i < ch.length; i++) {
      if (ch[i].type !== "link_open") continue;
      const href = String(ch[i].attrGet("href") ?? "");
      const host = hostOf(href);
      if (!host && !href.startsWith("mailto:")) {
        ch[i].attrSet("href", "#");
        ch[i].attrSet("data-blocked", "");
      }
      ch[i].attrSet("title", href);
      let j = i + 1;
      let text = "";
      while (j < ch.length && ch[j].type !== "link_close") text += ch[j++].content;
      if (host && j < ch.length && !text.toLowerCase().includes(host.toLowerCase())) {
        const t = new state.Token("html_inline", "", 0);
        t.content = `<span class="link-host"> (${md.utils.escapeHtml(host)})</span>`;
        ch.splice(j, 0, t);
      }
    }
  }
});
