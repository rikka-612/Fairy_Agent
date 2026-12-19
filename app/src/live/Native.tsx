import {useCallback,useEffect,useRef,useState} from "react";
import {invoke} from "@tauri-apps/api/core";
import {listen} from "@tauri-apps/api/event";
import Bar from "./Bar";
import {useSpeech} from "../Voice";
import Canvas from "./Canvas";
import type {Board,Command,Side,Tool,View} from "./types";

type State = Omit<View,"board"> & {board_version:number};
type Frame = {board:Board;epoch:number;tool:Tool|null;focus:boolean};
const empty:Frame={board:{version:0,marks:[]},epoch:0,tool:null,focus:false};

export default function LiveWindow({ink}:{ink:boolean}) {
  const [state,update]=useState<State>();
  const session=useRef<number>(0);
  const [surface,render]=useState(empty);
  const [side,move]=useState<Side>("center");
  const [focus,compose]=useState(0);
  const [escape,esc]=useState(0);
  const [notice,warn]=useState("");
  const epoch=useRef(0);
  const current=useCallback((s:State|null)=>{
    if (!s || (session.current && session.current!==s.session)) return;
    session.current=s.session;
    update(prev=>prev && prev.sequence>s.sequence ? prev : s);
  },[]);
  const display=useCallback((f:Frame|null)=>{
    if (!f || f.epoch < epoch.current) return;
    epoch.current=f.epoch;
    render(prev=>prev.epoch===f.epoch && prev.board.version>f.board.version ? prev : f);
    if (!ink && f.focus) compose(n=>n+1);
  },[ink]);
  const sync=useCallback(async(cmd:object)=>{
    const f=await invoke<Frame|null>("live_surface",{session:session.current,cmd});
    display(f);
  },[display]);

  useEffect(()=>{
    let mounted=true;
    let timer=0, voiceTimer=0;
    async function tick() {
      if (!mounted) return;
      try {await sync({op:"tick"});}
      catch(e){if(mounted) warn(String(e));}
      if (mounted) timer=window.setTimeout(tick,160);
    }
    const events=ink ? [
      listen<Frame>("live:canvas",e=>display(e.payload)),
    ] : [
      listen<State>("live:state",e=>current(e.payload)),
      listen("live:compose",()=>compose(n=>n+1)),
      listen("live:escape",()=>esc(n=>n+1)),
      listen("live:collapse",()=>esc(n=>n+1)),
      listen<string>("live:notice",e=>warn(e.payload)),
      listen<{session:number;message:string}>("live:voice_reply",({payload})=>{
        if (session.current!==payload.session) return;
        clearTimeout(voiceTimer);
        warn(payload.message);
        voiceTimer=window.setTimeout(()=>warn(old=>old===payload.message ? "" : old),5500);
      }),
    ];
    async function start(){
      await Promise.all(events);
      const view=await invoke<State|null>("live_state");
      if(!mounted || !view) return;
      current(view);
      await sync({op:"sync"});
      if(!ink) void tick();
    }
    void start().catch(e=>warn(String(e)));
    return ()=>{mounted=false;clearTimeout(timer);clearTimeout(voiceTimer);events.forEach(e=>void e.then(un=>un()));};
  },[ink,current,display,sync]);
  useEffect(()=>{
    if (ink || !state || state.board_version===surface.board.version) return;
    void sync({op:"sync"}).catch(e=>warn(String(e)));
  },[state?.board_version,ink,sync,surface.board.version]);
  const resize=useCallback((width:number,height:number)=>{
    void invoke("live_place",{width,height,side}).catch(e=>warn(String(e)));
  },[side]);
  const send=useCallback(async (cmd:Command)=>{
    warn("");
    const sessionId=session.current;
    const call=async (name:string,args:object={})=>{
      current(await invoke<State>(name,{session:sessionId,...args}));
    };
    switch(cmd.op){
      case "input":return call("live_input",{message:cmd.message});
      case "stop":return call("live_stop");
      case "exit":return invoke<void>("live_close",{session:sessionId});
      case "move":move(cmd.side);return;
      case "edit":return sync({...cmd,epoch:epoch.current});
      default:return sync(cmd);
    }
  },[current,sync]);
  const voice=useSpeech(state?.session,undefined,!ink && !!state);
  if (!state) return null;
  if (ink) return <Canvas key={surface.epoch} tool={surface.tool} marks={surface.board.marks}
    add={shape=>void send({op:"edit",edit:{op:"add",shape}}).catch(e=>{
      void invoke("live_surface",{session:session.current,cmd:{op:"notice",text:String(e)}});
    })}/>;
  return <Bar voice={voice} view={{...state,board:surface.board}} tool={surface.tool} send={send}
    notice={notice} side={side} resize={resize} focus={focus} escape={escape}/>;
}
