//! Run this ignored test in its own Windows process with the local frontend
//! served at the configured dev URL. Uses real WebView2 windows, no account,
//! microphone, screenshots, user document, network model or OS input injection.
use super::*;
use crate::computer::WindowTarget;
use std::sync::{Arc, Mutex};
use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub(super) static FIXTURE: Mutex<Option<WindowTarget>> = Mutex::new(None);

#[derive(Default, Clone)]
struct Results(Arc<Mutex<Vec<String>>>);

#[tauri::command]
fn mark_test(app: AppHandle, phase: String) {
    println!("webview {phase}");
    app.state::<Results>().0.lock().unwrap().push(phase);
}

#[tauri::command]
fn checklists_state() -> serde_json::Value {
    json!({})
}

#[tauri::command]
fn panel_state(app: AppHandle) -> serde_json::Value {
    mark_test(app, "panel mounted".into());
    json!({"mode":"compact", "view":"short", "snapshot":{"app":"","selectedText":""},
        "turns":[], "history":[], "notices":[], "task":null, "convId":null, "hasApiKey":true})
}

// Exercise the real IPC channel and speech gate without opening a microphone.
// The provider protocol is tested independently with synthetic PCM.
#[derive(Default)]
struct Input(Mutex<Option<(u64, String, tauri::ipc::Channel<crate::voice::Event>)>>);

#[tauri::command]
fn voice_status() -> serde_json::Value {
    json!({"provider":"doubao","ready":true,"recording":false,"downloading":false})
}
#[tauri::command]
fn voice_start(
    app: AppHandle,
    session: u64,
    id: String,
    on_event: tauri::ipc::Channel<crate::voice::Event>,
) -> Result<(), String> {
    super::voice_open(&app, session, &id)?;
    on_event.send(crate::voice::Event::Started).unwrap();
    super::speech_started(&app, session, &id)?;
    on_event
        .send(crate::voice::Event::Partial("临时文字".into()))
        .unwrap();
    *app.state::<Input>().0.lock().unwrap() = Some((session, id, on_event));
    Ok(())
}
#[tauri::command]
fn voice_stop(app: AppHandle, id: String) {
    let (s, expected, channel) = app.state::<Input>().0.lock().unwrap().take().unwrap();
    assert_eq!(id, expected);
    super::voice_end(&app, s, &expected);
    channel
        .send(crate::voice::Event::Done(String::new()))
        .unwrap();
}
#[tauri::command]
fn voice_cancel(app: AppHandle, id: String) {
    if let Some((s, expected, _)) = app.state::<Input>().0.lock().unwrap().take() {
        assert_eq!(id, expected);
        super::voice_end(&app, s, &expected);
    }
}

// Hold one real pending request, without calling the provider.
#[tauri::command]
fn live_input(app: AppHandle, session: u64, message: String) -> Result<View, String> {
    let service = app.state::<Service>();
    let mut host = service.0.lock().unwrap();
    let s = host.session.as_mut().filter(|s| s.id == session).unwrap();
    s.interactive = false;
    s.enqueue_at(message, *FIXTURE.lock().unwrap())?;
    let run = s.poll().unwrap();
    let value = s.board.snapshot(*FIXTURE.lock().unwrap());
    if value["marks"][0]["kind"] != "oval" || run.goal != "调整圈内内容" {
        return Err("geometry or message missing".into());
    }
    let view = s.view();
    let _ = app.emit("live:state", &view);
    Ok(view)
}

