import { after, before, it } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

let server, Bar, sample, sideFor;
before(async () => {
  server = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)),
    server: { middlewareMode: true, hmr: false, ws: false },
    logLevel: "error",
  });
  ({default:Bar} = await server.ssrLoadModule("/src/live/Bar.tsx"));
  ({sample,sideFor} = await server.ssrLoadModule("/src/live/types.ts"));
});
after(async () => server?.close());

function render(view = {}) {
  return renderToStaticMarkup(createElement(Bar, {
    view: {session:1, activity:"waiting",current:"work-1",tasks:[],question:"",feedback:"",
      board:{version:0,marks:[]},...view},
    tool:null, send:async()=>{}, side:"center",focus:0,escape:0,
  }));
}
it("Live can wait after an answer and escapes screen text",()=>{
  const html = render({feedback:"<b>done</b>"});
  assert.match(html,/Fairy Live/);
  assert.match(html,/&lt;b&gt;done/);
  assert.doesNotMatch(html,/停止任务|<b>done|麦克风/);
});
it("Live leaves a stop control available while routing or executing",()=>{
  assert.match(render({activity:"working",dispatch_held:true}),/停止任务/);
  assert.match(render({activity:"working",tasks:[{id:"work-1",phase:"running",objective:"运行中"}]}),/运行中/);
});
it("Live shows the executor's question and hides the old reply while handling the answer",()=>{
  const tasks=[{id:"work-1", app:"Edge", phase:"question", question:"用哪个账号？"}];
  const pending=render({tasks});
  assert.match(pending,/用哪个账号？/);
  assert.match(pending,/等你回复/);
  assert.match(pending,/>回复<\/button>/);
  assert.doesNotMatch(render({tasks, dispatch_held:true}),/用哪个账号？|>回复<\/button>/);
});
it("Live shows progress and stop without prompting for task permission",()=>{
  for (const phase of ["ready","running"]) {
    const tasks=[{id:"work-1",app:"Writer",objective:"修改标题",acceptance:["正文"],phase}];
    const html=render({tasks,activity:"working"});
    assert.match(html,/修改标题/);
    assert.match(html,/停止任务/);
    assert.doesNotMatch(html,/允许操作|请确认|>允许<|>取消</);
  }
});
it("stroke decimation preserves endpoints and positions snap to the three anchors",()=>{
  const points=Array.from({length:741},(_,i)=>[i,999-i]);
  const reduced=sample(points);
  assert.equal(reduced.length,64);
  assert.deepEqual([reduced[0],reduced.at(-1)],[points[0],points.at(-1)]);
  assert.deepEqual([0,.5,1].map(sideFor),["left","center","right"]);
});

it("Live does not listen by default and makes continuous dictation explicit",()=>{
  const renderSpeech=(voice)=>renderToStaticMarkup(createElement(Bar,{
    view:{session:1,activity:"waiting",tasks:[],feedback:"",question:"",board:{version:0,marks:[]}},
    tool:null,send:async()=>{},side:"center",focus:0,escape:0,voice,
  }));
  assert.match(renderSpeech({phase:"idle"}),/开启豆包实时转写，定稿后判断是否在对 Fairy 说话/);
  const speaking=renderSpeech({phase:"recording",level:.65,partial:"请调整字号"});
  assert.match(speaking,/请调整字号/);
  assert.match(speaking,/关闭麦克风/);
  assert.doesNotMatch(speaking,/停止任务/);
});

it("Live shows the most recent result regardless of task order",()=>{
  for (const [phase,label] of [["partial","部分完成"],["failed","执行失败"],["done","已完成"]]) {
    const tasks=[{id:"work-2",revision:2,phase,result:"进度说明"},
      {id:"work-1",revision:1,phase:"question",question:"之前的问题"}];
    const html=render({tasks,feedback:"进度说明"});
    assert.doesNotMatch(html,/之前的问题/);
    assert.ok(html.includes(label));
    assert.match(html,/进度说明/);
    assert.doesNotMatch(html,/停止任务/);
  }
});
