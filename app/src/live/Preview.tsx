// Local, offline design fixture. This entry is never imported by the Tauri application.
import {useEffect, useRef, useState} from "react";
import { createRoot } from "react-dom/client";
import Bar from "./Bar";
import Canvas from "./Canvas";
import {Icon} from "./Icon";
import type { Command, View, Mark, Tool, Side, Shape } from "./types";
import "./preview.css";

const slides = [
  {title:"潮汐之间", caption:"IN BETWEEN TIDES", edition:"海岸观察手记   /   01", color:"#143e46", size:88},
  {title:"沿岸的风", caption:"WINDS OF THE COAST", edition:"自然研究   /   02", color:"#253456", size:80},
  {title:"落日时分", caption:"THE LAST LIGHT", edition:"观测记录   /   03", color:"#6d2f25", size:80},
];
function Coast({index}: {index:number}) {
  const id = "coast"+index;
  return <svg className="sea" viewBox="0 0 1200 675" aria-hidden="true">
    <defs>
      <linearGradient id={id+"s"} x2="0" y2="1">
        <stop stopColor={["#a7d2d7","#bccce8","#f4c599"][index]}/><stop offset=".63" stopColor="#f8f0d7"/></linearGradient>
      <linearGradient id={id+"w"} x2="0" y2="1"><stop stopColor="#87c4bf"/><stop offset="1" stopColor="#126374"/></linearGradient>
      <filter id={id+"n"}><feTurbulence type="fractalNoise" baseFrequency=".57" numOctaves="3" stitchTiles="stitch"/></filter>
    </defs>
    <path fill={`url(#${id}s)`} d="M0 0h1200v675H0z"/>
    <circle cx={855+index*67} cy={219+index*40} r="87" fill="#f76d47"/>
    <path d="M634 241q49-8 65-3l19 1q20-10 79-4l133 6ZM963 176l121-5 91 5ZM330 331l130-7 70 3 121 4Z" fill="#fff6df" opacity=".75"/>
    <path d="M0 402l174-45 43 1 33-7 32 5 121 38 46 5 20 12 210 27H0M650 419l110-28 48-4 59-23 110-13 191-108 32 7v190Z" fill="#8eb5b2"/>
    <path fill={`url(#${id}w)`} d="M0 413h1200v262H0z"/>
    <path d="M0 334l92 6 32 25 91 18 40 38 118 6-145 7 56 5 16 14 92 8 41 11H0z" fill="#478b90"/>
    <path d="M0 429l126 24 59 22 18 3 25 22 129 12 46 10H0z" fill="#186071"/>
    <g fill="#ffedbe">{Array.from({length:48},(_,i)=>
      <rect key={i} x={832+Math.sin(i*13)*i*2} y={416+i*4.2} width={8+Math.sin(i*7)*12+i} height={i%4===0?2:1} opacity={.9-i*.013}/>)}</g>
    <g stroke="#d9e8da" strokeWidth="1.7" opacity=".75">{Array.from({length:85},(_,i)=>
      <path key={i} d={`M${(i*937)%1200} ${419+(i*131)%246}h${7+i%12*5}`}/>)}</g>
    <path d="M1200 271l-97 19-33 29-60 3-44 41-61 8-22 28-52 6-18 18 104 9 127 29 156 8Z" fill="#3c8585"/>
    <path d="M1200 290l-100 56-90 60-22 34-56 20-20 23-72 31 148 10 212-8Z" fill="#15515a"/>
    <path d="M1200 356l-95 81-27 77-98 36-44 45-135 20-109 60h508Z" fill="#0e3a47"/>
    <path d="M1200 351l-135 73-32 41-81 17-89 37 13 12 129-17 49 8 71-40Z" fill="#31706a"/>
    <g transform="translate(1051 292)">
      <path fill="#ffefd2" d="M-10 0h20l12 136h-44z"/><path fill="#e18a5c" d="M0 0h10l12 136H7z"/>
      <path fill="#174452" d="M-17 0v-6h4v-19l13-10 13 10v19h4v6Zm15 40h5v12h-5zm-2 68h9v28h-9z"/>
      <path fill="#ffcf74" d="M-9-21H9v13H-9z"/><path fill="#e5523d" d="M-16 -24 0-37l16 13zM-12 12h23l2 15h-26Z"/>
    </g>
    <path d="M0 537l79 9 75 36 111 14 36 39 67 7 41 33H0" fill="#113949"/>
    <path d="M0 557l70-2 58 38-84-10Z" fill="#518275"/>
    <g stroke="#26545b" strokeWidth="3" fill="none">{[[580,214],[655,148],[705,181],[610,177]].map(([x,y],i)=>
      <path key={i} transform={`translate(${x} ${y}) scale(${.58+i*.13})`} d="M-21-7q13 0 21 9Q5-11 20-14"/>)}</g>
    <rect width="100%" height="100%" opacity=".14" filter={`url(#${id}n)`}/>
  </svg>;
}
function Slide({slide:s, index}: {slide:typeof slides[number]; index:number}) {
  return <div className="paper"><Coast index={index}/>
    <div className="edition">{s.edition}</div>
    <div className="headline" style={{color:s.color,fontSize:s.size/12+"cqw"}}>{s.title}</div>
    <div className="caption">{s.caption}</div>
  </div>;
}
const init:View = {session:1,sequence:0,activity:"waiting",recent:[],pending:0,current:null,
  tasks:[],question:"",dispatch_held:false,board:{version:0,marks:[]}};
