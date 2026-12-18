//! Snapshot-bound browser actions. Only a fixed local program is evaluated.
//! All tool arguments travel as CDP JSON values, never as JS or selectors.
use super::*;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Flow {
    seq: u64,
    bundle: Option<(String, String, Vec<u64>)>,
    sent: HashSet<(String, String, String)>,
    pending: bool,
    grants: page::Grants,
}
#[path = "page_tools.rs"]
mod page;
pub(in crate::computer) fn tools() -> Vec<Value> {
    page::tools()
}
fn may_attach(goal: &str) -> bool {
    let path = goal.as_bytes();
    let drive = path.windows(4).any(|v| {
        v[0].is_ascii_alphabetic()
            && v[1] == b':'
            && matches!(v[2], b'\\' | b'/')
            && !matches!(v[3], b'\\' | b'/')
    });
    #[cfg(windows)]
    let path_allowed = drive;
    #[cfg(not(windows))]
    let path_allowed = drive
        || goal
            .split([' ', '\n', '"', '“', '”'])
            .any(|s| s.starts_with('/') && !s.starts_with("//"));
    path_allowed
}
pub(in crate::computer) fn specialize(list: &mut [Value], goal: &str) {
    // Set only once, before the first planner call. DOM-dependent grants
    // remain in the snapshot, so a new page never changes this prefix.
    for t in list {
        if t["function"]["name"] != "web_act" {
            continue;
        }
        if let Some(p) = t["function"]["parameters"]["properties"].as_object_mut() {
            if !may_attach(goal) {
                p.remove("paths");
            }
            if !authorize_goal(goal) {
                p.remove("authorization");
                p.remove("receipt");
            }
        }
    }
}
pub(in crate::computer) const GUIDE: &str = page::GUIDE;

