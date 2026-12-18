"""Alternative Office tasks. No input paths or answers passed to the planners."""
from pathlib import Path
import zipfile
def word(w):
    from docx import Document
    name="WinterRelay"
    path=w.work/(name+".docx")
    d=Document()
    d.add_paragraph("冬季换班安排")
    d.add_paragraph("交接时间暂定。")
    d.add_paragraph("不变项 R7 / 窗口复核。")
    t=d.add_table(rows=2,cols=2)
    for i,x in enumerate(["班次","负责人","晚班","周宁"]):t.cell(*divmod(i,2)).text=x
    d.save(path)
    w.open("Word",path,name,"/n","/q")
    args=dict(paragraphs={"2":"交接时间为周五 18:30。"},styles={"1":"heading1"},cells={"1.2.2":"梁茵"},comments={"2":"请复核到岗时间"},save=True)
    def check(_):
        v=Document(path)
        return {"title":v.paragraphs[0].text=="冬季换班安排" and v.paragraphs[0].style.name.lower() in ("heading 1","标题 1"),
                "handoff":v.paragraphs[1].text=="交接时间为周五 18:30。",
                "preserve":all(not p.text for p in v.paragraphs[3:]) and v.paragraphs[2].text=="不变项 R7 / 窗口复核。",
                "table":[c.text for r in v.tables[0].rows for c in r.cells]==["班次","负责人","晚班","梁茵"],
                "comment":[c.text for c in v.comments]==["请复核到岗时间"] and "commentRangeStart" in v.paragraphs[1]._p.xml}
    return dict(goal="在 Word 文档中将首段设为内置标题 1，第二段全文改成“交接时间为周五 18:30。”，为第二段加一条批注“请复核到岗时间”。将首个表格晚班负责人改成梁茵。其余原文不动，保存并核验。",
                probe=[("observe",{"app_name":"Word"}),("word_update",args)],check=check)
def excel(w):
    from openpyxl import Workbook,load_workbook
    path=w.work/"GardenReview.xlsx"
    raw=[("树种","去年","本年"),("杉",15,18),("榆",7,11),("柏",24,22)]
    book=Workbook();s=book.active
    for row in raw:s.append(row)
    book.save(path)
    w.open("Excel",path,"GardenReview","/x")
    args=dict(values={"D1":"年度差额","E1":"批次","E2":"苗圃甲"},formulas={"D2:D4":"=C2-B2"},decimals={"D2:D4":1},
        chart=dict(range="A1:C4",anchor="G2",kind="column",title="树种年对比"),save=True)
    def check(_):
        b=load_workbook(path);t=b.active
        val=load_workbook(path,data_only=True).active
        return {"source":[tuple(r) for r in t.iter_rows(min_row=1,max_row=4,max_col=3,values_only=True)]==raw,
            "headers":[t[c].value for c in ["D1","E1","E2"]]==["年度差额","批次","苗圃甲"],
            "formulas":all(t[f"D{r}"].data_type=="f" for r in range(2,5)) and [val[f"D{r}"].value for r in range(2,5)]==[3,4,-2],
            "format":all(t[f"D{i}"].number_format=="0.0" for i in range(2,5)),
            "chart":len(t._charts)==1 and t._charts[0].barDir=="col" and len(t._charts[0].series)==2 and "树种年对比" in str(t._charts[0].title),
            "anchor":len(t._charts)==1 and (t._charts[0].anchor._from.col,t._charts[0].anchor._from.row)==(6,1)}
    return dict(goal="在当前 Excel 表格保留 A:C 数据。D1 写年度差额，D2:D4 用逐行公式算本年减去年并设置一位小数。E1 写批次，E2 写苗圃甲。按 A1:C4 在 G2 新建一个标题为树种年对比的簇状柱形图，保存并核对。",
                probe=[("observe",{"app_name":"Excel"}),("sheet_update",args)],check=check)
def slides(w):
    from pptx import Presentation
    from pptx.util import Pt
    path=w.work/"WindTunnel.pptx"
    ppt=Presentation()
    page=ppt.slides.add_slide(ppt.slide_layouts[6])
    def add(top,text):
        shape=page.shapes.add_textbox(Pt(36),Pt(top),Pt(250),Pt(42))
        shape.text=text
    add(60,"风洞试验");add(180,"旧轮次");add(360,"RIVER-17")
    ppt.save(path);w.open("PowerPoint",path,"WindTunnel")
    import time;time.sleep(.55)
    args=dict(replace={"1.2":"第三轮测风"},layout={"1.1":{"left":72,"top":44},"1.2":{"left":72,"top":145,"width":315}},save=True)
    def check(_):
        v=Presentation(path);a,b,c=v.slides[0].shapes
        def near(p,q):return abs(p.pt-q)<.1
        return {"text":b.text=="第三轮测风" and a.text=="风洞试验",
                "heading":near(a.left,72) and near(a.top,44),
                "body":near(b.left,72) and near(b.top,145) and near(b.width,315),
                "keep":c.text=="RIVER-17" and near(c.left,36) and near(c.top,360) and len(v.slides)==1}
    return dict(goal="请在 PowerPoint 第一页排版，单位为磅。把风洞试验文本框移到左 72、上 44。旧轮次改为第三轮测风，该框左 72、上 145、宽 315。保留第三个框的位置和内容，不增删页，保存并核验。",
                probe=[("observe",{"app_name":"PowerPoint"}),("slides_update",args)],check=check)

def filter_probe(w):
    import openpyxl
    path=w.work/"PaintIndex.xlsx"
    book=openpyxl.Workbook()
    for v in [("色相","组"),("黑","中性"),("蓝","冷色"),("白","中性")]:book.active.append(v)
    book.save(path);w.open("Excel",path,"PaintIndex","/x")
    args=dict(filter=dict(range="A1:B4",field=2,equals="中性"),save=True)
    def check(_):
        v=openpyxl.load_workbook(path).active
        return {"range":v.auto_filter.ref=="A1:B4","hidden":[bool(v.row_dimensions[i].hidden) for i in range(2,5)]==[False,True,False]}
    return dict(goal="筛选组为中性的行并保存。",probe=[("observe",{"app_name":"Excel"}),("sheet_update",args)],check=check)
def revision_probe(w):
    from docx import Document
    from lxml import etree as et
    path=w.work/"DeskPlan.docx"
    d=Document();d.add_paragraph("座席一");d.add_paragraph("座席二");d.save(path)
    w.open("Word",path,"DeskPlan","/n","/q")
    def check(_):
        with zipfile.ZipFile(path) as f:
            r=et.fromstring(f.read("word/document.xml"))
            return {"insertion":''.join(r.xpath('//*[local-name()="ins"]//text()'))=='会议室',
            "deletion":''.join(r.xpath('//*[local-name()="del"]//text()'))=='座席二',
            "tracked":b'trackRevisions' in f.read("word/settings.xml")}
    args=dict(track_changes=True,paragraphs={"2":"会议室"},save=True)
    return dict(goal="开启修订后将第二段改为会议室并保存。",probe=[("observe",{"app_name":"Word"}),("word_update",args)],check=check)
