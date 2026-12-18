# 数据放在哪

- **app 数据目录**：macOS 是 `~/Library/Application Support/com.rikka.agent/`，Windows 是 `%APPDATA%\com.rikka.agent\`。
  - `rikka.db`：SQLite 数据库，存对话、主对话、记忆卡片、检索索引、各种状态（任务、日程、缺口记录、监听的文件夹…）。
  - `memory/profile.md`：用户档案，可以手改。
  - `user-tools/`：自制工具，每个一个文件夹，包含 tool.json 和脚本。
  - `models/` 存放向量模型和可选的离线语音模型。配置豆包语音后会跳过离线语音模型的下载。
  - `chatgpt.json`：ChatGPT 登录凭据，只有本人可读。
  - Codex 任务有自己独立的 CODEX_HOME，skill 也装在那里。
- **app 配置目录**：`config.json`（设置）。
- **日志**：app 日志目录下的 `agent.log`。排查问题时可以派任务去读。
- **钥匙串**：邮箱密码、微信 token、QQ 密钥、MCP 密钥都存在系统钥匙串里，不在文件里。
- **用户可见的输出**：截图、二维码、标注图在「图片/Fairy」，录屏在「影片/Fairy」。