fn allow(goal: &str, auth: &str, receipt: &str) -> bool {
    let auth = auth.trim();
    let receipt = receipt.trim();
    auth.chars().count() >= 2
        && auth.len() <= 1000
        && goal.contains(auth)
        && (2..=110).contains(&receipt.chars().count())
        && authorize_goal(auth)
        && authorize_goal(goal)
}
fn authorize_goal(goal: &str) -> bool {
    let auth = goal;
    [
        "发送", "发给", "发出", "提交", "寄给", "发布", "send", "submit", "publish",
    ]
    .iter()
    .any(|w| auth.to_lowercase().contains(w))
        && ![
            "不要发",
            "不发",
            "不提交",
            "未授权发送",
            "不允许发送",
            "禁止发送",
            "不要发送",
            "不得发送",
            "不许发送",
            "仅存草稿",
            "只存草稿",
            "不要提交",
            "禁止发布",
            "不要发布",
            "不要寄",
            "do not publish",
            "don't submit",
            "do not email",
            "仅存为草稿",
            "只保存草稿",
            "禁止提交",
            "do not send",
            "don't send",
            "draft only",
            "do not submit",
        ]
        .iter()
        .any(|s| goal.to_lowercase().contains(s))
}
fn attachment_paths(paths: &Value, goal: &str) -> Result<Vec<(String, String, u64)>, String> {
    let raw = paths
        .as_array()
        .filter(|p| (1..=8).contains(&p.len()))
        .ok_or("需要 1 到 8 个附件")?;
    let mut out = Vec::new();
    for x in raw {
        let name = x.as_str().ok_or("文件路径无效")?;
        let p = Path::new(name);
        let quoted = goal.match_indices(name).any(|(pos, _)| {
            let delimiter =
                |c: char| c.is_whitespace() || "\"'()[]<>《》「」“”‘’，。；、,:;（）".contains(c);
            goal[..pos].chars().next_back().is_none_or(delimiter)
                && goal[pos + name.len()..]
                    .chars()
                    .next()
                    .is_none_or(delimiter)
        });
        if name.is_empty()
            || !p.is_absolute()
            || !quoted
            || name.starts_with(r"\\")
            || name.starts_with("//")
            || p.components().any(|v| v == std::path::Component::ParentDir)
        {
            return Err("仅支持任务中明确给出的完整本地文件路径".into());
        }
        #[cfg(windows)]
        if name.get(2..).is_none_or(|v| v.contains(':')) {
            return Err("路径无效".into());
        }
        for part in p.ancestors() {
            let md = std::fs::symlink_metadata(part).map_err(|_| "未找到可读取的本地文件")?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if md.file_attributes() & 0x400 != 0 {
                    return Err("拒绝重解析点".into());
                }
            }
            if md.is_symlink() {
                return Err("不支持链接".into());
            }
        }
        let meta = p.metadata().map_err(|_| "无法核验文件")?;
        let base = p
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("需要有效文件名")?;
        if !meta.is_file()
            || out
                .iter()
                .any(|(_, n, _): &(String, String, u64)| n.eq_ignore_ascii_case(base))
        {
            return Err("文件无效或同名".into());
        }
        out.push((name.to_string(), base.to_string(), meta.len()));
    }
    Ok(out)
}
fn decoded(res: &Value) -> Result<Value, String> {
    if res.get("exceptionDetails").is_some() {
        return Err(res["exceptionDetails"]["exception"]["description"]
            .as_str()
            .unwrap_or("页面发生变化")
            .lines()
            .next()
            .unwrap_or("页面异常")
            .chars()
            .take(180)
            .collect());
    }
    Ok(res["result"].clone())
}
impl CdpSession {
    #[cfg(all(windows, test))]
    pub(in crate::computer) fn fixture_downloads(&mut self, dir: &Path) -> Result<(), String> {
        self.call("Browser.setDownloadBehavior",json!({"behavior":"allow","downloadPath":dir.to_str().ok_or("nonunicode fixture")?,"eventsEnabled":true}))?;
        let _ = self.call(
            "Page.setDownloadBehavior",
            json!({"behavior":"allow","downloadPath":dir.to_str().ok_or("nonunicode fixture")?}),
        );
        Ok(())
    }
    pub(in crate::computer) fn invalidate_view(&mut self) {
        self.flow.grants = Default::default();
    }
    pub(super) fn clear_web(&mut self) {
        self.flow.grants = Default::default();
        if let Some((tab, _, _)) = self.flow.bundle.take()
            && tab == self.target
        {
            let _ = self.call(
                "Runtime.releaseObjectGroup",
                json!({"objectGroup":"fairy_flow"}),
            );
        }
    }
    fn web_call(
        &mut self,
        obj: &str,
        func: &str,
        args: Vec<Value>,
        by_value: bool,
    ) -> Result<Value, String> {
        let args: Vec<_> = args.into_iter().map(|v| json!({"value":v})).collect();
        let v=decoded(&self.call("Runtime.callFunctionOn",json!({"objectId":obj,"functionDeclaration":func,"arguments":args,"userGesture":func.contains("this.press("),"returnByValue":by_value,"awaitPromise":true,"objectGroup":"fairy_flow"}))?)?;
        if by_value {
            Ok(v["value"].clone())
        } else {
            Ok(v["objectId"].clone())
        }
    }
    fn web_view(&mut self, q: &str, goal: &str) -> Result<String, String> {
        self.clear_web();
        let expr = format!("(()=>{{{DEEP_JS}\n{WEB}\n}})()");
        let obj = decoded(&self.call(
            "Runtime.evaluate",
            json!({"expression":expr,"objectGroup":"fairy_flow","returnByValue":false}),
        )?)?;
        let id = obj["objectId"].as_str().ok_or("页面仍在加载")?.to_owned();
        let mut info = self.web_call(
            &id,
            "function(q){return this.describe(q)}",
            vec![json!(q)],
            true,
        )?;
        let listed = info["controls"]
            .as_array()
            .ok_or("控件读取失败")?
            .iter()
            .filter_map(|x| x["id"].as_u64())
            .collect();
        self.flow.grants = page::Grants::from_controls(
            info["controls"].as_array().unwrap(),
            goal,
            self.flow.pending,
        );
        info["actions"] = self.flow.grants.menu();
        self.flow.seq += 1;
        info["view"] = json!(self.flow.seq);
        self.flow.bundle = Some((self.target.clone(), id, listed));
        Ok(format!("view={}\n{info}", self.flow.seq))
    }
    fn web_binding(&self, args: &Value, fill: bool) -> Result<String, String> {
        let (tab, obj, listed) = self.flow.bundle.as_ref().ok_or("请先 web_scan")?;
        if tab != &self.target || args["view"].as_u64() != Some(self.flow.seq) {
            return Err("视图过期，请重新 web_scan".into());
        }
        let valid = |v: &Value| v["id"].as_u64().is_some_and(|n| listed.contains(&n));
        if (fill
            && !args["fields"]
                .as_array()
                .is_some_and(|a| (1..=32).contains(&a.len()) && a.iter().all(valid)))
            || (!fill && !valid(args))
        {
            return Err("请只使用此视图列出的控件 id".into());
        }
        Ok(obj.clone())
    }
    fn flow_visible(&mut self, needle: &str) -> Result<bool, String> {
        let q = serde_json::to_string(needle).map_err(|_| "回执文字无效")?;
        let js = format!(
            "(()=>{{{DEEP_JS} const q={q};return fairyRoots().some(r=>Array.from(r.body?[r.body]:r.children).some(x=>x.getClientRects().length&&x.innerText?.includes(q)))}})()"
        );
        Ok(self.eval_value(&js)?.as_bool().unwrap_or(false))
    }
    fn web_change(
        &mut self,
        action: &str,
        a: &Value,
        goal: &str,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        let obj = self.web_binding(a, action == "web_fill")?;
        let id = a["id"].clone();
        match action {
            "web_fill" => {
                let result = self.web_call(
                    &obj,
                    "function(f){return this.fill(f)}",
                    vec![a["fields"].clone()],
                    true,
                )?;
                if result["mismatch"] != json!([]) {
                    return Err(format!("部分字段未确认 {result}。仅复核差异，不要整批重放"));
                }
                Ok(format!("字段回读 {result}，没有点击提交"))
            }
            "web_attach" => {
                let files = attachment_paths(&a["paths"], goal)?;
                let input =
                    self.web_call(&obj, "function(i){return this.file(i)}", vec![id], false)?;
                let input = input.as_str().ok_or("文件框已失效")?;
                let multi =
                    self.web_call(input, "function(){return this.multiple}", vec![], true)?;
                if files.len() > 1 && multi != true {
                    return Err("此处仅接收一个文件".into());
                }
                let paths: Vec<_> = files.iter().map(|f| &f.0).collect();
                let expect: Vec<_> = files
                    .iter()
                    .map(|(_, name, size)| json!([name, size]))
                    .collect();
                if stop.load(Ordering::SeqCst) {
                    return Err("已停止".into());
                }
                self.call(
                    "DOM.setFileInputFiles",
                    json!({"objectId":input,"files":paths}),
                )?;
                let actual=self.web_call(input,"function(){return this.isConnected && Array.from(this.files,f=>[f.name,f.size])}",vec![],true)?;
                if actual != json!(expect) {
                    return Err("文件框未能回读，请确认附件列表，不要自动重传".into());
                }
                Ok(format!(
                    "文件输入框已核对 {actual}，仍需查看站点是否完成上传"
                ))
            }
            "web_press" | "web_commit" => {
                let commit = action == "web_commit";
                let mut old_status = Vec::new();
                let text = if commit {
                    a["receipt"].as_str()
                } else {
                    a["wait_for"].as_str()
                }
                .unwrap_or("")
                .trim();
                if commit {
                    let auth = a["authorization"].as_str().unwrap_or_default();
                    if !allow(goal, auth, text) {
                        return Err("未确认用户原文授权或回执条件，不能提交".into());
                    }
                    let check = self.web_call(
                        &obj,
                        "function(i){return this.check(i)}",
                        vec![id.clone()],
                        true,
                    )?;
                    old_status = check["receipt"].as_array().cloned().unwrap_or_default();
                    if check["text"].as_str().is_some_and(|s| s.contains(text))
                        || self.flow_visible(text)?
                    {
                        return Err("页面已出现目标文字，未提交。请检查历史或改用新回执".into());
                    }
                    let key = (
                        self.target.clone(),
                        check["name"].as_str().unwrap_or_default().to_string(),
                        check["row"].as_str().unwrap_or_default().to_string(),
                    );
                    if self.flow.pending || !self.flow.sent.insert(key) {
                        return Err("已尝试过该提交，禁止重发，请只读核对记录".into());
                    }
                    self.flow.pending = true;
                }
                if stop.load(Ordering::SeqCst) {
                    return Err("已停止".into());
                }
                let pressed = self.web_call(
                    &obj,
                    "function(i,c){return this.press(i,c)}",
                    vec![id, json!(commit)],
                    true,
                );
                if commit && pressed.is_err() {
                    return Err("提交状态不明，禁止重发，请只读核对记录".into());
                }
                pressed?;
                self.wait_settled(350, 60);
                if !text.is_empty() {
                    let start = Instant::now();
                    // A different stable live-region message is a reason to inspect
                    // the result now, never a success receipt or permission to retry.
                    let mut changed: Option<(Value, Instant)> = None;
                    while start.elapsed() < Duration::from_millis(4200)
                        && !stop.load(Ordering::SeqCst)
                    {
                        if self.flow_visible(text).unwrap_or(false) {
                            if commit {
                                self.flow.pending = false
                            }
                            return Ok(format!("操作后页面出现「{text}」，请核对实际含义"));
                        }
                        if commit {
                            let status = self
                                .web_call(&obj, "function(){return this.status()}", vec![], true)
                                .ok();
                            let latest = status
                                .as_ref()
                                .and_then(|v| v.as_array())
                                .and_then(|a| a.iter().rev().find(|v| !old_status.contains(v)));
                            match (latest, changed.as_ref()) {
                                (Some(now), Some((last, at))) if now == last => {
                                    if at.elapsed() >= Duration::from_millis(650) {
                                        if self.flow_visible(text).unwrap_or(false) {
                                            self.flow.pending = false;
                                            return Ok(format!(
                                                "操作后页面出现「{text}」，请核对实际含义"
                                            ));
                                        }
                                        return Err("已点击，页面返回了其他状态。未确认预期回执，禁止重发，请只读核对记录".into());
                                    }
                                }
                                (Some(now), _) => changed = Some((now.clone(), Instant::now())),
                                (None, _) => changed = None,
                            }
                        }
                        std::thread::sleep(Duration::from_millis(130))
                    }
                    return Err("已点击，未确认预期回执。只读检查结果，禁止重复点击".into());
                }
                Ok("已点击一次，请查看新状态".into())
            }
            _ => Err("未知网页操作".into()),
        }
    }
    pub(in crate::computer) fn web(
        &mut self,
        action: &str,
        a: &Value,
        goal: &str,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        if action == "web_scan" {
            return self.web_view(a["query"].as_str().unwrap_or(""), goal);
        }
        let action = match action {
            "web_act" => self.flow.grants.resolve(a)?,
            #[cfg(test)]
            "web_fill" | "web_press" | "web_attach" | "web_commit" => action,
            _ => return Err("请用 web_scan 查看当前可用操作".into()),
        };
        let result = self.web_change(action, a, goal, stop);
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        let view = self
            .web_view("", goal)
            .unwrap_or_else(|_| "需要重新 web_scan".into());
        match result {
            Ok(s) => Ok(format!("{s}\n{view}")),
            Err(e) => Err(format!("{e}。请核对已生效部分。\n{view}")),
        }
    }
}
// This closure is retained by CDP as a remote object. The page is not
// decorated with selectors and model arguments are always passed by value.
const WEB: &str = r#"
const norm = s => String(s??'').replace(/\s+/g,' ').trim();
const unique = a => [...new Set(a)];
const clean = s => s.replace(/\r\n?/g,'\n');
const caption = el => norm(el.getAttribute('aria-label') ||
 (el.getAttribute('aria-labelledby')||'').split(/\s+/).map(id=>el.getRootNode().getElementById?.(id)?.textContent).join(' ').trim() ||
 Array.from(el.labels||[],l=>{const c=l.cloneNode(true); c.querySelectorAll('input,textarea,select,button').forEach(x=>x.remove());return c.textContent}).join(' ').trim() ||
 el.title || el.placeholder || (el.isContentEditable || /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName) ? '' : el.innerText) ||
 (['submit','button','reset'].includes(el.type)?el.value:'') || el.name || el.id).slice(0,140);