const examples = ["把标题调大", "再换成红色", "圈出太阳", "写个检查清单"];
function Demo() {
  const [deck,update]=useState(slides);
  const [index,select]=useState(0);
  const [tool,setTool]=useState<Tool|null>(null);
  const [side,move]=useState<Side>("center");
  const [state,set]=useState(init);
  const [focus,edit]=useState(0);
  const [closed,close]=useState(false);
  const [present,play]=useState(false);
  const slide=useRef<HTMLDivElement>(null);
  const serial=useRef(0);
  const timer=useRef(0);
  const push=(text:string)=>set(s=>({...s,activity:"waiting",dispatch_held:false,recent:[...s.recent,"Fairy · "+text].slice(-8)}));
  const mark=(shape:Shape,user=false):Mark=>({...shape,user,id:String(++serial.current)});
  function change(marks:Mark[]) {
    set(s=>({...s,board:{marks,version:s.board.version+1}}));
  }
  function point(a:number,b:number):[number,number] {
    const r=slide.current!.getBoundingClientRect();
    return [Math.round((r.x+a*r.width)*1000/innerWidth),Math.round((r.y+b*r.height)*1000/innerHeight)];
  }
  function circleSun(){
    const x=(855+index*67)/1200, y=(219+index*40)/675;
    change([mark({kind:"oval",color:"blue",points:[point(x-.09,y-.16),point(x+.09,y+.16)],pin:true}),
      mark({kind:"arrow",color:"blue",points:[point(x-.23,y-.12),point(x-.091,y-.04)],text:"太阳",pin:true})]);
  }
  useEffect(()=>{
    function reset(){set(s=>({...s,board:{marks:[],version:s.board.version+1}}));}
    window.addEventListener("resize",reset);
    return ()=>{window.removeEventListener("resize",reset);clearTimeout(timer.current);};
  },[]);
  const marks=state.board.marks;
  useEffect(()=>{
    const due = marks.map(m=>m.until ?? Infinity).reduce((a,b)=>Math.min(a,b),Infinity);
    if(!Number.isFinite(due))return;
    const expiry=window.setTimeout(()=>change(marks.filter(m=>!m.until || m.until>Date.now())),Math.max(0,due-Date.now()));
    return ()=>clearTimeout(expiry);
  },[marks]);
  // Deliberately small set of fixture transitions, no network or desktop access.
  function run(message:string) {
    clearTimeout(timer.current);
    set(s=>({...s,activity:"working",dispatch_held:true}));
    timer.current=window.setTimeout(()=>{
      if (/清空|清除/.test(message)) {change([]);push("标注已清空。");return;}
      if (/太阳/.test(message)){circleSun();push("圈好了，原稿没有改动。");return;}
      if (/清单/.test(message)){
        change([...marks,mark({kind:"list",color:"green",points:[point(.6,.52)],text:"[x] 封面插图\n[ ] 核对标题\n[ ] 导出演示文稿",pin:true})]);
        push("检查清单放在右边了。");return;
      }
      if (/停|算了/.test(message)){push("已停止，等你继续。");return;}
      const active=deck[index], next={...active};
      if (/大/.test(message)) next.size=Math.min(next.size+14,134);
      if (/小/.test(message)) next.size=Math.max(next.size-14,48);
      if (/红/.test(message)) next.color="#c63931";
      if (/蓝/.test(message)) next.color="#254db9";
      if (/还原/.test(message)) Object.assign(next,slides[index]);
      if(next.color===active.color && next.size===active.size) {push("这是离线演示，可以试试下方指令，或用画笔在屏幕上标注。");return;}
      update(items=>items.map((s,i)=>index===i?next:s));
      push(next.color!==active.color?"已更新标题颜色。":"标题已调整为 "+next.size+" 磅。");
    },1200);
  }
  async function send(cmd:Command) {
    switch(cmd.op){
      case "move":move(cmd.side);break;
      case "exit":case "stop":
        clearTimeout(timer.current);setTool(null);
        if(cmd.op==="exit"){close(true);set(init);edit(0);}else push("已停止，等你继续。");break;
      case "tool":setTool(cmd.tool);break;
      case "input":run(cmd.message);break;
      case "edit":{
        const e=cmd.edit;
        if(e.op==="add")change([...marks,mark(e.shape,true)]);
        else if(e.op==="clear")change([]);
        else if(e.op==="undo")change(marks.slice(0,-1));
        else if(e.op==="remove")change(marks.filter(m=>m.id!==e.id));
        else if(e.op==="pin")change(marks.map(m=>m.id===e.id?{...m,pin:!m.pin,until:m.pin?Date.now()+12000:undefined}:m));
      }
    }
  }
  function switchPage(i:number) {clearTimeout(timer.current);select(i);set(init);}
  return <main className="fl-demo" data-present={present}>
    <header><span className="deck-icon"><svg width="19" height="19" viewBox="0 0 20 20" fill="none" stroke="white" strokeWidth="1.35">
      <rect x="2" y="3" width="16" height="11" rx="2"/><path d="M10 14v4m-4 0h8M5 10l3-3 3 2 4-3"/></svg></span>
      <strong>海岸观察手记</strong><small>演示文稿</small>
      <button onClick={()=>{play(!present);change([]);}}>{present?"结束放映":"▶　放映"}</button><b>R</b>
    </header>
    <div className="work-area">
      <aside>{deck.map((s,i)=><button key={i} data-current={i===index} onClick={()=>switchPage(i)}><small>0{i+1}</small><Slide slide={s} index={i}/></button>)}</aside>
      <section><div className="page" ref={slide}><Slide slide={deck[index]} index={index}/></div>
        <div className="page-info"><span>0{index+1}　/　03</span><span>标题　{deck[index].size} pt　<i style={{background:deck[index].color}}/>　{deck[index].color.toUpperCase()}</span></div>
      </section>
    </div>
    <footer><strong>Fairy Live <small>离线交互预览</small></strong>{closed?
      <button onClick={()=>close(false)}>重新进入 Live</button>:<>
      {examples.map((s,i)=><button key={s} onClick={()=>run(s)}>{i>1&&<Icon name={i===2?"oval":"text"} size={14}/>}{s}</button>)}
      <button title="恢复预览" aria-label="恢复预览" onClick={()=>{update(slides);switchPage(0);move("center");setTool(null);}}><Icon name="undo" size={16}/></button></>}
    </footer>
    {!closed&&<><Canvas tool={tool} marks={marks} add={shape=>void send({op:"edit",edit:{op:"add",shape}})}/>
      <Bar demo view={state} side={side} tool={tool} send={send} focus={focus} escape={0}/></>}
  </main>;
}
createRoot(document.getElementById("root")!).render(<Demo/>);
