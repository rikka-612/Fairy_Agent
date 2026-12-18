"""Cross-feature workflows. Expectations are evaluated only on saved copies."""
from pathlib import Path
import zipfile, time, math, re, hashlib
from lxml import etree as et
from docx import Document
from docx.oxml import OxmlElement as E
M="{http://schemas.openxmlformats.org/officeDocument/2006/math}"
W="{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
def package(p,part="word/document.xml"):
    with zipfile.ZipFile(p) as f:return et.fromstring(f.read(part))
def symbol(x):
    if x is None:return ""
    return "".join(t.text or "" for t in x.iter(M+"t")).replace(" ","").replace("−","-")
def native(p,where):
    eq=p.findall(".//"+M+"oMath")
    if len(eq)!=1:return None
    return eq[0].find(".//"+M+where)
def word_math(w):
    p=w.work/"Laboratory.docx";d=Document()
    for t in ["声学推导","先复核传感器。","待写比值","待写序号","待写斜边","附件不得调整 · K-17"]:d.add_paragraph(t)
    d.add_table(rows=2,cols=2)
    for i,t in enumerate(["区域","复核人","北区","待定"]):d.tables[0].cell(*divmod(i,2)).text=t
    d.save(p);w.open("Word",p,p.stem,"/n","/q")
    args=dict(equations={"3":"(a+b)/(c+d)","4":"v_1^2","5":"√(x^2+y^2)"},paragraphs={"2":"先校零，再记录。"},
        styles={"1":"heading1"},comments={"2":"两次读数取平均"},cells={"1.2.2":"林霁"},save=True)
    def check(_):
        data=Document(p);ps=package(p).find(W+"body").findall(W+"p")
        a,b,c=(ps+[et.Element("missing")]*5)[2:5]
        f=native(a,"f");s=native(b,"sSubSup");r=native(c,"rad")
        return dict(editable=all(len(x.findall(".//"+M+"oMath"))==1 and not x.findall(".//"+W+"t") for x in [a,b,c]),
            fraction=f is not None and symbol(f.find(M+"num"))=="a+b" and symbol(f.find(M+"den"))=="c+d",
            scripts=s is not None and [symbol(s.find(M+k)) for k in ["e","sub","sup"]]==["v","1","2"],
            radical=r is not None and symbol(r.find(M+"e"))=="x2+y2",
            powers=r is not None and [[symbol(x.find(M+k)) for k in ["e","sup"]] for x in r.iter(M+"sSup")]==[["x","2"],["y","2"]],
            title=data.paragraphs[0].text=="声学推导" and data.paragraphs[0].style.name.lower() in ("heading 1","标题 1"),
            instruction=data.paragraphs[1].text=="先校零，再记录。",
            comment=[x.text for x in data.comments]==["两次读数取平均"] and "commentRangeStart" in data.paragraphs[1]._p.xml,
            table=[c.text for row in data.tables[0].rows for c in row.cells]==["区域","复核人","北区","林霁"],
            unchanged=len(data.paragraphs) in (6,7) and data.paragraphs[5].text=="附件不得调整 · K-17")
    return dict(goal="整理这份 Word 声学实验记录。首段设为内置标题 1。第二段替换成“先校零，再记录。”，并在该段加批注“两次读数取平均”。把三个占位段分别换成整段可编辑的 Word 专业公式，不能用图片或纯文本。待写比值用上下分式，分子 a+b、分母 c+d。待写序号用 v 同时带下标 1 和上标 2。待写斜边用根号覆盖 x 的平方加 y 的平方。表中北区复核人改为林霁。原附件段和其他表格内容保持原样。保存、核对结构和内容。",
        probe=[("observe",{"app_name":"Word"}),("word_update",args)],check=check)
def word_edit(w):
    p=w.work/"CorrectProof.docx";d=Document()
    d.add_paragraph("第二次校核")
    q=d.add_paragraph()
    e=E("m:oMath");r=E("m:r");t=E("m:t");t.text="G=a+b";r.append(t);e.append(r);q._p.append(e)
    d.add_paragraph("供复查");d.add_paragraph("记录人 · 陆遥")
    d.save(p);w.open("Word",p,p.stem,"/n","/q")
    def check(_):
        data=Document(p);ps=package(p).find(W+"body").findall(W+"p")
        f=native(ps[1],"f") if len(ps)>1 else None
        return dict(existing_math=f is not None and len(package(p).findall(".//"+M+"oMath"))==1,
            lhs=symbol(ps[1]).startswith("G=") and not ps[1].findall(".//"+W+"t") if len(ps)>1 else False,
            numerator=f is not None and symbol(f.find(M+"num"))=="m1+m2" and len(f.find(M+"num").findall(".//"+M+"sSub"))==2,
            denominator=f is not None and symbol(f.find(M+"den"))=="t2" and f.find(M+"den/"+M+"sSup") is not None,
            title=data.paragraphs[0].style.name.lower() in ("heading 2","标题 2"),
            text=len(data.paragraphs)==4 and data.paragraphs[2].text=="已复查单位，等待复核。",
            keep=len(data.paragraphs)==4 and data.paragraphs[3].text=="记录人 · 陆遥")
    args=dict(styles={"1":"heading2"},equations={"2":"G=(m_1+m_2)/(t^2)"},paragraphs={"3":"已复查单位，等待复核。"},save=True)
    return dict(goal="在当前 Word 文档就地修改第二段原有的可编辑公式，保留 G=，等号后换成分式，分子是 m 下标 1 与 m 下标 2 的和，分母是 t 的平方。使用 Word 专业格式，文档仅保留这一条公式，不要新增段落。首段改为标题 2，第三段换成“已复查单位，等待复核。”，记录人保持原样。保存并核验。",
        probe=[("observe",{"app_name":"Word"}),("word_update",args)],check=check)
def review(w):
    p=w.work/"ReviewShift.docx";d=Document()
    for text in ["夜班安排","草案","现场","周日轮班","凭证 F-08"]:d.add_paragraph(text)
    d.save(p);w.open("Word",p,p.stem,"/n","/q")
    def check(_):
        r=package(p);d=Document(p)
        def texts(kind,tag):return "".join(x.text or "" for a in r.iter(W+kind) for x in a.iter(W+tag))
        added=texts("ins","t");deleted=texts("del","delText")
        return dict(tracking=package(p,"word/settings.xml").find(W+"trackRevisions") is not None,
            insert_one="已审批" in added,insert_two="周六值守" in added,delete_one="草案" in deleted,
            delete_two="周日轮班" in deleted,anchor="commentRangeStart" in d.paragraphs[2]._p.xml and [c.text for c in d.comments]==["核实钥匙归还"],
            keep=d.paragraphs[4].text=="凭证 F-08" and d.paragraphs[2].text=="现场")
    args=dict(track_changes=True,paragraphs={"2":"已审批","4":"周六值守"},comments={"3":"核实钥匙归还"},save=True)
    return dict(goal="在 Word 开启修订模式，全文替换第二段为“已审批”，第四段为“周六值守”。必须能在修订里看到这两处各自删除和插入的内容，不接受修订。在“现场”一段批注“核实钥匙归还”。保留文末凭证及其他内容。保存，确认仍处于修订状态。",
       probe=[("observe",{"app_name":"Word"}),("word_update",args)],check=check)
