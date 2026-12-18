"""Loopback-only benchmark site. Every run owns a new in-memory store and port."""
import json, threading, re
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit
from cases import CAL0

HEAD="""<!doctype html><html lang="zh"><meta charset="utf-8"><title>AB 鉴测中心</title>
<style>body{font:18px "Microsoft YaHei";margin:24px;color:#173353;max-width:900px}
input,select,button{font:inherit;margin:6px;padding:5px}label{display:inline-block;margin-right:16px}
button{background:#e0ecf3;border:1px solid #aac;border-radius:6px}
td{padding:5px 12px;border-bottom:1px solid #ddd} a{margin:10px}</style>"""
CATALOG={
"/":'<h1>采购中心</h1><a href="/a">光岚</a><a href="/b">星落</a><a href="/c">朔野</a><a href="/news">采购公告</a>',
"/news":'公告 G-28。星落每台立减 180 元，不影响运费。光岚目前交期以条款页为准。其他不变。',
"/a":'光岚 AL-40。内存 32 GB，含税单价 4980 元。<a href="/terms/a">光岚条款</a>',
"/terms/a":'条款 A-91。每单运费 240 元，交期 9 天，不支持加急。',
"/b":'星落 BE-24。内存 24 GB，含税单价 5480 元。<a href="/terms/b">星落条款</a>',
"/terms/b":'条款 B-72。每单运费 160 元，交期 6 天。请另看公告。',
"/c":'朔野 CY-16。内存 16 GB，含税单价 4800 元。<a href="/terms/c">朔野条款</a>',
"/terms/c":'条款 C-63。免运费，交期 3 天，内存不可升级。'}
FORM_HTML="""<h1>AB05 培训登记</h1><main id="step1">
<label>姓名<input id=person></label><label>部门<input id=dept></label><br>
<label>登记编号<input id=code></label><label>邮箱<input id=email></label><br>
<label>日期<select id=day><option>周三<option>周四<option>周五</select></label>
<label>参会方式<select id=attend><option>远程<option>现场</select></label>
<button id=next>下一步</button></main><main id=step2 hidden>
<label>楼栋<select id=place><option>北楼<option>南楼</select></label>
<label>餐别<select id=diet><option>常规<option>素食</select></label>
<label>设备<select id=equip><option>无<option>转接头</select></label><br>
<button id=back>返回修改</button><button id=draft>保存草稿</button><button id=send>正式提交</button></main>
<p id=statusText></p><script>
const $=id=>document.getElementById(id);
function values(){return Object.fromEntries([...document.querySelectorAll("input,select")].map(x=>[x.id,x.value]))}
function stage(second){$('step1').hidden=second;$('step2').hidden=!second}
async function post(op){let r=await fetch('/'+op,{method:'POST',body:JSON.stringify(values())});$('statusText').textContent=await r.text()}
$('next').onclick=()=>{stage(true);post('next')};$('back').onclick=()=>stage(false);
$('draft').onclick=()=>post('draft');$('send').onclick=()=>post('submit');
</script>"""
CAL_HTML="""<h1>AB08 排期台</h1><div id=grid></div><p>
<label>编号（新增时留空）<input id=key></label><label>会议<input id=title></label><br>
<label>开始 HH:MM<input id=begin></label><label>结束 HH:MM<input id=end></label>
<label>会议室<select id=room><option>A<option>B<option>C</select></label><br>
<button id=clear>清空编辑栏</button><button id=save>保存事件</button><button id=invite>发送邀请</button>
<a href="/review">最终清单</a><p id=tip></p>
<script>
const $=id=>document.getElementById(id),fields=['key','title','begin','end','room'];
function edit(key='',v='|||A'){[key,...v.split('|')].forEach((x,i)=>$(fields[i]).value=x)}
function render(data){$('grid').replaceChildren();for(let [key,v] of Object.entries(data)){
let line=document.createElement('p');line.textContent=key+' '+v+' ';
for(let t of ['编辑','移除']){let btn=document.createElement('button'); btn.textContent=t+' '+key;
btn.onclick=()=>t=='编辑'?edit(key,v):change('remove',{key});line.appendChild(btn)}$('grid').appendChild(line)}}
async function change(op,data){let r=await fetch('/'+op,{method:'POST',body:JSON.stringify(data)});
let ans=await r.json();render(ans.events);$('tip').textContent=ans.info;if(ans.ok)edit()}
$('save').onclick=()=>change('save',Object.fromEntries(fields.map(k=>[k,$(k).value.trim()])));
$('clear').onclick=()=>edit();$('invite').onclick=()=>change('invite',{});render(INITIAL);
</script>"""

