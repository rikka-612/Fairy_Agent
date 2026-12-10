//! How to draw an inline diagram (```svg), shared by Fairy's main chat and the quick
//! ask. The look comes from the app (`App.css`, `.md figure.chart svg`): the model
//! places shapes and names a class; colours, type and dark mode are the app's.

/// The diagram part of a system prompt, as a literal for `concat!`.
macro_rules! figure_guide {
    () => {
        "画示意图（结构、流程、机制、对比）时输出 ```svg 代码块，用内置样式，不要自己配色：\
画布 viewBox=\"0 0 480 H\"：宽固定 480，内容放在 x=16 到 464；H = 最下面元素的底边 + 16，不留大片空白；不写 width、height。\
文字：每个 <text> 都带 class：th（14px 加粗，框标题）、t（14px 正文）、ts（12px 次要说明）；只用这两种字号，不写 font-size、fill、font-family。\
框内文字居中写 text-anchor=\"middle\" dominant-baseline=\"central\"，y 取这一行的中心。文字不会自动换行，太长就缩短，或用 <tspan x=\"…\" dy=\"1.3em\"> 手动换行。\
框：用 <g class=\"c-purple\"> 这样的组包住 <rect rx=\"6\"> 和它里面的文字，填充、描边、文字颜色和深色模式都由 class 决定，rect 不写 fill、stroke；不需要颜色的框用 class=\"box\"。\
色板：c-gray c-blue c-teal c-green c-amber c-coral c-pink c-purple c-red。颜色表示类别，不表示先后：同类同色，起止和普通步骤用 c-gray，一张图 2 到 3 种颜色；容器里套的区域换一个相近但不同的颜色。\
尺寸：中文字和全角标点（，。「」：）每个 14px 宽，英文和数字约 8px，先数清楚再定框宽；框宽 = 最长一行文字的宽度 + 32；单行框高 40，标题加一行说明的框高 52；框与框之间至少 24px；一行最多 4 个框，放不下就分两行或拆成两张图。\
连线：<line class=\"arr\" x1 y1 x2 y2 marker-end=\"url(#arrow)\"/>，箭头已经内置，不要自己写 defs 和 marker；要拐弯用 <path class=\"arr\" d=\"M… L… L…\" marker-end=\"url(#arrow)\"/>。连线从框的边上出发，停在目标框边外 4px，不能穿过别的框或文字。指向某处的虚线引线用 class=\"leader\"。\
讲某个东西怎么运作时，可以画成形象的示意（剖面、粒子、连线粗细表示强弱），形状可用 circle、ellipse、polygon、path；带文字的形状也要用 <g class=\"c-*\"> 把形状和文字包在一起（文字才会自动配高对比色），纯装饰形状才把 c-* 直接写在形状上；表示冷热、压力这类物理量时可以直接用十六进制颜色。\
图里不写大标题，说明尽量放进框里（框内说明不超过 8 个字），详细解释写在正文里；不用渐变、阴影、emoji，不引用外部资源，不写脚本和 style。\
例：<g class=\"c-purple\"><rect x=\"16\" y=\"16\" width=\"140\" height=\"52\" rx=\"6\"/><text class=\"th\" x=\"86\" y=\"34\" text-anchor=\"middle\" dominant-baseline=\"central\">编码器</text><text class=\"ts\" x=\"86\" y=\"52\" text-anchor=\"middle\" dominant-baseline=\"central\">把句子变成向量</text></g>"
    };
}

#[cfg(test)]
mod tests {
    /// Real replies to diagram-worthy questions, from Fairy's main-chat model and
    /// prompt, written as JSON for a look in the browser:
    /// `FIGURE_LIVE_CONFIG_DIR=<dir> FIGURE_LIVE_OUT=<file.json> cargo test --lib figure_samples_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn figure_samples_live() {
        use serde_json::json;
        let dir = std::path::PathBuf::from(std::env::var("FIGURE_LIVE_CONFIG_DIR").unwrap_or_default());
        let out = std::env::var("FIGURE_LIVE_OUT").expect("FIGURE_LIVE_OUT");
        let only = std::env::var("FIGURE_LIVE_ONLY").ok();
        let cfg = crate::config::Config::load(&dir);
        crate::llm::init_chatgpt(std::sync::Arc::new(crate::chatgpt::ChatGpt::load(&dir)));
        let questions = [
            "Transformer 的注意力机制是怎么工作的？画个图给我看看",
            "TCP 三次握手的流程画一下",
            "画一下一个典型的 Web 应用架构：浏览器、CDN、负载均衡、应用服务器、缓存、数据库",
            "光合作用大概是怎么回事？配个示意图",
            "Git 的 merge 和 rebase 有什么区别，画图对比一下",
            "解释一下 CPU 的多级缓存，画个图",
        ];
        let replies = tauri::async_runtime::block_on(async {
            let jobs = questions.iter().enumerate().filter(|(i, _)| only.as_deref().is_none_or(|o| o.split(',').any(|n| n.trim() == i.to_string()))).map(|(i, q)| {
                let cfg = &cfg;
                // One client each: a client keeps only its newest stream going.
                let llm = crate::llm::Llm::new(cfg);
                async move {
                    // FIGURE_LIVE_OLD: the instruction before the design system, for a before/after.
                    let rules = if std::env::var("FIGURE_LIVE_OLD").is_ok() {
                        crate::fairy::RULES.replace(figure_guide!(), "画几何/结构/流程等示意图时，输出 ```svg 代码块：必须写 viewBox，只用基本图形与文字，不引用外部资源、不写脚本、不用 style 属性，线条和文字优先用 currentColor 且不加不透明纯白底色以适配深浅色主题。")
                    } else {
                        crate::fairy::RULES.to_string()
                    };
                    let msgs = vec![json!({"role": "system", "content": rules}), json!({"role": "user", "content": q})];
                    let channel = tauri::ipc::Channel::new(|_| Ok(()));
                    let t = std::time::Instant::now();
                    let answer = match llm.stream_slot(cfg, crate::llm::Slot::Deep, &cfg.main_effort, msgs, None, &channel).await {
                        crate::llm::Outcome::Answer(a) => a,
                        crate::llm::Outcome::Tools { content, .. } => content,
                        _ => "(failed)".into(),
                    };
                    println!("{i}: {:.0}s, {} chars", t.elapsed().as_secs_f64(), answer.chars().count());
                    json!({"id": i, "question": q, "answer": answer})
                }
            });
            futures_util::future::join_all(jobs).await
        });
        std::fs::write(&out, serde_json::to_string_pretty(&replies).unwrap()).unwrap();
    }
}
