# RikkaAgent 工作约定

每次完成用户要求的修改并做完相关验证后，自动在当前分支提交本次改动，无需等用户再说「提交」。只提交本次任务涉及的内容，保留用户的其他改动和暂存状态。除非用户另有要求，不推送到 GitHub。

提交后按 [.agents/rules/misaka-sync.md](.agents/rules/misaka-sync.md) 检查 misaka。在线时同步到本次提交，增量编译并在用户的 Windows 交互桌面启动最新版 Fairy。离线时保留本地提交，明确说明尚未部署，下次在线时一并同步。

真实场景测试默认在 Desktop（`desktop-5cs9sup`）的交互桌面进行。misaka 只做版本同步、增量编译、启动确认和用户要求的日志检查。不要在 misaka 上运行验收任务。