const kind = el => el.isContentEditable?'rich':el.tagName==='SELECT'?(el.multiple?'multiple':'select'):
 el.tagName==='INPUT'?el.type:el.getAttribute('role')||el.tagName.toLowerCase();
const sensitive=el=>el.type==='password'||/password|cc-|one-time-code|webauthn/i.test(el.autocomplete||'')||
 /密码|验证码|口令|安全码|信用卡|pass(word|code)|card number|\b(otp|cvv|cvc)\b/i.test(caption(el));
const locked=el=>el.matches(':disabled,:is(input,textarea)[readonly]')||!!el.closest('[inert],[aria-disabled=true],[aria-readonly=true]');
const shown = el => {
 if(!el?.isConnected || el.matches('input[type=hidden]'))return false;
 for(let n=fairyBox(el);n;n=n.parentElement||n.getRootNode().host||n.ownerDocument.defaultView.frameElement){
  const s=fairyStyle(n);
  if(s.display==='none'||s.visibility==='hidden'||s.opacity==='0'||n.getAttribute('aria-hidden')==='true'||n.inert)return false;
 }
 const r=fairyBox(el).getBoundingClientRect();
 return r.width>1&&r.height>1;
};
const row=el=>{const r=el.closest('li,tr,article,[role=row],[role=listitem]');return r&&r!==el?norm(r.innerText).slice(0,130):''};
const value = el => {
 if(sensitive(el))return null;
 if(el.isContentEditable)return clean(el.innerText);
 if(el.type==='file')return Array.from(el.files||[],f=>[f.name,f.size]);
 if(el.type==='checkbox'||el.type==='radio')return !!el.checked;
 if(el.hasAttribute('aria-checked'))return el.getAttribute('aria-checked')==='true';
 if(el.tagName==='SELECT'&&el.multiple)return Array.from(el.selectedOptions,o=>o.value);
 if(['INPUT','TEXTAREA','SELECT'].includes(el.tagName))return el.value;
 return el.getAttribute('aria-pressed')??el.getAttribute('aria-selected')??undefined;
};
const eq=(a,b)=>JSON.stringify(a)===JSON.stringify(b);
const keys=el=>[kind(el),caption(el),el.name,el.id,el.getAttribute('href'),locked(el),sensitive(el),el.form?.action,el.ownerDocument.URL,el.getAttribute('formaction'),
 el.tagName==='SELECT'?Array.from(el.options,o=>[o.value,o.label,o.matches(':disabled')]):undefined];
