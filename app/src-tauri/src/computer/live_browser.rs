//! Opt-in integration tests for a real browser and a real configured Fairy model.
//! The model and desktop can be on separate hosts. Only built-in schemas and
//! public page text are transported; credentials stay with the provider.
use super::*;
use std::io::{BufRead, Write};

fn emit(packet: Value) {
    println!("FAIRY_PACKET {packet}");
    std::io::stdout().flush().unwrap();
}

#[test]
#[ignore = "uses the configured agent provider; run via eval/app-tools/public_browser.py"]
fn live_browser_planner() {
    let config = std::path::PathBuf::from(std::env::var_os("SCOUT_LIVE_CONFIG_DIR").unwrap());
    let cfg = crate::config::Config::load(&config);
    let client = llm::Llm::new(&cfg);
    let rt = tokio::runtime::Runtime::new().unwrap();
    for line in std::io::stdin().lock().lines() {
        let data: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let errors = ModelErrors::default();
        let result = rt.block_on(client.stream_slot(
            &cfg,
            llm::Slot::Agent,
            &cfg.agent_effort,
            data["messages"].as_array().unwrap().clone(),
            Some(data["tools"].clone()),
            &errors.channel(),
        ));
        match result {
            Outcome::Tools {
                calls,
                content,
                reasoning,
                response_items,
            } => emit(llm::tool_call_message_with_items(
                &calls,
                &content,
                &reasoning,
                &response_items,
            )),
            Outcome::Answer(a) => emit(json!({"role":"assistant","content":a})),
            Outcome::Failed => emit(json!({"error":errors.failure(3).unwrap_err()})),
        };
    }
}

#[cfg(windows)]
fn active(browser: &str) -> Option<(WindowTarget, String)> {
    let (_, windows) = platform::app_windows(browser).ok()?;
    let (title, _, _) = windows.into_iter().find(|w| w.2)?;
    let t = platform::named_target(browser, &title).ok()?;
    platform::is_foreground(t).then_some((t, title))
}

