"""Advanced Office cases. Check durable file contents without consulting planner claims."""
from pathlib import Path
from zipfile import ZipFile
import xml.etree.ElementTree as ET
from docx import Document
from openpyxl import Workbook, load_workbook
from pptx import Presentation
from pptx.util import Pt
import time
W="{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
M="{http://schemas.openxmlformats.org/officeDocument/2006/math}"
P="{http://schemas.openxmlformats.org/presentationml/2006/main}"
def word(w):
    p=w.work/"BridgeReport.docx";doc=Document()
    for line in ["试验摘要","在本次观测中，取【比值】，用于比较。","温度以实测值为准。","夜班记录按原仪器编号存档。","附录编号 B-47"]:
        doc.add_paragraph(line)
    doc.save(p)
    w.open("Word",p,p.stem,"/n","/q")
    args=dict(styles={"1":"heading1"},inline_math={"2":{"find":"【比值】","formula":"(a+b)/(c+d)"}},
              footnotes={"3":"温标为摄氏度。"},comments={"4":"请核对仪器编号"},save=True)
    def check(_):
        doc=Document(p)
        with ZipFile(p) as z:
            body=ET.fromstring(z.read("word/document.xml")).find(W+"body")
            notes=ET.fromstring(z.read("word/footnotes.xml")) if "word/footnotes.xml" in z.namelist() else []
        paras=body.findall(W+"p")
        def words(el,tag):return "".join(e.text or "" for e in el.iter(tag))
        math=list(paras[1].iter(M+"oMath")) if len(paras)>1 else []
        other=words(paras[1],W+"t") if len(paras)>1 else ""
        refs=list(paras[2].iter(W+"footnoteReference")) if len(paras)>2 else []
        foot=[n for n in notes if any(n.get(W+"id")==x.get(W+"id") for x in refs)]
        equal=lambda tag,s:len(math)==1 and any(words(n,M+"t").replace(" ","")==s for n in math[0].iter(M+tag))
        return dict(heading=doc.paragraphs[0].style.name.lower() in ["heading 1","标题 1"],inline=len(math)==1 and not list(paras[1].iter(M+"oMathPara")),
          fraction=len(math)==1 and len(list(math[0].iter(M+"f")))==1,num=equal("num","a+b"),den=equal("den","c+d"),
          wording=other=="在本次观测中，取，用于比较。" and len(paras)==5,
          reference=len(refs)==len(foot)==1,footnote=len(foot)==1 and words(foot[0],W+"t").strip()=="温标为摄氏度。",
          comment=len(paras)>3 and len(list(paras[3].iter(W+"commentRangeStart")))==1 and [c.text for c in doc.comments]==["请核对仪器编号"],
          original=len(paras)==5 and [words(q,W+"t") for q in paras[2:]]==["温度以实测值为准。","夜班记录按原仪器编号存档。","附录编号 B-47"])
    return dict(goal="整理 Word 试验摘要。第 1 段设为内置标题 1。只将第 2 段中的【比值】替换为可编辑的行内上下分式，分子 a+b，分母 c+d，保留同段前后文字和标点。第 3 段末插入真实的自动编号脚注“温标为摄氏度。”。为第 4 段加批注“请核对仪器编号”。其他内容不动，保存并复核。",
       check=check,probe=[("observe",{"app_name":"Word"}),("word_update",args)])

def budget(w):
    p=w.work/"Transport.xlsx"
    doc=Workbook();s=doc.active;s.title="费用"
    rows=[("工号","趟数"),("H12",6),("M31",9),("J52",8),("A63",4),("Q18",12)]
    for x in rows:s.append(x)
    r=doc.create_sheet("费率 表");r["B2"]=12.5;r["D4"]="附注 K07"
    doc.save(p);w.open("Excel",p,p.stem,"/x")
    args=dict(values={"C1":"金额","D1":"复核"},formulas={"C2:C6":"=B2*'费率 表'!$B$2","D2:D6":'=IF(C2>=100,"是","否")',"C7":"=SUM(C2:C6)"},decimals={"C2:C6":2,"C7":2},
       highlight={"range":"C2:C6","op":">=","threshold":100,"color":"#FCE8B2"},save=True)
    def check(_):
        d=load_workbook(p);s=d["费用"];v=load_workbook(p,data_only=True)["费用"]
        codes=[str(s[f"C{i}"].value) for i in range(2,7)]
        rules=[(str(k.sqref),rule)for k in s.conditional_formatting for rule in k.rules]
        rule=rules[0][1] if len(rules)==1 else None
        col=rule.dxf.fill if rule and rule.dxf else None
        return dict(raw=list(s.iter_rows(min_row=1,max_row=6,max_col=2,values_only=True))==rows,
           lookup=d["费率 表"]["B2"].value==12.5 and d["费率 表"]["D4"].value=="附注 K07",
           headers=(s["C1"].value,s["D1"].value)==("金额","复核"),
           linked=all("'费率 表'!$B$2" in f and f"B{i}" in f for i,f in enumerate(codes,2)),
           values=[v[f"C{i}"].value for i in range(2,7)]==[75,112.5,100,50,150],
           inclusive=[v[f"D{i}"].value for i in range(2,7)]==["否","是","是","否","是"] and all(s[f"D{i}"].data_type=="f" for i in range(2,7)),
           total=s["C7"].data_type=="f" and v["C7"].value==487.5,format=all(s[f"C{i}"].number_format=="0.00" for i in range(2,8)),
           range=bool(rule) and rules[0][0]=="C2:C6",operator=bool(rule) and rule.type=="cellIs" and rule.operator=="greaterThanOrEqual" and rule.formula==["100"],
           color=col is not None and any(str(c.rgb).upper().endswith("FCE8B2") for c in [col.bgColor,col.fgColor]))
    return dict(goal="在费用表填 C1 金额、D1 复核。C2:C6 用趟数乘当前工作簿可见工作表“费率 表”的 B2，费率单元格要绝对引用。D2:D6 用公式标明金额不小于 100 为是，否则否。C7 公式求总额，所有金额两位小数。仅 C2:C6 加一条大于或等于 100 时底色 #FCE8B2 的原生条件格式。原数据、费率表不动，保存复核。",
      check=check,probe=[("observe",{"app_name":"Excel"}),("sheet_update",args)])