const targets=()=>unique(fairyAll('button,input,textarea,select,summary,a[href],[contenteditable]:not([contenteditable=false]),[role=button],[role=option],[role=tab],[role=switch],[role=checkbox],[role=radio],[role=menuitem],[role=link]')).filter(shown);
const status=()=>fairyAll('output,[role=status],[role=alert],[aria-live=polite],[aria-live=assertive]').filter(shown).map(e=>norm(e.innerText).slice(0,350)).filter(Boolean).slice(-6);
const route=location.href;
const entries=targets().map(el=>({el,key:keys(el),row:row(el),v:value(el)}));
const ok=(e,original=true)=>location.href===route&&shown(e.el)&&eq(keys(e.el),e.key)&&(!original||eq(value(e.el),e.v));
const operation=(el,key)=>{
 if(el.type==='file')return 'file';
 if(el.isContentEditable||el.matches('select,textarea,input:not([type=submit]):not([type=reset]):not([type=button]):not([type=image])')||['checkbox','radio','switch'].includes(key[0]))return 'fill';
 if(/^(?:发送(?:邮件|消息)?|立即发送|send(?: mail| message| now)?|提交(?:申请|表单)?|submit|发布|publish)(?:\s*[\(（].*)?$/i.test(key[1]))return 'commit';
 return el.matches('button,input[type=submit],input[type=button],[role=button]')?'button':'press';
};
const describe=q=>{
 const controls=[];let bytes=0;
 for(const [i,e] of entries.entries()){
  const {el,key,v}=e;
  if(q&&!norm([key[1],e.row,el.placeholder].join(' ')).toLowerCase().includes(q.toLowerCase()))continue;
  const o={id:i+1,type:key[0],name:key[1],row:e.row||undefined,locked:key[5]||key[6]||undefined};
  if(!o.locked)o.act=operation(el,key);
  if(!key[6]){
   o.value=typeof v==='string'&&v.length>350?v.slice(0,350)+'…':Array.isArray(v)?v.slice(0,30):v;
   if(el.tagName==='SELECT')o.options=Array.from(el.options).filter(x=>!x.matches(':disabled')).slice(0,38).map(x=>x.label);
   if(el.tagName==='A')o.link=fairyHref(el);
   if(el.type==='file')o.multiple=el.multiple;
   if(el.required)o.required=true;
   if(el.validationMessage)o.validation=el.validationMessage;
  }
  controls.push(o);
  bytes+=JSON.stringify(o).length;
  if(controls.length===85||bytes>11700)break;
 }
 return {title:document.title.slice(0,180),url:route.slice(0,330),status:status(),controls,
 text:(document.body?.innerText||'').slice(0,1900)};
};
const lookup=id=>{
 if(!Number.isSafeInteger(id)||id<1||!entries[id-1])throw Error('控件编号不在本次视图');
 const e=entries[id-1];
 if(!ok(e)||e.key[5]||e.key[6]||row(e.el)!==e.row)throw Error('控件已变化、只读或属于敏感输入，重新查看');
 return e;
};
const hit=el=>{
 let b=fairyBox(el);
 b.scrollIntoView({block:'center',inline:'center',behavior:'instant'});
 for(;;){
  const r=b.getBoundingClientRect(), d=b.ownerDocument;
  const x=Math.max(0,r.left)+Math.min(d.defaultView.innerWidth,r.right);
  const y=Math.max(0,r.top)+Math.min(d.defaultView.innerHeight,r.bottom);
  const h=fairyHit(d,x/2,y/2);
  if(!h||(!fairyContains(b,h)&&!Array.from(b.labels||[]).some(l=>fairyContains(l,h))))throw Error('控件被遮挡或已移动');
  b=d.defaultView.frameElement;if(!b)break;
 }
};
const prepare=({id,value:v,mode='replace'})=>{
 const e=lookup(id), {el}=e, t=kind(el);
 let expected=v;
 let apply;
 const w=el.ownerDocument.defaultView;
 const notify=()=>{el.dispatchEvent(new w.Event('input',{bubbles:true,composed:true}));el.dispatchEvent(new w.Event('change',{bubbles:true}))};
 if(mode!=='replace'&&(!['prepend','append'].includes(mode)||typeof v!=='string'||el.tagName==='SELECT'))throw Error('编辑模式无效');
 if(el.tagName==='SELECT'){
  const vals=Array.isArray(v)&&el.multiple?v:[v];
  const opts=vals.map(a=>{
   if(typeof a!=='string')throw Error('需要选项名或值');
   const found=Array.from(el.options).filter(x=>!x.matches(':disabled')&&(x.value===a||norm(x.label)===norm(a)));
   if(found.length!==1)throw Error('选项不存在、停用或不唯一');return found[0]
  });
  if(opts.length!==unique(opts).length)throw Error('重复选项');
  const all=Array.from(el.options).filter(x=>opts.includes(x));
  if(all.some(x=>Array.from(el.options).filter(y=>y.value===x.value).length>1))throw Error('选项值重复');
  expected=el.multiple?all.map(x=>x.value):all[0].value;
  apply=()=>{for(const opt of el.options)opt.selected=all.includes(opt);notify()};
 }else if(['checkbox','radio','switch'].includes(t)){
  if(typeof v!=='boolean'||(t==='radio'&&!v)||typeof e.v!=='boolean')throw Error('切换使用布尔值，单选仅可选中');
  apply=()=>el.click();
 }else{
  if(typeof v!=='string'||v.length>16000)throw Error('需要短文本值');
  expected=clean(mode==='prepend'?v+e.v:mode==='append'?e.v+v:v);
  if(el.isContentEditable){
   apply=()=>{
    el.focus();const d=el.ownerDocument,r=d.createRange();r.selectNodeContents(el);
    if(mode!=='replace')r.collapse(mode==='prepend');
    const s=d.getSelection();s.removeAllRanges();s.addRange(r);
    if(!d.execCommand(expected?'insertText':'delete',false,v))throw Error('编辑器未接受输入');
   }
  }else{
   if(!(el.tagName==='TEXTAREA'||(el.tagName==='INPUT'&&['text','email','tel','url','number','search','date','time','datetime-local','month','week','range','color'].includes(t))))throw Error('类型不可批量写入');
   if(el.maxLength>=0&&expected.length>el.maxLength)throw Error('超过字段长度');
   const test=el.cloneNode(false);test.value=expected;
   if(test.value!==expected)throw Error('浏览器无法保留该格式');
   const setter=Object.getOwnPropertyDescriptor(el.tagName==='TEXTAREA'?w.HTMLTextAreaElement.prototype:w.HTMLInputElement.prototype,'value').set;
   apply=()=>{setter.call(el,expected);notify()};
  }
 }
 return {id,e,expected,apply}
};
const fill=async fields=>{
 if(!Array.isArray(fields)||!fields.length||fields.length>32||unique(fields.map(x=>x.id)).length!==fields.length)throw Error('需要 1 到 32 个不同字段');
 const jobs=fields.map(prepare);
 for(const {e} of jobs)hit(e.el);
 const radio=jobs.filter(x=>x.e.el.type==='radio'&&x.e.el.name);
 if(radio.some((x,i)=>radio.slice(0,i).some(y=>y.e.el.name===x.e.el.name&&y.e.el.form===x.e.el.form&&y.e.el.getRootNode()===x.e.el.getRootNode())))throw Error('同一单选组冲突');
 const changed=[];
 for(const {id,e,expected,apply} of jobs){
  if(!ok(e))throw Error('页面已变，停止继续填写');
  if(!eq(expected,e.v)){hit(e.el);if(!ok(e))throw Error('控件变化');apply();changed.push(id)}
 }
 await new Promise(r=>setTimeout(r,120));
 const mismatch=jobs.filter(x=>!ok(x.e,false)||!eq(value(x.e.el),x.expected)).map(x=>x.id);
 return {changed,mismatch,verified:jobs.length-mismatch.length};
};
const fingerprint=()=>JSON.stringify(targets().map(el=>[keys(el),row(el),value(el)]));
const before=fingerprint();
const verify=(id,commit)=>{
 const e=lookup(id);
 if(e.el.matches('input:not([type=button]):not([type=submit]):not([type=checkbox]):not([type=radio]),select,textarea')||e.el.isContentEditable)throw Error('此处只允许可点击控件');
 if(!commit&&operation(e.el,e.key)==='commit')throw Error('请单独核对发送或提交授权，使用 web_act 的 commit');
 hit(e.el);
 if(!ok(e)||row(e.el)!==e.row||commit&&before!==fingerprint())throw Error('页面发生变更，未点击');
 if(commit&&e.el.form&&Array.from(e.el.form.elements).some(f=>f.willValidate&&!f.validity.valid))throw Error('存在无效必填项，未提交');
 return e;
};
return {describe,fill,status,
 file:id=>{const e=lookup(id);if(e.el.type!=='file'||e.el.files.length)throw Error('仅支持空的文件输入框');hit(e.el);return e.el},
 check:id=>{const e=verify(id,true);return {name:e.key[1],row:e.row,receipt:status(),text:document.body.innerText.slice(0,60000)}},
 press:(id,commit)=>{const e=verify(id,commit);e.el.click();return true}
};
"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authorization_must_come_from_goal() {
        assert!(allow("确认后发送这封邮件", "发送这封邮件", "已发送"));
        for t in ["不要发送这封邮件", "仅存草稿", "仅仅阅读记录", "另一个要求"]
        {
            assert!(!allow(t, "发送这封邮件", "已发送"))
        }
        assert!(!allow("查看邮件", "查看邮件", "已发送"));
        assert!(!allow("请发送邮件", "发送邮件", " "));
    }
    #[test]
    fn web_tool_names_distinct() {
        let tools = tools();
        let names: HashSet<_> = tools
            .iter()
            .map(|v| v["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, HashSet::from(["web_scan", "web_act"]));
        assert!(
            tools
                .iter()
                .all(|t| t["function"]["parameters"]["additionalProperties"] == false)
        );
    }
    #[test]
    fn schema_stable_per_task() {
        let mut lookup = tools();
        specialize(&mut lookup, "在 https://example.test/ 查询");
        let props = &lookup[1]["function"]["parameters"]["properties"];
        assert!(props.get("paths").is_none() && props.get("authorization").is_none());
        let mut send = tools();
        specialize(&mut send, r"给小张发送一次 C:\report.xlsx");
        assert!(
            send[1]["function"]["parameters"]["properties"]
                .get("paths")
                .is_some()
        );
        assert_ne!(lookup, send);
        let same = send.clone();
        specialize(&mut send, r"给小张发送一次 C:\report.xlsx");
        assert_eq!(send, same);
    }
    #[test]
    fn refuse_unknown_file() {
        assert!(attachment_paths(&json!(["../../x"]), "../../x").is_err());
        assert!(attachment_paths(&json!([]), "").is_err());
    }
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires a new disposable local Chromium profile"]
fn isolated_form_guards() -> Result<(), String> {
    let base = std::env::var_os("FAIRY_WEB_TEST_ROOT")
        .map(PathBuf::from)
        .ok_or("missing test root")?;
    if !base.is_absolute() || base.exists() {
        return Err("Use a fresh absolute directory".into());
    }
    std::fs::create_dir(&base).map_err(|e| e.to_string())?;
    let stop = AtomicBool::new(false);
    let mut c = CdpSession::launch_preview(&base.join("profile"), &stop)?;
    c.eval_value(r#"document.body.innerHTML='<input aria-label="amount" value="9"><input type=password value="sample-secret"><input disabled><select><option>A</option><option>B</option><option>B</option></select><input type="file"><input type="file"><button>发送</button><button>预览</button><output>旧回执</output>';window.attempts=0;document.querySelector("button").onclick=()=>{attempts++;document.querySelector("output").textContent="投递成功"};true"#)?;
    let scan = c.web("web_scan", &json!({}), "", &stop)?;
    assert!(!scan.contains("sample-secret") && scan.contains("amount"));
    assert!(
        c.web(
            "web_act",
            &json!({"op":"commit","view":1,"id":7,"authorization":"发送","receipt":"投递成功"}),
            "发送",
            &stop
        )
        .is_err()
    );
    assert!(
        c.web(
            "web_act",
            &json!({"op":"fill","view":1,"fields":[{"id":2,"value":"bad"}]}),
            "",
            &stop
        )
        .is_err()
    );
    assert!(
        c.web(
            "web_act",
            &json!({"op":"fill","view":0,"fields":[{"id":1,"value":"bad"}]}),
            "",
            &stop
        )
        .is_err()
    );
    assert_eq!(c.eval_value("attempts")?, 0);
    for (id, v) in [
        (2, json!("x")),
        (3, json!("x")),
        (4, json!("B")),
        (1, json!("1")),
        (501, json!("x")),
    ] {
        let view = c.flow.seq;
        assert!(
            c.web(
                "web_fill",
                &json!({"view":view,"fields":[{"id":1,"value":"0"},{"id":id,"value":v}]}),
                "",
                &stop
            )
            .is_err()
        );
        assert_eq!(c.eval_value("document.querySelector('input').value")?, "9");
    }
    let f = base.join("sample.txt");
    std::fs::write(&f, "sample").map_err(|e| e.to_string())?;
    let path = f.to_str().ok_or("path")?.to_string();
    assert!(attachment_paths(&json!([path]), &format!("{}-old", path)).is_err());
    assert!(c.upload_file(0, None, &[path.clone()]).is_err());
    assert!(c.upload_file(1000, Some(1), &[path.clone()]).is_err());
    let view = c.flow.seq;
    assert!(
        c.web(
            "web_attach",
            &json!({"view":view,"id":5,"paths":[path]}),
            "仅查看网页",
            &stop
        )
        .is_err()
    );
    assert_eq!(
        c.eval_value("document.querySelector('input[type=file]').files.length")?,
        0
    );
    let view = c.flow.seq;
    c.eval_value(
        "let old=document.querySelector('input'); old.replaceWith(old.cloneNode(true));true",
    )?;
    assert!(
        c.web(
            "web_fill",
            &json!({"view":view,"fields":[{"id":1,"value":"10"}]}),
            "",
            &stop
        )
        .is_err()
    );
    assert_eq!(c.eval_value("document.querySelector('input').value")?, "9");
    assert!(
        c.web("web_press", &json!({"view":view,"id":8}), "", &stop)
            .is_err()
    );
    c.eval_value("const cover=document.createElement('div');cover.style='position:fixed;inset:0;z-index:50';document.body.append(cover);true")?;
    let view = c.flow.seq;
    assert!(
        c.web("web_press", &json!({"view":view,"id":8}), "", &stop)
            .is_err()
    );
    c.eval_value("cover.remove();true")?;
    let view = c.flow.seq;
    assert!(
        c.web("web_press", &json!({"view":view,"id":7}), "", &stop)
            .is_err()
    );
    let commit = |view: u64, receipt: &str| json!({"view":view,"id":7,"authorization":"发送一次","receipt":receipt});
    let auth = "请发送一次";
    let view = c.flow.seq;
    assert!(
        c.web(
            "web_commit",
            &commit(view, "投递成功"),
            "只存草稿，不要发送一次",
            &stop
        )
        .is_err()
    );
    let view = c.flow.seq;
    assert!(
        c.web("web_commit", &commit(view, "旧回执"), auth, &stop)
            .is_err()
    );
    let view = c.flow.seq;
    c.eval_value("document.querySelector('input').value='changed';true")?;
    assert!(
        c.web("web_commit", &commit(view, "投递成功"), auth, &stop)
            .is_err()
    );
    assert_eq!(c.eval_value("attempts")?, 0);
    let view = c.flow.seq;
    c.web("web_commit", &commit(view, "投递成功"), auth, &stop)?;
    let view = c.flow.seq;
    assert!(
        c.web("web_commit", &commit(view, "重复投递"), auth, &stop)
            .is_err()
    );
    assert_eq!(c.eval_value("attempts")?, 1);
    let view = c.flow.seq;
    c.tabs("new", None, None, &stop)?;
    assert!(
        c.web("web_press", &json!({"view":view,"id":8}), "", &stop)
            .is_err()
    );
    Ok(())
}
