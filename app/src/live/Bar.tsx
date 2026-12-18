import {useCallback, useEffect, useLayoutEffect, useRef, useState} from "react";
import { FairyEye } from "../FairyEye";
import type {useSpeech} from "../Voice";
import {Icon, type IconName} from "./Icon";
import {colors, labels, sideFor, type View, type Tool, type Command, type Mode, type Color, type Side} from "./types";
import "./live.css";

function Button({icon, label, on, press, disabled}: {
  icon: IconName; label: string; on?: boolean; press: () => void; disabled?: boolean;
}) {
  return <button type="button" title={label} aria-label={label} aria-pressed={on} disabled={disabled}
    onClick={press}><Icon name={icon}/></button>;
}

export default function Bar({view, tool, send, side, resize, focus, escape, notice, voice, demo=false}: {
  view: View; tool: Tool | null; send: (cmd: Command) => Promise<void>; side: Side;
  resize?: (width: number, height: number) => void;
  focus: number; escape: number; notice?: string; demo?: boolean;
  voice?: ReturnType<typeof useSpeech>;
}) {
  const input = useRef<HTMLTextAreaElement>(null);
  const wrap = useRef<HTMLDivElement>(null);
  const drag = useRef<number | null>(null);
  const [editing, setEditing] = useState(false);
  const [value, setValue] = useState("");
  const [menu, setMenu] = useState(false);
  const [error,setError] = useState("");
  const [expanded, showMore] = useState(false);
  const [visible, show] = useState(true);
  const [sending, setSending] = useState(false);
  const current = view.tasks.find(t=>t.id===view.current);
  const approval = current?.phase==="approval" && !view.dispatch_held;
  const question = !view.dispatch_held && (view.question || current?.question);
  const working = view.activity==="working";
  const marks = view.board.marks;
  const listening = voice && ["starting","recording","transcribing"].includes(voice.phase);
  const cancelSpeech=voice?.cancel;
  const micLabel=voice?.phase==="transcribing" ? "等待最后一句定稿" :
    listening ? "关闭麦克风并提交最后一句" : "开启豆包实时转写，定稿后自动发送";
  useEffect(()=>{if (voice?.error) setError(voice.error);},[voice?.error]);
  const latest = view.recent[view.recent.length-1]?.replace(/^Fairy · /,"");
  const reply = view.feedback ?? (current?.result || latest);
  const message = approval ? current?.objective : error || notice || question || (working ? "" : reply);
  const status = voice?.partial || (voice?.phase==="starting" ? "正在打开麦克风…" :
    voice?.phase==="transcribing" ? "正在定稿…" :
    approval ? "请确认" : question ? "等你回复" :
    listening && !working ? "正在听…" :
    view.dispatch_held ? "正在理解…" : working ? current?.objective || "正在处理…" : "Fairy Live");

  const act = useCallback(async (cmd: Command) => {
    setError("");
    try { await send(cmd); return true; }
    catch (e) { setError(String(e)); return false; }
  },[send]);
  const compose = useCallback(() => {
    cancelSpeech?.();
    if (tool && demo) void act({op:"tool",tool:null});
    setMenu(false);
    setEditing(true);
    void act({op:"focus"});
    requestAnimationFrame(()=>input.current?.focus());
  }, [act,tool,demo,cancelSpeech]);
  function collapse() {
    setEditing(false);setMenu(false);
    void act({op:"release"});
  }
  async function submit() {
    const message = value.trim();
    if (!message || sending) return;
    setSending(true);
    if (await act({op:"input",message})) {
      setValue(v=>v.trim()===message ? "" : v);
      setEditing(false);
    } else input.current?.focus();
    setSending(false);
  }
  function arm(mode: Mode, color: Color=tool?.color || "blue", text=tool?.text || "") {
    cancelSpeech?.();
    setMenu(false);setEditing(false);
    void act({op:"tool",tool:{mode,color,text}});
  }
  function stop() {
    void act({op:"stop"}).then(ok=>{ if(ok){cancelSpeech?.();void act({op:"release"});} });
    setEditing(false); setMenu(false);
  }

  // WebView2 can suspend ResizeObserver while a newly shown drawing
  // surface covers the previous frame. Size synchronously after React commits.
  const placed = useRef("");
  const place = useCallback(()=>{
    const el=wrap.current;
    if (!el || !resize) return;
    const key=[side,el.offsetWidth,el.offsetHeight].join("/");
    if (placed.current===key) return;
    placed.current=key;
    resize(el.offsetWidth,el.offsetHeight);
  },[resize,side]);
  useLayoutEffect(place);
  useLayoutEffect(()=>{
    if (!resize) return;
    const observer=new ResizeObserver(place);
    observer.observe(wrap.current!);
    return ()=>observer.disconnect();
  },[resize,place]);
  useEffect(()=>{
    show(true); showMore(false);
    if (!message || approval || question || error || notice) return;
    const timer = window.setTimeout(()=>show(false), 7000);
    return ()=>clearTimeout(timer);
  },[message, approval, question, error, notice, view.recent.length]);
  const lastFocus=useRef(0);
  useEffect(()=>{
    if (focus !== lastFocus.current) { lastFocus.current=focus; compose(); }
  },[focus,compose]);
  const lastEsc = useRef(0);
  const seen = useRef(0);
  useEffect(()=>{
    function esc() {
      const t=performance.now();
      if (working && lastEsc.current && t-lastEsc.current<550) {
        lastEsc.current=0;stop();return;
      }
      lastEsc.current=t;
      if (listening) cancelSpeech?.();
      else if (tool) void act({op:"tool",tool:null});
      else if (editing || menu) collapse();
      else show(false);
    }
    const handler = (e: KeyboardEvent) => {
      if (e.isComposing || e.repeat || e.defaultPrevented) return;
      if (e.key==="Escape") {e.preventDefault(); esc();}
      if (tool && (e.ctrlKey || e.metaKey) && e.key.toLowerCase()==="z" && !(e.target instanceof HTMLInputElement)) {
        e.preventDefault();void act({op:"edit",edit:{op:"undo"}});
      }
      if (demo && e.altKey && e.shiftKey && e.code==="KeyL") { e.preventDefault();compose(); }
    };
    if (escape !== seen.current) {seen.current=escape;esc();}
    const blur=()=>{if(!demo && editing && !sending && !tool) collapse();};
    window.addEventListener("keydown",handler);window.addEventListener("blur",blur);
    return ()=>{window.removeEventListener("keydown",handler);window.removeEventListener("blur",blur);};
  });
  const modes: Mode[] = ["pen","oval","box","arrow","highlight","text"];
  return <div ref={wrap} className="fl-wrap" data-side={side} data-demo={demo}>
    <div className="fl-pill" data-open={editing}>
      <button className="fl-grip" title="拖到顶部左侧、中央或右侧" aria-label="移动浮条"
        onPointerDown={e=>{drag.current=e.screenX;e.currentTarget.setPointerCapture(e.pointerId);}}
        onPointerUp={e=>{
          if (drag.current!==null && Math.abs(drag.current-e.screenX)>5) {
            const screenLeft = (window.screen as Screen & {availLeft?:number}).availLeft || 0;
            const ratio=demo ? e.clientX/innerWidth : (e.screenX-screenLeft)/screen.availWidth;
            void act({op:"move",side:sideFor(ratio)});
          }
          drag.current=null;
        }}>
        <FairyEye size={32} state={working?"thinking":approval||question?"alert":"idle"}/>
        <Icon name="drag" size={18}/>
      </button>
      {editing ? <>
        <textarea autoFocus rows={1} ref={input} aria-label="Live 指令" placeholder={working?"随时补充，或换一件事…":"想让我做什么？"}
          maxLength={4096} value={value} onChange={e=>setValue(e.target.value)}
          onKeyDown={e=>{
            if (e.nativeEvent.isComposing || e.keyCode===229) return;
            if(e.key==="Enter" && !e.shiftKey){e.preventDefault();void submit();}
          }}/>
        <Button icon="send" label="发送" disabled={!value.trim() || sending} press={()=>void submit()}/>
        <Button icon="hide" label="收起输入框" press={collapse}/>
      </> : <button className="fl-status" title="输入指令 · Alt + Shift + L" onClick={compose}>
        {status}</button>}
      {voice && !editing && !tool && <button className="fl-mic" aria-label={micLabel}
        title={micLabel} aria-pressed={!!listening} disabled={voice.phase==="transcribing"}
        onMouseDown={e=>e.preventDefault()}
        onClick={()=>{setError("");setMenu(false);voice.toggle();}}>
        {listening ? <span aria-hidden="true" className="fl-meter">{[.32,.76,1,.55,.82].map((v,i)=>
          <i key={i} style={{height:4+v*(5+voice.level*13)}}/>)}</span> : <Icon name="mic"/>}
      </button>}
      {working && <Button icon="stop" label="停止任务 · 连按两次 Esc" press={stop}/>}
      <span className="fl-divider"/>
      <Button icon="pen" label={tool?"完成标注":"屏幕标注"} on={!!tool} press={()=>{
        if(tool) void act({op:"tool",tool:null}); else arm("pen");
      }}/>
      <Button icon="menu" label="更多" on={menu} press={()=>{
        if (tool) void act({op:"tool",tool:null});
        setMenu(!menu);
      }}/>
    </div>
    {tool && <div className="fl-tools fl-panel">
      <div className="fl-row">
        {modes.map(m=><Button key={m} icon={m} label={labels[m]} press={()=>arm(m)} on={tool.mode===m}/>)}
        <span className="fl-divider"/>
        {(Object.keys(colors) as Color[]).map((c,i)=><button key={c} className="fl-color"
          aria-label={["蓝色","珊瑚红","绿色","黄色"][i]} aria-pressed={tool.color===c}
          onClick={()=>arm(tool.mode,c)}><i style={{background:colors[c]}}/></button>)}
        <Button icon="undo" label="撤销标注" disabled={!marks.length} press={()=>void act({op:"edit",edit:{op:"undo"}})}/>
        <Button icon="bin" label="清空标注" disabled={!marks.length} press={()=>void act({op:"edit",edit:{op:"clear"}})}/>
        <button className="fl-done" aria-label="完成" onClick={compose}>完成</button>
      </div>
      {tool.mode==="text" && <input autoFocus defaultValue={tool.text} placeholder="输入文字，再点击画面放置" aria-label="标注文字" maxLength={240}
          onChange={e=>arm("text",tool.color,e.target.value)}/>}
    </div>}
    {menu && <div className="fl-menu fl-panel">
      <button onClick={compose}><Icon name="message"/>输入指令 <small>Alt ⇧ L</small></button>
      {reply && <button onClick={()=>{setMenu(false);show(true);showMore(true);}}><Icon name="undo"/>查看上条回复</button>}
      {!!marks.length && <div className="fl-marks">{marks.map(m=><div key={m.id} className="fl-row">
        <span style={{color:colors[m.color || "blue"]}}>●</span>
        <span title={m.text}>{m.text || labels[m.kind]}</span>
        <Button label={m.pin?"取消固定":"固定标注"} on={!!m.pin} icon="pin" press={()=>void act({op:"edit",edit:{op:"pin",id:m.id}})}/>
        <Button label="移除标注" icon="close" press={()=>void act({op:"edit",edit:{op:"remove",id:m.id}})}/>
      </div>)}</div>}
      {marks.length>0 && <button onClick={()=>void act({op:"edit",edit:{op:"clear"}})}><Icon name="bin"/>清空标注</button>}
      <button className="fl-exit" aria-label="退出 Live" onClick={()=>void act({op:"exit"})}><Icon name="exit"/>退出 Live</button>
    </div>}
    {!menu && (!tool || error || notice) && (visible || approval || question || expanded) && message &&
      <div key={message} className="fl-bubble fl-panel" role="status">
        {approval && <><strong>允许操作 {current?.app}？</strong>{(error||notice) && <div>{error||notice}</div>}</>}
        <div className="fl-reply" data-long={expanded||approval||!!question}>{message}
          {approval && current && <div>{[current.target,...current.acceptance].filter(s=>s && s!==message).join(" · ")}</div>}
        </div>
        {!approval && !question && <Button icon="close" label="收起回复" press={()=>{show(false);showMore(false);setError("");}}/>}
        {approval ? <div className="fl-actions">{[false,true].map(allow=><button key={String(allow)}
          onClick={()=>void act({op:"approval",task:current!.id,allow})}>{allow?"允许":"取消"}</button>)}</div>
          : question ? <button className="fl-link" onClick={compose}>回复</button>
          : (message.length>72 || message.includes("\n")) && <button className="fl-link" onClick={()=>showMore(!expanded)}>{expanded?"收起":"展开"}</button>}
      </div>}
  </div>;
}