#[cfg(windows)]
fn readable(browser: &str, key: &str) -> Option<(WindowTarget, String)> {
    if let Some(front) = active(browser) {
        return Some(front);
    }
    let (_, windows) = platform::app_windows(browser).ok()?;
    let mut matches = windows
        .into_iter()
        .filter(|(title, minimized, _)| !minimized && title.to_lowercase().contains(key));
    let (title, _, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some((platform::named_target(browser, &title).ok()?, title))
}

#[cfg(windows)]
#[test]
#[ignore = "uses an actual user browser; run via eval/app-tools/public_browser.py"]
fn live_browser_desktop() {
    let desktop = actions::Session::default();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut browser = "Google Chrome";
    let mut task = String::new();
    let mut url = String::new();
    let mut bound = None;
    let mut previous = None;
    let mut title_key = String::new();
    let stop = AtomicBool::new(false);
    for line in std::io::stdin().lock().lines() {
        let data: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match data["op"].as_str().unwrap() {
            "start" => {
                let goal = data["goal"].as_str().unwrap();
                task = goal.to_owned();
                let route = browser_route::Route::choose("浏览器", browser_route::Mode::Auto, goal)
                    .unwrap();
                let browser_route::Route::Personal(target) = route else {
                    panic!("wrong route")
                };
                browser = target;
                url = data["url"].as_str().unwrap().to_owned();
                title_key = data["title"].as_str().unwrap().to_lowercase();
                assert!(
                    !title_key.is_empty() && url.starts_with("https://") && goal.contains(&url)
                );
                bound = None;
                previous = None;
                let (messages, mut tools) =
                    desktop_request(browser, goal, DesktopMode::Standard {
                        direct_read: false,
                        shared: crate::kit::shared_builtins(),
                    });
                progress::Progress::default()
                    .prepare_round(&mut tools)
                    .unwrap();
                window_ops::Channel::default().expose(&mut tools);
                let mut names = HashSet::new();
                for t in tools.as_array().unwrap() {
                    assert!(names.insert(t["function"]["name"].as_str().unwrap()));
                }
                assert!(names.contains("open_url") && names.contains("browser_tab"));
                emit(json!({"messages":messages,"tools":tools,"browser":browser}));
            }
            "open_url" if bound.is_none() && !url.is_empty() => {
                previous = readable(browser, &title_key);
                let link = data["url"].as_str().unwrap_or_default();
                if link.trim_end_matches('/') != url.trim_end_matches('/') {
                    emit(json!({"error":"请严格使用指定网址"}));
                    continue;
                }
                if let Err(e) = platform::open_url(link, Some(browser)) {
                    emit(json!({"error":e}));
                    continue;
                }
                for _ in 0..45 {
                    std::thread::sleep(std::time::Duration::from_millis(180));
                    if let Some((t, title)) = readable(browser, &title_key)
                        && title.to_lowercase().contains(&title_key)
                        && !title.to_lowercase().contains("error")
                    {
                        bound = Some((t, title));
                        break;
                    }
                }
                if let Some((_, title)) = &bound {
                    emit(json!({"opened":url,"title":title}));
                } else {
                    emit(json!({"error":"页面标题未核实"}));
                }
            }
            "observe" | "read_text" => {
                let Some((t, title)) = &bound else {
                    emit(json!({"error":"本任务尚未打开指定网址，没有可以读取的目标标签页"}));
                    continue;
                };
                let mut text = String::new();
                if readable(browser, &title_key) == bound
                    && let Ok(o) =
                        rt.block_on(desktop.observe_target(*t, None, None, false, None, &stop))
                    && o.target == *t
                    && o.window_title == *title
                {
                    let max = if data["op"] == "read_text" {
                        20000
                    } else {
                        4000
                    };
                    text = rt
                        .block_on(platform::browser_text(&o, max))
                        .unwrap_or_else(|| o.visible_text.clone());
                    if data["op"] == "read_text"
                        && text.len() < 200
                        && let Ok((_, full)) = rt.block_on(desktop.read_text(&o, &stop))
                        && full.len() > text.len()
                    {
                        text = full;
                    }
                }
                for _ in 0..10 {
                    if text.trim().chars().count() > 120 {
                        break;
                    }
                    if readable(browser, &title_key) != bound {
                        break;
                    }
                    if let Ok(t) = platform::read_text(*t, 22000)
                        && t.len() > text.len()
                    {
                        text = t;
                    }
                    if text.trim().chars().count() > 120 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(230));
                }
                if readable(browser, &title_key) == bound && !text.is_empty() {
                    emit(
                        json!({"title":title,"text":text,"receipt":browser_route::page_receipt(&text, &task)}),
                    );
                } else {
                    emit(json!({"error":"目标页面已切换或正文不可用"}));
                }
            }
            "arrow" if url == "https://play2048.co/" && title_key == "2048" => {
                let Some((target, title)) = &bound else {
                    emit(json!({"error":"未绑定游戏窗口"}));
                    continue;
                };
                let key = data["key"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let key = key.strip_prefix("arrow").unwrap_or(&key);
                if !matches!(key, "left" | "up" | "right" | "down") || active(browser) != bound {
                    emit(json!({"error":"只允许当前游戏标签页的方向键"}));
                    continue;
                }
                let Ok(mut obs) =
                    rt.block_on(desktop.observe_target(*target, None, None, false, None, &stop))
                else {
                    emit(json!({"error":"无法核对游戏窗口"}));
                    continue;
                };
                if obs.target != *target || obs.window_title != *title || active(browser) != bound {
                    emit(json!({"error":"目标窗口已变"}));
                    continue;
                }
                let numbers = || {
                    if active(browser) != bound {
                        return Vec::new();
                    }
                    platform::read_text(*target, 3000)
                        .unwrap_or_default()
                        .split_whitespace()
                        .filter_map(|s| s.parse::<u32>().ok())
                        .take(24)
                        .collect::<Vec<_>>()
                };
                let before = numbers();
                obs.snapshot_id = 1;
                let args = json!({"key":key,"modifiers":[],"mode":"foreground","snapshot_id":1});
                let (ok, msg) = rt.block_on(actions::run(
                    &desktop,
                    None,
                    &Arc::new(AtomicBool::new(false)),
                    "send_hotkey",
                    &args,
                    &obs,
                ));
                std::thread::sleep(std::time::Duration::from_millis(480));
                emit(json!({"key":key,"ok":ok,"detail":msg,"before":before,"after":numbers()}));
            }
            "release" => {
                let mut closed = false;
                if let Some((target, _)) = &bound
                    && previous != bound
                    && active(browser) == bound
                {
                    closed = platform::window_control(
                        *target,
                        "close_tab",
                        ForegroundInput {
                            target: *target,
                            stop: &stop,
                        },
                    )
                    .is_ok();
                    std::thread::sleep(std::time::Duration::from_millis(180));
                }
                bound = None;
                emit(json!({"closed":closed}));
            }
            _ => emit(json!({"error":"此轮仅测试新开指定网页、读取和回答"})),
        }
    }
}