fn script(w: &WebviewWindow, text: &str) {
    let script = r#"(async()=>{
        const sleep=ms=>new Promise(resolve=>setTimeout(resolve,ms));
        const find=async s=>{for(let n=0;n<90;n++){
            const el=document.querySelector(s); if(el) return el; await sleep(40);
        } throw Error('missing '+s+' '+document.body.innerText.slice(0,150))};
        const button=async s=>(await find('[aria-label="'+s+'"]')).click();
        const mark=phase=>window.__TAURI_INTERNALS__.invoke("mark_test",{phase});
        try { __STEPS__ } catch(e) {await mark("ERROR "+e);}
    })()"#
        .replace("__STEPS__", text);
    w.eval(&script).unwrap();
}
fn wait(app: &AppHandle, phase: &str) -> Result<(), String> {
    for _ in 0..130 {
        let phases = app.state::<Results>().0.lock().unwrap().clone();
        if let Some(e) = phases.iter().find(|s| s.starts_with("ERROR")) {
            return Err(e.clone());
        }
        if phases.iter().any(|s| s == phase) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("timeout at {phase}"))
}
fn run(app: AppHandle) -> Result<(), String> {
    let fixture = WebviewWindowBuilder::new(
        &app,
        "fixture",
        WebviewUrl::External("about:blank".parse().unwrap()),
    )
    .title("Fairy Live · UI test")
    .inner_size(710., 440.)
    .visible(false)
    .build()
    .map_err(|e| e.to_string())?;
    *FIXTURE.lock().unwrap() = Some(WindowTarget {
        pid: std::process::id() as i64,
        id: fixture.hwnd().unwrap().0 as i64,
    });
    let panel = WebviewWindowBuilder::new(&app, "main", WebviewUrl::App("index.html".into()))
        .inner_size(460., 204.)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;
    wait(&app, "panel mounted")?;
    panel.emit("panel:open", 1u64).map_err(|e| e.to_string())?;
    script(
        &panel,
        r#"
        const eye=await find('.compact:not([style*="hidden"]) button.eye-slot[aria-label="进入 Fairy Live"]');
        if(document.querySelectorAll('[aria-label="进入 Fairy Live"]').length!==1)throw Error("duplicate entry");
        let captured=false;
        eye.setPointerCapture=()=>{captured=true};
        eye.hasPointerCapture=()=>captured;
        eye.releasePointerCapture=()=>{captured=false};
        const press=dx=>{
            for(const [type,x] of [["pointerdown",0],["pointermove",dx],["pointerup",dx],["click",dx]])
                eye.dispatchEvent(new PointerEvent(type,{pointerId:1,isPrimary:true,bubbles:true,
                    detail:1,buttons:type==="pointerdown"||type==="pointermove"?1:0,screenX:100+x}));
        };
        press(12);
        if(captured)throw Error("drag threshold ignored");
        await sleep(100);
        if(await window.__TAURI_INTERNALS__.invoke("live_state"))throw Error("drag opened Live");
        press(1);
        for(let n=0;n<90;n++){
            if(await window.__TAURI_INTERNALS__.invoke("live_state")){
                await mark("launcher click and drag");return;
            }
            await sleep(40);
        }
        throw Error("launcher did not open Live");"#,
    );
    wait(&app, "launcher click and drag")?;
    let view = live_state(app.clone()).ok_or("missing Live session")?;
    for _ in 0..100 {
        if app.get_webview_window("live-bar").is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let bar = app.get_webview_window("live-bar").unwrap();
    let ink = app.get_webview_window("live-ink").unwrap();
    for _ in 0..150 {
        if bar.is_visible().unwrap_or(false) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !bar.is_visible().unwrap_or(false) {
        return Err("bar never became visible".into());
    }
    script(
        &bar,
        r#"
        const mic=async on=>find('.fl-mic[aria-pressed="'+on+'"]');
        (await mic(false)).click();await mic(true);
        for(let n=0;n<50 && document.querySelector('.fl-status')?.textContent!=="临时文字";n++)await sleep(30);
        if((await find(".fl-status")).textContent!=="临时文字")throw Error("first partial missing");
        if(document.querySelector('[aria-label^="停止任务"]'))throw Error("partial dispatched");
        (await mic(true)).click();await mic(false);
        (await mic(false)).click();await mic(true);
        window.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true}));
        await mic(false);
        await mark("speech, mute and cancel");
        await button("屏幕标注");await button("圈选");await sleep(320);
        if(document.querySelector(".fl-tools").getBoundingClientRect().right>innerWidth+1)throw Error("clipped tools");
        await mark("armed");"#,
    );
    wait(&app, "armed")?;
    if !ink.is_visible().unwrap_or(false) {
        return Err("ink never visible".into());
    }
    script(
        &ink,
        r#"
        const el=await find('.fl-canvas[data-active=true]');
        // Synthetic pointer IDs have no OS capture in a test webview.
        el.setPointerCapture=()=>{};
        for (const [type,x,y] of [["pointerdown",70,140],["pointermove",180,220],["pointerup",300,300]]){
            el.dispatchEvent(new PointerEvent(type,{pointerId:1,isPrimary:true,bubbles:true,clientX:x,clientY:y}));
        }
        await find("ellipse");await mark("oval");"#,
    );
    wait(&app, "oval")?;
    script(
        &bar,
        r#"
        await button("完成"); const el=await find("textarea");
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,'value').set.call(el,"调整圈内内容");
        el.dispatchEvent(new Event("input",{bubbles:true}));await sleep(200);
        await button("发送");await find('[aria-label^="停止任务"]');await mark("sent");"#,
    );
    wait(&app, "sent")?;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_TRANSPARENT,
    };
    let style = unsafe {
        GetWindowLongPtrW(
            windows::Win32::Foundation::HWND(ink.hwnd().unwrap().0 as *mut _),
            GWL_EXSTYLE,
        )
    };
    if style as u32 & WS_EX_TRANSPARENT.0 == 0 {
        return Err("ink still accepts input".into());
    }
    shell::escape(&app);
    std::thread::sleep(Duration::from_millis(100));
    shell::escape(&app);
    script(
        &bar,
        r#"
        for(let n=0;n<40 && document.querySelector('[aria-label^="停止任务"]');n++)await sleep(40);
        if((await find(".fl-status")).textContent!=="Fairy Live")throw Error("did not return to idle");
        await mark("idle");"#,
    );
    wait(&app, "idle")?;
    if live_state(app.clone()).map(|v| v.session) != Some(view.session) {
        return Err("session lost".into());
    }
    script(&bar, r#"await button("更多");await button("退出 Live");"#);
    for _ in 0..50 {
        if live_state(app.clone()).is_none()
            && app.get_webview_window("live-bar").is_none()
            && app.get_webview_window("live-ink").is_none()
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("exit did not release both windows".into())
}

#[test]
#[ignore = "requires a Windows desktop and a local production build served on the Tauri dev port"]
fn windows_webviews() {
    let mut config = tauri::generate_context!();
    config.config_mut().app.windows.clear();
    config.config_mut().identifier = "com.rikka.agent.live-fixture".into();
    let result = Arc::new(Mutex::new(Err("event loop ended early".to_string())));
    let output = result.clone();
    let app = tauri::Builder::default()
        .any_thread()
        .manage(Service::default())
        .manage(Results::default())
        .manage(Input::default())
        .invoke_handler(tauri::generate_handler![
            voice_status,
            voice_start,
            voice_stop,
            voice_cancel,
            panel_state,
            checklists_state,
            shell::live_show,
            super::live_state,
            super::live_stop,
            super::live_close,
            shell::live_place,
            shell::live_surface,
            live_input,
            mark_test,
            crate::frontend_log
        ])
        .setup(move |app| {
            let app = app.handle().clone();
            std::thread::spawn(move || {
                *output.lock().unwrap() =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(app.clone())))
                        .unwrap_or_else(|_| Err("test thread panicked".into()));
                app.exit(0);
            });
            Ok(())
        })
        .build(config)
        .unwrap();
    app.run_return(|_, _| {});
    assert_eq!(*result.lock().unwrap(), Ok(()));
}
