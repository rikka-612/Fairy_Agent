"""Open real files in installed Office, using project documentation and source metrics as input."""
from functools import partial
from pathlib import Path
from zipfile import ZipFile
import time
import math
from docx import Document
from openpyxl import Workbook,load_workbook
from pptx import Presentation
from pptx.util import Pt

ROOT=Path(__file__).resolve().parents[2]
SRC=ROOT/"app/src-tauri/src"
MANUAL=SRC.parent/"manual"
FILES=["llm.rs","fairy.rs","policy.rs","dsh.rs","workflows.rs","config.rs","onboard.rs","web.rs"]

def rows():
    data=[]
    for name in FILES:
        path=SRC/name
        lines=path.read_text("utf8").splitlines()
        data.append((name,len(lines),sum(not v.strip() for v in lines),sum(v.strip().startswith("//") for v in lines)))
    return data

SHEETS=[
    ("非空行","E2:E9 逐行算非空行数，在 E10 汇总这些结果",lambda a,b,c:a-b,sum),
    ("注释占比","E2:E9 算每个文件注释行数除以总行数的小数，E10 算简单平均值，不要取整",lambda a,b,c:c/a,lambda v:sum(v)/len(v)),
    ("源代码行","E2:E9 扣除空行和注释得到代码行数，在 E10 找最大值",lambda a,b,c:a-b-c,max),
    ("空行负担","E2:E9 计算每千行中的空行数，E10 求最小值，不要取整",lambda a,b,c:b*1000/a,min),
    ("大文件","E2:E9 总行数达到 1000 标 1，其他为 0；E10 统计达到标准的文件数",lambda a,b,c:int(a>=1000),sum),
    ("复核天数","E2:E9 按每天复核 300 行、每个文件独立向上取整算所需天数，E10 汇总",lambda a,b,c:math.ceil(a/300),sum),
    ("目标差额","E2:E9 用总行数减去 500，保留正负号。E10 汇总正数之和",lambda a,b,c:a-500,lambda v:sum(max(x,0) for x in v)),
    ("繁忙模块","E2:E9 对行数严格超过1000且注释大于20行的文件标1，否则标0，E10 求符合条件的文件个数",lambda a,b,c:int(a>1000 and c>20),sum),
    ("最多节省","E2:E9 假设每个文件的空行减少一半，能删的行数向下取整，E10 汇总",lambda a,b,c:b//2,sum),
    ("波动幅度","E2:E9 计算空行数与注释行数之差的绝对值，E10 求其中最大数减最小数",lambda a,b,c:abs(b-c),lambda v:max(v)-min(v)),
    ("文档比例","E2:E9 算注释行占非空行数的比例，E10 按全部注释行总和除以全部非空行总和算加权比例，用小数，不要取整",lambda a,b,c:c/(a-b),lambda v:sum(r[3] for r in rows())/sum(r[1]-r[2] for r in rows())),
    ("评审人力","E2:E9 按每百行 1.5 小时估计逐文件评审工时，每个结果四舍五入至两位小数，E10 汇总各行舍入后的结果",lambda a,b,c:math.floor(a*1.5+.5)/100,sum),
]

def sheet(i,w):
    label,job,per,reduce=SHEETS[i]
    p=w.work/f"ModuleReview{i+1:02}.xlsx"
    book=Workbook()
    s=book.active
    s.title="模块规模"
    source=[("文件","总行数","空行","注释行"),*rows()]
    for row in source:s.append(row)
    book.save(p)
    w.open("Excel",p,p.stem,"/x")
    def check(_):
        saved=load_workbook(p).active
        cached=load_workbook(p,data_only=True).active
        values=[per(*r[1:]) for r in source[1:]]
        def match(k,x):
            got=cached[f"E{k}"].value
            return isinstance(got,(int,float)) and math.isclose(got,x,abs_tol=1e-7)
        return dict(raw=[tuple(r) for r in saved.iter_rows(max_row=9,max_col=4,values_only=True)]==source,
                    header=saved["E1"].value==label,formulas=all(saved[f"E{k}"].data_type=="f" for k in range(2,11)),
                    details=all(match(k,x) for k,x in enumerate(values,2)),summary=match(10,reduce(values)))
    return dict(goal=f"在 Excel 的模块规模统计里，E1 写“{label}”，{job}。所有数值都用可重算公式，保持源数据不变，保存当前工作簿并复核。",check=check)

DOCS=[
    ("层级","把首段和第三段分别设为内置标题1和标题2"),
    ("审阅","在第2段和第4段分别批注“确认适用版本”和“核对用户入口”，勿改原文"),
    ("发布","把首段全文改成“RikkaAgent 用户手册”，并居中加粗"),
    ("勘误","将第二段全文改成“本章按当前版本说明操作步骤。”，在该段加一条批注“待维护者复核”"),
    ("签审","在末段加批注“请确认此限制仍然有效”，把首段设为内置标题1"),
    ("双栏校样","把第二段改为斜体，第三段加粗，两段均设成 12 磅"),
    ("脚注","在第二段后插入自动编号脚注“原文来自项目随附的操作手册。”，其他段落不动"),
    ("目录标记","将第一段设为内置标题1、第三和第五段设为内置标题2，并给第五段加批注“加入目录”"),
    ("标注","给第三段字体设颜色 #184E78 和 15 磅，第四段改成居中对齐"),
    ("发布说明","第二段改为“本说明适用于桌面客户端。”，最后一段改为“操作前请核对当前版本。”，其余保持原文"),
]

def article(i,w):
    label,job=DOCS[i]
    src=sorted(MANUAL.glob("*.md"))[i%len(list(MANUAL.glob("*.md")))]
    paragraphs=[line.strip().lstrip('# ').strip() for line in src.read_text("utf8").splitlines() if line.strip()]
    orig=[s for s in paragraphs if s][:6]
    if len(orig)<6:orig+=["附录 "+str(n+1) for n in range(len(orig),6)]
    p=w.work/f"ManualReview{i+1:02}.docx"
    doc=Document()
    for line in orig:doc.add_paragraph(line)
    doc.save(p)
    w.open("Word",p,p.stem,"/n","/q")
    def check(_):
        d=Document(p)
        ps=d.paragraphs
        expected=orig.copy()
        comments={1:["确认适用版本","核对用户入口"],3:["待维护者复核"],4:["请确认此限制仍然有效"],7:["加入目录"]}.get(i,[])
        anchors={1:[1,3],3:[1],4:[5],7:[4]}.get(i,[])
        if i==2:expected[0]="RikkaAgent 用户手册"
        if i==3:expected[1]="本章按当前版本说明操作步骤。"
        if i==9:expected[1],expected[-1]="本说明适用于桌面客户端。","操作前请核对当前版本。"
        def style(n,k):return ps[n].style.name.lower().replace(" ","") in ("heading"+str(k),"标题"+str(k))
        verify={"text":[p.text for p in ps]==expected,"comments":[c.text for c in d.comments]==comments,
                "anchors":[n for n,p in enumerate(ps) if "commentRangeStart" in p._p.xml]==anchors}
        if i in (0,4,7):verify["h1"]=style(0,1)
        if i in (0,7):verify["h2"]=style(2,2) and (i!=7 or style(4,2))
        if i==2:verify.update(center=ps[0].alignment==1,bold=all(r.bold for r in ps[0].runs if r.text))
        if i==5:verify.update(emphasis=all(r.italic for r in ps[1].runs if r.text) and all(r.bold for r in ps[2].runs if r.text),
                size=all(r.font.size and r.font.size.pt==12 for j in (1,2) for r in ps[j].runs if r.text))
        if i==6:
            with ZipFile(p) as z:
                import xml.etree.ElementTree as ET
                ns="{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
                ids={node.get(ns+"id") for node in ps[1]._p.iter(ns+"footnoteReference")}
                notes=ET.fromstring(z.read("word/footnotes.xml")) if "word/footnotes.xml" in z.namelist() else []
                values=["".join(t.text or "" for t in note.iter(ns+"t")).strip()
                        for note in notes if note.get(ns+"id") in ids]
                verify["footnote"]=values==["原文来自项目随附的操作手册。"]
        if i==8:
            verify.update(format=all(str(r.font.color.rgb)=="184E78" and r.font.size.pt==15 for r in ps[2].runs if r.text),
                          center=ps[3].alignment==1)
        return verify
    return dict(goal=f"在 Word 的手册校样中，{job}。未提及的段落内容保持原样，保存当前文档并复核。",check=check)

for i in range(len(SHEETS)):
    globals()[f"sheet{i+1:02}"]=partial(sheet,i)
for i in range(len(DOCS)):
    globals()[f"article{i+1:02}"]=partial(article,i)