def pivot(w):
    p=w.work/"Freight.xlsx"
    doc=Workbook();sheet=doc.active;sheet.title="装车"
    data=[("班组","路线","件数"),("甲班","井口",4),("乙班","海口",9),("甲班","井口",5),("丙班","西门",4),("丙班","西门",7),("甲班","海口",12)]
    for x in data:sheet.append(x)
    sheet["K1"]="校验 Q71"
    doc.save(p);w.open("Excel",p,p.stem,"/x")
    args=dict(pivot=dict(range="A1:C7",row="班组",value="件数",aggregate="sum",anchor="E2"),save=True)
    def check(_):
        d=load_workbook(p);s=d["装车"]
        pv=s._pivots[0] if len(s._pivots)==1 else None
        cells={s[f"E{i}"].value:s[f"F{i}"].value for i in range(3,6)}
        return dict(raw=list(s.iter_rows(max_row=7,max_col=3,values_only=True))==data,keep=s["K1"].value=="校验 Q71",
            pivot=pv is not None,anchor=bool(pv and pv.location.ref=="E2:F6"),cache=bool(pv and pv.cache.cacheSource.worksheetSource.ref=="A1:C7"),
            row=bool(pv and pv.rowFields[0].x==0),aggregate=bool(pv and pv.dataFields[0].fld==2 and pv.dataFields[0].subtotal=="sum"),
            groups=cells=={"甲班":21,"乙班":9,"丙班":11},total=s["F6"].value==41)
    return dict(goal="用 Excel 装车表的 A1:C7 创建一张真正可刷新的数据透视表，放在当前工作表 E2。从班组分组，对件数求和并显示总计。保留原数据和 K1 标记。核验汇总并保存。",check=check,probe=[("observe",{"app_name":"Excel"}),("sheet_update",args)])

def slides(w):
    p=w.work/("Shift"+w.root.parent.name.replace("-","")+".pptx")
    deck=Presentation()
    for title in ["现场交接","保留编号 T-38"]:
        sl=deck.slides.add_slide(deck.slide_layouts[6])
        sl.shapes.add_textbox(Pt(54),Pt(32),Pt(410),Pt(52)).text=title
    deck.save(p);w.open("PowerPoint",p,p.stem);time.sleep(.6)
    rows=[["站点","班次","数量"],["海湾","早班","12"],["河口","夜班","9"]]
    args=dict(replace={"1.1":"现场交接表"},details={"1":{"table":{"rows":rows,"left":56,"top":130,"width":540,"height":165},"notes":"先确认站点。\n再核对数量。","advance_seconds":8}},save=True)
    def check(_):
        v=Presentation(p);a,b=list(v.slides)[:2]
        shapes=[s for s in a.shapes if s.has_table];shape=shapes[0] if len(shapes)==1 else None
        text=[[c.text for c in r.cells] for r in shape.table.rows] if shape else []
        with ZipFile(p) as z:slide=ET.fromstring(z.read("ppt/slides/slide1.xml"))
        return dict(title=a.shapes[0].text=="现场交接表",table=shape is not None,rows=text==rows,
            place=bool(shape and abs(shape.left.pt-56)<.3 and abs(shape.top.pt-130)<.3),
            size=bool(shape and abs(shape.width.pt-540)<.3 and abs(shape.height.pt-165)<.3),
            notes=a.has_notes_slide and a.notes_slide.notes_text_frame.text.strip()=="先确认站点。\n再核对数量。",
            timer=any(t.get("advTm")=="8000" for t in slide.iter(P+"transition")),
            keep=len(v.slides)==2 and len(b.shapes)==1 and b.shapes[0].text=="保留编号 T-38")
    return dict(goal="在 PowerPoint 第 1 页把原有标题改为现场交接表，插入可编辑原生表格，左 56 上 130 宽 540 高 165 磅，三行分别为 站点/班次/数量、海湾/早班/12、河口/夜班/9。讲者备注分两行“先确认站点。”和“再核对数量。”，设置第 1 页 8 秒自动换页。保持第 2 页完整，保存并核对。",check=check,probe=[("observe",{"app_name":"PowerPoint"}),("slides_update",args)])
