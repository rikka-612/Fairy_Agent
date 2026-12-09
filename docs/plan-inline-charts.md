# 实现计划：Fairy 回复内画图（函数图 / 示意图）

## 目标
模型在回复里输出特定代码块，前端把它渲染成图：
- ```` ```plot ````：函数图，模型给 JSON 描述，前端采样后画 SVG（第一优先）
- ```` ```svg ````：任意示意图，模型直接写 SVG，前端清洗后内联显示
- ```` ```mermaid ````：流程图、时序图（可选，第三阶段）

不做交互式 HTML/JS 组件。

## 现状（务必先读）
- `app/src/markdown.ts`：markdown-it 实例 `md`，挂了 KaTeX（texmath）。**刻意禁用了图片**，因为模型输出可能受网页、邮件内容操控，渲染时不能发起任何网络请求。新功能必须遵守同样的原则：**渲染出来的东西不能加载任何外部资源，也不能执行脚本**。
- `app/src/App.tsx:198`：`<div className="md" dangerouslySetInnerHTML={{ __html: md.render(text) }} />`，流式输出时每来一段文本就整段重新渲染一次。
- markdown-it 的 `html` 选项保持默认的 false，不要打开。
- system prompt：`app/src-tauri/src/session.rs` 里的 `SYSTEM_PROMPT`，以及 `app/src-tauri/src/fairy.rs` 里的 `system_prompt()`（约第 1025 行）。两处都要加画图说明。

## 第一阶段：`plot` 函数图

### 1. 格式（写进 system prompt，也作为解析规范）
```json
{
  "title": "可选",
  "x": [-10, 10],
  "y": [-2, 2],
  "functions": [
    { "expr": "sin(x)/x", "label": "sinc" },
    { "expr": "x^2/10", "label": "抛物线" }
  ],
  "points": [ { "x": 0, "y": 1, "label": "极大值" } ]
}
```
- `y` 可省略，省略时根据采样值自动确定范围，并裁掉离群值（取 2%–98% 分位数再留一点边距）。
- 可选：`{"param": ["cos(t)", "sin(t)"], "t": [0, 6.283]}` 画参数曲线。
- 函数最多 6 条，每条采样约 400 个点。

### 2. 表达式求值：新建 `app/src/plot/expr.ts`
- **禁止用 `eval` 或 `new Function`。** 自己写一个小的递归下降解析器，词法单元只有：数字、`x`、`t`、`pi`、`e`、`+ - * / ^`、括号，以及白名单函数：`sin cos tan asin acos atan sinh cosh tanh exp ln log sqrt abs floor ceil sign min max`。
- 支持一元负号和 `2x` 这种隐式乘法；`^` 是右结合的。
- 先编译成闭包 `(x:number)=>number`，再拿去采样。
- 解析失败时抛出带位置信息的错误。

### 3. 渲染：新建 `app/src/plot/render.ts`，导出 `renderPlot(json: string): string`，返回 SVG 字符串
- 固定 viewBox，比如 `0 0 480 300`，宽度 100% 自适应。
- 坐标轴、刻度用"nice numbers"算法（1/2/5×10ⁿ），每轴约 5–8 个刻度；落在范围内时画出 x=0、y=0 轴。
- 采样遇到 NaN、±Infinity 或相邻点跳变过大（超过 y 范围的 0.5 倍，比如 tan 的渐近线）就断开折线，开始新的一段 `<path>`。
- 每条曲线从调色板取一个颜色（用 CSS 变量，保证深色/浅色主题下都清楚），有 label 时画图例。
- 所有文本用 `md.utils.escapeHtml` 转义。
- JSON 解析失败或表达式出错时，返回一个错误框 `<div class="plot-error">` 加上原始代码，不能抛异常导致整条消息渲染失败。

### 4. 接入 markdown-it（改 `markdown.ts`）
覆写 fence 规则：
```ts
const defaultFence = md.renderer.rules.fence!;
md.renderer.rules.fence = (tokens, idx, opts, env, self) => {
  const t = tokens[idx];
  const lang = t.info.trim().split(/\s+/)[0];
  if (lang === "plot") return wrapFigure(renderPlot(t.content), t.content);
  if (lang === "svg") return wrapFigure(sanitizeSvg(t.content), t.content);
  return defaultFence(tokens, idx, opts, env, self);
};
```
- **流式输出时的处理**：代码块还没闭合时内容是不完整的。判断方法：看 `t.map` 的结束行是否已经到了源文本末尾，并且源文本末尾没有闭合的 ```` ``` ````。未闭合时显示占位 `<div class="figure pending">正在画图…</div>`，不要去解析。也可以改成：`App.tsx` 在流式进行中时通过 `env` 传 `{streaming:true}`，由 fence 规则判断最后一个块是否完整。
- 可以对 `content` 做一层缓存（`Map<string,string>`，上限约 50 条），避免流式重渲染时重复采样。
- `wrapFigure`：外层用 `<figure class="chart">`，右上角放一个小按钮可以切换"查看源码"（用 `<details>` 就够了，不需要 JS）。

