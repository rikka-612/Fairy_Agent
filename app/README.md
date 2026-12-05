# Tauri + React + Typescript

This template should help get you started developing with Tauri, React and Typescript in Vite.

## Recommended IDE Setup

- [VS Code](https://code.visualstudio.com/) + [Tauri](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)

## 兴趣巡检

兴趣巡检使用 DeepSeek 的独立网页搜索接口，复用应用的 DeepSeek API Key。官方地址支持带或不带 `/v1`。自定义 HTTPS 服务需要实现同一搜索接口，并在 `config.json` 中将 `scout_custom_search` 设为 `true`。未满足这些条件时，仍可维护关注清单。

搜索请求只包含关注主题和地区。成功返回结果的独立搜索按 DeepSeek 的规则计费，即使 Fairy 最后选择静默。通知中的来源链接来自该次搜索结果。 [DeepSeek 搜索与计费文档](https://api-docs.deepseek.com/guides/search/index.html#billing)
