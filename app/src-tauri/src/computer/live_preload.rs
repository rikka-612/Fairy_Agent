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
    title: String,
    browser: String,
    images: HashMap<String, String>,
    pub hint: String,
    pub ms: u128,
}

impl Catalog {
    // Only publish the page after web_image has revalidated it at both ends.
    pub fn remember(&self, deliveries: &mut super::live_todo::Deliveries) {
        deliveries.page(&self.browser, &json!({"url":self.page,"title":self.title}));
    }

    pub fn count(&self) -> usize {
        self.images.len()
    }

    pub fn expose(&self, tools: &mut Value) {
        let Some(list) = tools.as_array_mut() else {
            return;
        };
        if !list.iter().any(|t| t["function"]["name"] == "web_image") {
            let mut tool = super::transfer::schema();
            let f = &mut tool["function"];
            f["description"] = json!(
                "用配对扩展的 image_ref 直接读取指定网页原图，保留当前文稿和快照。SVG 自动转 PNG。stage 返回可在同批插入的 asset，copy 写入剪贴板并核对像素，download 另存 PNG。"
            );
            let p = &mut f["parameters"];
            if let Some(props) = p["properties"].as_object_mut() {
                props.remove("url");
                props.remove("index");
                props.insert(
                    "image_ref".into(),
                    json!({"type":"string","description":"本轮预读的图片引用"}),
                );
            }
            p["required"] = json!(["action", "image_ref"]);
            list.push(tool);
        }
    }

    #[cfg(windows)]
    pub async fn read(
        &self,
        workflows: &crate::workflows::Workflows,
        args: &Value,
    ) -> Result<(String, Value, usize), String> {
        let check = || {
            platform::browser_caption(self.window).is_some_and(|caption| {
                browser_route::tab_titles(&caption, &self.browser).contains(&self.title.as_str())
            })
        };
        if !check() {
            return Err("预读窗口已更换，请观察浏览器".into());
        }
        let page = workflows
            .read_observed_tab(&self.browser, &[&self.title], false)
            .await?;
        let index = self
            .resolve(Some(self.window), Some(&page), args)
            .filter(|_| check())
            .ok_or("预读页面或图片已更新，请重新选择")?;
        Ok((self.browser.clone(), page, index))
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
web_image 在当前窗口即可通过 image_ref 读取上列原图（SVG 自动转 PNG），无需打开网站或另存临时文件。交给当前文稿可一批 run_steps 从 web_image(action=stage) 直接接编辑、insert_picture(source={{"$ref":"1.asset"}}) 和保存。用户要求切到浏览器时，image_ref 跨窗仍有效。一次提交 {{"steps":[{{"switch_app":{{"app_name":"{name}","title":"目标标题片段"}}}},{{"web_image":{{"action":"copy","image_ref":"实际引用"}}}}],"on_success":{{"summary":"已复制网页图片。","all_done":true}}}}，填入上列真实信息。切窗、页面变化或像素核对失败会自动交回你处理。"#
        );
        Some(Self {
            window,
            page: page["url"].as_str()?.to_owned(),
            title: title.to_owned(),
            browser: super::browser_route::brand(name)?.into(),
            images,
            hint,
            ms,
        })
    }
}

#[cfg(windows)]
pub(super) fn named_browser(request: &str) -> Option<&'static str> {
    let named = request
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter_map(live_window::browser_name)
        .chain(request.contains("谷歌浏览器").then_some("Chrome"))
        .collect::<std::collections::HashSet<_>>();
    if named.len() != 1 {
        return None;
    }
    named.into_iter().next()
}

#[cfg(windows)]
impl Catalog {
    pub(super) fn still_named(&self, request: &str, current: &str) -> bool {
        let Some(name) = named_browser(request) else {
            return false;
        };
        live_window::browser_name(current) != Some(name)
            && browser_route::brand(name) == Some(self.browser.as_str())
            && platform::browser_caption(self.window).is_some_and(|caption| {
                browser_route::tab_titles(&caption, &self.browser).contains(&self.title.as_str())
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
    let name = named_browser(request)?;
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
        let mut deliveries = super::super::live_todo::Deliveries::default();
        c.remember(&mut deliveries);
        assert!(
            deliveries
                .describe()
                .contains("https://www.starbucks.com.cn/")
        );
        let mut tools = json!([]);
        c.expose(&mut tools);
        c.expose(&mut tools);
        assert_eq!(tools.as_array().unwrap().len(), 1);
        assert_eq!(
            tools[0]["function"]["parameters"]["required"][1],
            "image_ref"
        );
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
