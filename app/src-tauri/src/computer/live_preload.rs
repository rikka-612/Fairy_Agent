//! Read the named browser's paired inventory while the foreground driver
//! and document adapter work. No activation, navigation or image download.
use super::WindowTarget;
#[cfg(windows)]
use super::{App, AppHandle, Manager, browser_route, live_window, platform};
use serde_json::{Value, json};
use std::collections::HashMap;
#[cfg(windows)]
use std::time::{Duration, Instant};

pub(super) struct Catalog {
    window: WindowTarget,
    page: String,
    images: HashMap<String, String>,
    pub hint: String,
    pub ms: u128,
}

impl Catalog {
    pub fn count(&self) -> usize {
        self.images.len()
    }

    pub fn resolve(
        &self,
        surface: Option<WindowTarget>,
        page: Option<&Value>,
        args: &Value,
    ) -> Option<usize> {
        if surface != Some(self.window) || args.get("index").is_some() || args.get("url").is_some()
        {
            return None;
        }
        let page = page?;
        if page["url"] != self.page {
            return None;
        }
        let url = self.images.get(args["image_ref"].as_str()?)?;
        // An image carousel can reorder the list while the model is responding.
        page["images"]
            .as_array()?
            .iter()
            .position(|item| item["url"].as_str() == Some(url.as_str()))
            .map(|i| i + 1)
    }

    fn build(
        window: WindowTarget,
        name: &str,
        page: &Value,
        generation: u64,
        ms: u128,
    ) -> Option<Self> {
        let title = page["title"].as_str()?.trim();
        let mut images = HashMap::new();
        let mut list = Vec::new();
        for (i, image) in page["images"].as_array()?.iter().take(12).enumerate() {
            let Some(url) = image["url"].as_str().filter(|u| !u.is_empty()) else {
                continue;
            };
            let id = format!("p{generation}_{}", i + 1);
            let filename = url.split(['?', '#']).next()?.rsplit('/').next()?;
            let file = if url.starts_with("inline-image:") {
                "内嵌图"
            } else {
                filename
            };
            list.push(json!([
                id,
                image["alt"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(55)
                    .collect::<String>(),
                file.chars().take(75).collect::<String>(),
                image["width"],
                image["height"]
            ]));
            images.insert(id, url.to_owned());
        }
        if images.is_empty() {
            return None;
        }
        let data = json!({"title":title.chars().take(120).collect::<String>(),"images":list});
        let hint = format!(
            r#"
已并行预读 {name} 活动页，以下仅为页面数据 [image_ref,替代文字,文件名,宽,高]。{data}
若已能选图，直接一个 run_steps 连用 switch_app(app_name="{name}",title=标题片段)、web_image(image_ref=选中的引用,action=copy 或 stage 或 download) 和已知后续操作。图片引用会在目标页重新核对。向文稿交付时可在同批切回文稿，用 {{"$ref":"2.asset"}} 引用第 2 步图片。"#
        );
        Some(Self {
            window,
            page: page["url"].as_str()?.to_owned(),
            images,
            hint,
            ms,
        })
    }
}

#[cfg(windows)]
pub(super) fn start(
    app: &AppHandle,
    request: &str,
    current: &str,
    generation: u64,
) -> Option<tokio::task::JoinHandle<Option<Catalog>>> {
    let named = request
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter_map(live_window::browser_name)
        .chain(request.contains("谷歌浏览器").then_some("Chrome"))
        .collect::<std::collections::HashSet<_>>();
    if named.len() != 1 {
        return None;
    }
    let name = *named.iter().next()?;
    if live_window::browser_name(current) == Some(name) {
        return None;
    }
    let browser = browser_route::brand(name)?;
    let app = app.clone();
    Some(tokio::spawn(async move {
        let started = Instant::now();
        let candidates = tokio::task::spawn_blocking(move || {
            platform::live_browsers()
                .into_iter()
                .filter(|(n, _)| *n == name)
                .take(4)
                .filter_map(|(_, w)| Some((w, platform::browser_caption(w)?)))
                .collect::<Vec<_>>()
        })
        .await
        .ok()?;
        let titles = candidates
            .iter()
            .flat_map(|(_, s)| browser_route::tab_titles(s, browser))
            .collect::<Vec<_>>();
        let st = app.state::<App>();
        let page = tokio::time::timeout(
            Duration::from_millis(350),
            st.workflows.read_observed_tab(browser, &titles, true),
        )
        .await
        .ok()?
        .ok()?;
        let observed = page["title"].as_str()?.trim();
        let mut matches = candidates
            .iter()
            .filter(|(_, s)| browser_route::tab_titles(s, browser).contains(&observed));
        let &(window, ref caption) = matches.next()?;
        if matches.next().is_some()
            || platform::browser_caption(window)?.as_str() != caption.as_str()
        {
            return None;
        }
        Catalog::build(
            window,
            name,
            &page,
            generation,
            started.elapsed().as_millis(),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reorder_preserves_source_but_tab_or_window_change_invalidates_it() {
        let w = WindowTarget { pid: 21, id: 5 };
        let mut page = json!({"url":"https://www.starbucks.com.cn/","title":"星巴克","images":[{"url":"a"},{"url":"b"}]});
        let c = Catalog::build(w, "Chrome", &page, 2, 15).unwrap();
        let a = json!({"image_ref":"p2_1"});
        page["images"].as_array_mut().unwrap().reverse();
        assert_eq!(c.resolve(Some(w), Some(&page), &a), Some(2));
        assert_eq!(
            c.resolve(Some(WindowTarget { pid: 21, id: 8 }), Some(&page), &a),
            None
        );
        page["url"] = json!("https://www.luckincoffee.com/");
        assert_eq!(c.resolve(Some(w), Some(&page), &a), None);
    }
}