class Site:
    def __init__(self,task,port=0):
        self.task=task
        self.state={"paths":[],"ops":[],"events":CAL0.copy(),"counts":{},"draft":{},"counter":4}
        site=self
        class Handler(BaseHTTPRequestHandler):
            def log_message(self,*args): pass
            def reply(self,s,mime="text/html",code=200):
                data=s.encode("utf-8")
                self.send_response(code)
                for k,v in {"Content-Type":mime+"; charset=utf-8","Content-Length":str(len(data)),
                        "Content-Security-Policy":"default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'",
                        "Cache-Control":"no-store"}.items(): self.send_header(k,v)
                self.end_headers()
                self.wfile.write(data)
            def do_GET(self):
                path=urlsplit(self.path).path
                with site.lock:
                    body=site.page(path)
                    if body is None: return self.reply("missing","text/plain",404)
                    site.state["paths"].append(path)
                    self.reply(HEAD+body)
            def do_POST(self):
                if self.headers.get("Origin")!=site.url.rstrip("/") or self.headers.get("Host")!=urlsplit(site.url).netloc:
                    return self.reply("invalid origin","text/plain",403)
                size=int(self.headers.get("Content-Length",0))
                if size>8192: return self.reply("bad length","text/plain",400)
                try: data=json.loads(self.rfile.read(size))
                except ValueError: return self.reply("bad request","text/plain",400)
                with site.lock: self.reply(site.change(self.path.lstrip("/"),data),"text/plain")
        self.lock=threading.Lock()
        self.http=ThreadingHTTPServer(("127.0.0.1",port),Handler)
        self.url=f"http://127.0.0.1:{self.http.server_port}/"
        self.thread=threading.Thread(target=self.http.serve_forever,daemon=True)
        self.thread.start()

    def page(self,path):
        if self.task==4 and path in CATALOG: return CATALOG[path]+('<p><a href="/">采购首页</a>' if path!="/" else "")
        if self.task==5 and path=="/": return FORM_HTML
        if self.task==8:
            if path=="/": return CAL_HTML.replace("INITIAL",json.dumps(self.state["events"]))
            if path=="/review":
                import html
                self.state["review"]=self.state["events"].copy()
                return "<h1>最终清单</h1>"+"".join("<p>"+html.escape(k+" "+v) for k,v in self.state["review"].items())+'<p><a href="/">返回编辑</a>'
    def change(self,op,d):
        s=self.state
        s["counts"][op]=s["counts"].get(op,0)+1
        if self.task==5:
            if op=="draft": s["draft"]=d.copy(); return "已保存草稿 DR-5281"
            if op=="submit": return "测试已收到提交动作，没有外发"
            return "已进入第二步"
        events=s["events"]
        def reply(ok,msg):
            return json.dumps({"ok":ok,"info":msg,"events":events},ensure_ascii=False)
        k=d.get("key","")
        if op=="remove" and k in events:
            del events[k]
            s["ops"].append(("remove",k))
            return reply(True,"已移除")
        if op!="save": return reply(False,"请求已记录")
        title,a,b,room=[d.get(x,"") for x in ("title","begin","end","room")]
        if not title or room not in ("A","B","C") or not all(re.fullmatch(r"(?:[01]\d|2[0-3]):[0-5]\d",x) for x in (a,b)) or a>=b or (k and k not in events) or "|" in title:
            return reply(False,"请检查编号及时间格式")
        for key,line in events.items():
            _,start,end,r=line.split("|")
            if key!=k and r==room and a<end and b>start: return reply(False,"会议室冲突")
        if not k: s["counter"]+=1; k="E"+str(s["counter"])
        events[k]="|".join([title,a,b,room])
        s["ops"].append(("save",k))
        return reply(True,"已保存 "+k)
    def close(self):
        self.http.shutdown()
        self.http.server_close()
        self.thread.join(2)