### 5. 样式：在现有 CSS 里加 `.chart`、`.plot-error`、`.figure.pending`；SVG 的线条和文字颜色都用 `currentColor` 或 CSS 变量。

## 第二阶段：`svg` 示意图

### `app/src/plot/sanitize.ts` → `sanitizeSvg(src: string): string`
- 用 `DOMParser` 按 `image/svg+xml` 解析；如果根节点不是 `<svg>`，或者有 `parsererror`，就返回错误框。
- **元素白名单**：`svg g path rect circle ellipse line polyline polygon text tspan defs marker linearGradient radialGradient stop title desc clipPath`。其他元素一律删除，尤其是 `script foreignObject image use a style iframe animate set`。
- **属性白名单**：几何和样式类属性（`d x y x1 y1 x2 y2 cx cy r rx ry width height points viewBox transform fill stroke stroke-width stroke-dasharray opacity fill-opacity stroke-opacity font-size font-family text-anchor dominant-baseline marker-start marker-end marker-mid id offset stop-color gradientUnits refX refY orient markerWidth markerHeight preserveAspectRatio class`）。
  - 删掉所有 `on*` 属性、`href`/`xlink:href`、`style`。
  - 任何属性值中含 `url(` 的，只允许 `url(#本地id)` 这种形式。
- 强制宽度自适应：去掉根节点的 `width`/`height`；没有 viewBox 的话用原来的 width/height 补一个。
- 为避免多张图之间 id 冲突，给所有 id 和 `url(#…)` 引用加一个每张图唯一的前缀。
- 用 `XMLSerializer` 序列化后返回。

## 第三阶段（可选）：`mermaid`
- `mermaid` 包很大，要用 `import()` 动态加载，只有遇到 mermaid 块时才加载。
- fence 规则先输出 `<div class="mermaid-pending" data-src="(转义后的源码)">`，再在 `App.tsx` 的 `Markdown` 组件里用 `useEffect` 找到这些节点，调用 `mermaid.render()` 渲染。
- 设置 `securityLevel: "strict"`；产出的 SVG 同样要过一遍 `sanitizeSvg`。

## system prompt 增补（两处都加，内容保持一致）
大意：
> 需要展示函数图像时，输出 ```plot 代码块，内容为 JSON（格式：…给一个最小例子…），不要自己计算坐标点。需要示意图时可以输出 ```svg 代码块，只用基本图形和文字，不引用外部资源、不写脚本、不用 style 属性，配色尽量少，并设置 viewBox。只在图比文字更清楚时才画图，每条回复最多画 2–3 张。

## 测试
- `expr.ts` 单元测试（如果项目没有测试框架，加 vitest）：运算优先级、隐式乘法、一元负号、`^` 右结合、白名单之外的标识符报错、`constructor`/`__proto__` 之类的输入报错。
- `sanitize.ts` 测试：`<script>`、`onload=`、`<image href=http…>`、`<foreignObject>`、`style="background:url(http…)"`、`<use href="http…">` 都会被清除；正常的箭头 marker 保留，引用的 id 也正确加上了前缀。
- 手动验证：`pnpm tauri dev`，分别让模型画 `tan(x)`（渐近线断开）、`sin(x)/x`、参数曲线圆、一张流程示意图；看流式输出过程中会不会闪出错误框；分别在深色和浅色主题下检查。
- 回归：普通代码块、KaTeX 公式、链接的 host 提示都不受影响。

## 验收标准
- 三种块都能正确渲染；坏输入只影响这一张图，显示错误框，不影响整条消息。
- 渲染过程中没有任何网络请求（打开 devtools 的 Network 面板确认），也没有脚本执行。
- 依赖：第一、二阶段零新增依赖；第三阶段只加 `mermaid`，并且是懒加载。
