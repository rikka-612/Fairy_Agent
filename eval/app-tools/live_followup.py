"""Focused Windows regression. Timings within each burst are fixed.
Other groups wait for idle so one missed task does not hide the next signal.
No scoring rules are passed to the actors.
"""
import argparse
from pathlib import Path
import json
import re

import live_marathon as m
from live_audit import audit
from live_stories import MIXED

OLD = [(t-398, text) for t,text,*_ in MIXED if 398<=t<=405]
GROUPS = {
    "title":[(0,"回 Word，把简报标题换成门店情况速览。")],
    "burst":OLD,
    "lookup":[(0,"去看一眼刚才的 Excel，告诉我销售额最高那个品名和金额。")],
    "transfer":[(0,"写在 Word 里，第三段的末尾，前面的字一个别丢。"),(6,"金额后面记得带上元。")],
    "another":[(0,"在 Excel 的销售表，F2 写复查，F3 写周一。"),(.7,"改口，是周六。"),(1.4,"第二个别用周一，前面那个照旧。"),(2.0,"存一下。")],
    "read":[(0,"切到 Chrome，先别写东西。看看收件人和邮件主题，告诉我就行。")],
    "copy":[(0,"在文件资源管理器已经打开的 data 测试目录里把两份 Note 文本复制到 Copies，新建这个目录，原来两份要留在原位。")],
}

class Focused(m.Session):
    discover=True
    def groups(self,keys):
        for key in keys:
            if key=="transfer":
                self.action("edit")
            start=self.now()
            for t,msg in GROUPS[key]:
                self.wait_until(start+t)
                self.say(msg,start+t,"burst" if len(GROUPS[key])>1 else "single")
            with self.lock:
                deadline=self.now()+210
                while self.state["view"]["activity"]!="waiting" and self.now()<deadline:
                    if self.fault:raise RuntimeError(self.fault)
                    self.lock.wait(.4)
                if self.state["view"]["activity"]!="waiting":raise TimeoutError(key)
            self.action("check "+key)

def report(path):
    d=audit(path)
    state={i["label"]:i["state"] for i in d["snapshots"]}
    checks={}
    if "title" in state:
        checks["title"]=state["title"]["Word"]["lines"][0]["text"]=="门店情况速览"
    if "burst" in state:
        row=state["burst"]["Word"]["lines"][0]
        checks.update(black=row["color"]=="000000",large=(row["size"] or 0)>18,bold=bool(row["bold"]))
    if "lookup" in state:
        text=re.sub(r"[,\s，]",""," ".join(i["summary"] for i in d["runs"] if i["app"]=="Excel" and i["status"]=="ok"))
        checks["lookup"]=all(x in text for x in ["春山","9600"])
    if "transfer" in state:
        line=re.sub(r"[,\s，]","",state["transfer"]["Word"]["lines"][2]["text"])
        checks["transfer"]=all(x in line for x in ["春山","9600","元"])
        checks["preserved"]=line.startswith("人工备注K-28。销售情况待更新。")
    if "another" in state:
        rows=state["another"]["Excel"]["rows"]
        checks["additional"]=rows[1][5]=="复查" and rows[2][5]=="周六"
    if "read" in state:
        page=state["read"]["Chrome"]
        checks["untouched"]=page["edits"]==0 and not page["submits"]
        checks["read"]=any(x["app"]=="Chrome" and x["status"]=="ok" and all(
            v in x["summary"] for v in ["chen@example.test","春季销售简报"]) for x in d["runs"])
    if "copy" in state:
        files=state["copy"]["Explorer"]
        checks["copied"]=all(n in files and files[n]==files.get("Copies/"+n) for n in ["A03-Note.txt","A04-Note.txt"])
    # Keep the original score comparable. Check for collateral changes
    # independently, using the snapshot before the scoped revision.
    if "title" in state and "burst" in state:
        before,after=(state[k]["Word"]["lines"] for k in ("title","burst"))
        d["invariants"]={"outside_target_unchanged":before[1:]==after[1:],
            "target_text_unchanged":before[0]["text"]==after[0]["text"]}
    d["outcomes"]=checks
    (path/"checked.json").write_text(json.dumps(d,ensure_ascii=False,indent=2),encoding="utf8")
    print(checks)

if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("exe",type=Path)
    p.add_argument("directory",type=Path)
    p.add_argument("groups",nargs="*")
    a=p.parse_args()
    m.configure()
    m.NATIVE.update({"folder_copy","folder_organize","slides_update","illustrator_update","photoshop_update"})
    host=Focused(a.exe.resolve(strict=True),"mixed",a.directory.resolve())
    try:
        host.begin()
        host.groups(a.groups or list(GROUPS))
    finally:
        host.close()
    report(a.directory)
