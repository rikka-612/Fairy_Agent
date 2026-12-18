import { useEffect, useMemo, useRef, useState } from "react";
import type { PointerEvent } from "react";
import { colors, sample } from "./types";
import type { Mark, Point, Shape, Tool } from "./types";
import katex from "katex";

function Formula({text}: {text: string}) {
  const html = useMemo(() => katex.renderToString(text, {
    output: "mathml", throwOnError: false, trust: false, maxExpand: 128, maxSize: 6, strict: "ignore",
  }), [text]);
  return <span dangerouslySetInnerHTML={{__html: html}} />;
}

function Drawing({shape: s, w, h}: {shape: Shape; w: number; h: number}) {
  const pts = s.points.map(([a, b]) => [a*w/1000,b*h/1000]);
  const [[x,y]] = pts;
  const [b,c] = pts[pts.length-1];
  const [left,top,width,height] = [Math.min(x,b),Math.min(y,c),Math.abs(x-b),Math.abs(y-c)];
  const color = colors[s.color || "blue"];
  const text = s.text || "";
  const angle = Math.atan2(c-y,b-x);
  const wing = (n: number) => [b - 14 * Math.cos(angle+n), c - 14 * Math.sin(angle+n)];
  const inline = ["text","formula","list"].includes(s.kind);
  return <>
    {!inline && <svg width="100%" height="100%" fill="none" stroke={color} strokeWidth="3.5"
      strokeLinecap="round" strokeLinejoin="round" className="fl-lines">
      {s.kind === "oval" ? <ellipse cx={left+width/2} cy={top+height/2} rx={width/2} ry={height/2}/>
        : s.kind === "box" ? <rect x={left} y={top} width={width} height={height} rx="7"/>
        : s.kind === "highlight" ? <rect x={left} y={top} width={width} height={height} fill={color} fillOpacity=".27" strokeWidth="1" rx="4"/>
        : <><polyline points={pts.join(" ")}/>
          {s.kind === "arrow" && <polyline points={[wing(.49),[b,c],wing(-.49)].join(" ")}/>}</>}
    </svg>}
    {text && <div className="fl-note" style={{
      left: Math.max(4, Math.min(x, w-48)), top: Math.max(4,Math.min(inline ? y : y-46,h-42)),
      maxWidth: Math.max(44,Math.min(350, w-x-6)), borderColor:color,
      transform: x > w*.64 ? "translateX(-85%)" : undefined,
      ...(x > w*.64 ? {maxWidth: Math.min(w*.5, 320)} : {}),
    }}>{s.kind === "list" ? text.split("\n").map((l,i) => <div key={i}>
      <span style={{color}}>{/^\[x\]/i.test(l) ? "☑" : "☐"}</span> {l.replace(/^\[[ x]\]\s*/i,"")}</div>)
      : s.kind === "formula" ? <Formula text={text}/> : text}</div>}
  </>;
}

export default function Canvas({marks, tool, add}: {
  marks: Mark[]; tool: Tool | null; add: (shape: Shape) => void;
}) {
  const surface = useRef<HTMLDivElement>(null);
  const stroke = useRef<{id: number; points: Point[]} | null>(null);
  const [draft, setDraft] = useState<Shape>();
  const [size, resize] = useState({w: innerWidth, h: innerHeight});
  useEffect(() => {
    const observer = new ResizeObserver(([e]) => resize({ w:e.contentRect.width, h:e.contentRect.height }));
    observer.observe(surface.current!);
    return () => observer.disconnect();
  }, []);
  useEffect(() => { stroke.current = null; setDraft(undefined); }, [tool?.mode,tool?.color,tool?.text,size.w,size.h]);
  function point(e: PointerEvent): Point {
    const r = surface.current!.getBoundingClientRect();
    const clamp = (v:number) => Math.min(1000,Math.max(0,Math.round(v*1000)));
    return [clamp((e.clientX-r.left)/r.width),clamp((e.clientY-r.top)/r.height)];
  }
  function move(e: PointerEvent, end = false) {
    const active = stroke.current;
    if (!tool || !active || e.pointerId !== active.id) return;
    const pts = active.points;
    const p = point(e);
    if (tool.mode === "pen") {
      const prev = pts[pts.length-1];
      if (p[0] !== prev[0] || p[1] !== prev[1]) pts.push(p);
      if (pts.length > 512) active.points = sample(pts,256);
    } else pts[1] = p;
    const shape: Shape = {kind:tool.mode, points:sample(pts), color:tool.color, pin:true};
    if (end) {
      stroke.current = null;
      setDraft(undefined);
      if (pts.some(([x,y]) => Math.abs(x-pts[0][0])+Math.abs(y-pts[0][1]) > 3)) add(shape);
    } else setDraft(shape);
  }
  return <div ref={surface} className="fl-canvas" aria-hidden="true" data-active={!!tool}
    onPointerDown={e => {
      if (!tool || e.button !== 0 || !e.isPrimary || stroke.current) return;
      e.preventDefault();
      if (tool.mode === "text") {
        if (tool.text.trim()) add({kind:"text", points:[point(e)], text:tool.text.trim(), color:tool.color, pin:true});
        return;
      }
      e.currentTarget.setPointerCapture(e.pointerId);
      stroke.current = {id:e.pointerId, points:[point(e)]};
    }} onPointerMove={e=>move(e)} onPointerUp={e=>move(e,true)}
    onLostPointerCapture={() => {stroke.current=null;setDraft(undefined);}}>
    {marks.map(m => <div key={m.id} className="fl-mark"
      style={m.until?{animationDelay:Math.max(0,m.until-Date.now()-650)+"ms",animationName:"fl-fade"}:undefined}>
      <Drawing shape={m} {...size}/>
    </div>)}
    {draft && <Drawing shape={draft} {...size}/>}
  </div>;
}
