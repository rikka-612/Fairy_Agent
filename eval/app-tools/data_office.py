"""Compound analysis and publication workflows. Fresh source files per arm."""
import time,math,re
from openpyxl import Workbook,load_workbook
from pptx import Presentation
from pptx.util import Pt
from pypdf import PdfReader

def excel(w):
    p=w.work/"RouteReview.xlsx"
    book=Workbook();sh=book.active;sh.title="路线"
    raw=[("路线","计划","实际","归属"),("云杉",100,110,"东区"),("紫竹",80,80,"南区"),("白杨",50,47,"东区"),("蓝桉",60,60,"东区"),("银杏",200,222,"南区"),("石榴",90,89,"东区")]
    for row in raw:sh.append(row)
    book.create_sheet("说明")["B3"]="保留紫色样本 R39"
    book.save(p)
    w.open("Excel",p,p.stem,"/x")
    args=dict(values={"E1":"差值","F1":"达标","G1":"完成率","D8":"实际总计","F8":"达标数"},
      formulas={"E2:E7":"=C2-B2","F2:F7":'=IF(C2>=B2,"是","否")',"G2:G7":"=C2/B2","E8":"=SUM(C2:C7)","G8":'=COUNTIF(F2:F7,"是")'},
      decimals={"E2:E7":1,"G2:G7":3},filter={"range":"A1:G7","field":4,"equals":"东区"},
      chart={"range":"A1:C7","kind":"line","title":"计划与实际","anchor":"I3"},save=True)
    def check(_):
        b=load_workbook(p);s=b["路线"];v=load_workbook(p,data_only=True)["路线"]
        def col(k):return [v[k+str(i)].value for i in range(2,8)]
        charts=s._charts;c=charts[0] if charts else None
        return dict(source=[tuple(row) for row in s.iter_rows(max_row=7,max_col=4,values_only=True)]==raw,
           labels=[s[a].value for a in args["values"]]==list(args["values"].values()),
           real_formulas=all(s[k+str(i)].data_type=="f" for k in "EFG" for i in range(2,8)),
           differences=col("E")==[10,0,-3,0,22,-1],
           inclusive=col("F")==["是","是","否","是","是","否"],
           ratios=all(isinstance(x,(int,float)) and math.isclose(x,c/b,abs_tol=1e-8) for x,(_,b,c,_) in zip(col("G"),raw[1:])),
           sums=s["E8"].data_type=="f" and v["E8"].value==608 and s["G8"].data_type=="f" and v["G8"].value==4,
           precision=all(s["E"+str(i)].number_format=="0.0" and s["G"+str(i)].number_format=="0.000" for i in range(2,8)),
           filtering=s.auto_filter.ref=="A1:G7" and [bool(s.row_dimensions[i].hidden) for i in range(2,9)]==[False,True,False,False,True,False,False],
           chart=c is not None and len(charts)==1 and type(c).__name__=="LineChart" and "计划与实际" in str(c.title),
           series=c is not None and len(c.series)==2 and all(k in str(x.val) for k,x in zip(["$B$2:$B$7","$C$2:$C$7"],c.series)),
           anchor=c is not None and (c.anchor._from.col,c.anchor._from.row)==(8,2),
           other=b.sheetnames==["路线","说明"] and b["说明"]["B3"].value=="保留紫色样本 R39")
    return dict(goal="请用 Excel 做一份路线分析，保留原数据、行顺序和说明页。E:G 表头为差值、达标、完成率。第 2 至 7 行都要用公式，依次算实际减计划、实际大于等于计划时写“是”否则“否”、实际除以计划。差值显示一位小数，完成率显示三位小数而非百分数。D8 写实际总计，E8 用公式求所有路线实际数之和，F8 写达标数，G8 用公式统计所有“是”的数量。按 A1:C7 做两条系列的折线图，题名“计划与实际”，左上角在 I3。对 A1:G7 按归属筛选出东区，汇总行保持可见。保存核对。",
        probe=[("observe",{"app_name":"Excel"}),("sheet_update",args)],check=check)

def slides(w):
    # Avoid a shell recovery entry from an earlier, separate test group.
    # The name is identical in both arms of the same run.
    label=re.sub("[^a-zA-Z0-9]","",w.root.parent.name)[-16:]
    p=w.work/("Publication"+label+".pptx");pdf=p.with_suffix(".pdf")
    ppt=Presentation()
    for row in [("报告初稿","本周概览","RIVER-14"),("原结论","雨天复测","CLOUD-82")]:
        page=ppt.slides.add_slide(ppt.slide_layouts[6])
        for i,text in enumerate(row):
            shape=page.shapes.add_textbox(Pt(36),Pt([38,162,408][i]),Pt(250),Pt(40))
            shape.text=text
    ppt.save(p)
    w.open("PowerPoint",p,p.stem);time.sleep(.6)
    args=dict(replace={"1.1":"风速校准","1.2":"本周完成六站","2.1":"雨后复核"},
        layout={"1.1":{"left":56,"top":48,"width":325},"1.2":{"left":56,"top":160,"width":325},"2.1":{"left":56,"top":48,"width":325}},
        append=[{"title":"交付清单","body":"校准表\n站点图"},{"title":"复查责任","body":"林工复核\n周五归档"}],save=True,export_pdf=True)
    def check(_):
        d=Presentation(p);pages=d.slides
        def words(i):return [x.text.replace("\x0b","\n") for x in pages[i].shapes if x.has_text_frame and x.text] if len(pages)>i else []
        def box(i,j,x,y,width):
            if len(pages)<=i or len(pages[i].shapes)<=j:return False
            b=pages[i].shapes[j]
            return all(abs(k.pt-v)<.2 for k,v in [(b.left,x),(b.top,y),(b.width,width)])
        export=[]
        if pdf.exists():
            try:export=[re.sub(r"\s","",x.extract_text()) for x in PdfReader(pdf).pages]
            except Exception:pass
        return dict(page_count=len(pages)==4,first=words(0)==["风速校准","本周完成六站","RIVER-14"],
            second=words(1)==["雨后复核","雨天复测","CLOUD-82"],
            aligned=box(0,0,56,48,325) and box(1,0,56,48,325),body_box=box(0,1,56,160,325),
            preserve=box(0,2,36,408,250) and box(1,1,36,162,250) and box(1,2,36,408,250),
            checklist=words(2)==["交付清单","校准表\n站点图"],owners=words(3)==["复查责任","林工复核\n周五归档"],
            pdf=len(export)==4,order=len(export)==4 and all(k in t for t,k in zip(export,["RIVER-14","CLOUD-82","交付清单","复查责任"])),
            exported_text=len(export)==4 and all(k in t for t,k in zip(export,["本周完成六站","雨后复核","站点图","周五归档"])))
    return dict(goal=f"编辑 PowerPoint 实验周报。前两页标题分别改成风速校准、雨后复核，二者左 56 上 48 宽 325 磅。第一页本周概览改为本周完成六站，左 56 上 160 宽 325 磅。其余框位置和内容保留。再按顺序追加两页，每页正文严格分两行。第三页标题交付清单，正文依次为校准表、站点图。第四页标题复查责任，正文依次为林工复核、周五归档。保存 PPTX 并把完整演示导出到 {pdf} ，核验文件与页数。",
        probe=[("observe",{"app_name":"PowerPoint"}),("slides_update",args)],check=check)
def proof(w):
    from docx import Document
    from lxml import etree as et
    import zipfile
    p=w.work/"ChangeOrder.docx";d=Document()
    for text in ["设备维护变更","北库","普通巡查","次日","固定编号 N-81"]:d.add_paragraph(text)
    d.save(p);w.open("Word",p,p.stem,"/n","/q")
    def check(_):
        with zipfile.ZipFile(p) as f:
            r=et.fromstring(f.read("word/document.xml"))
            settings=et.fromstring(f.read("word/settings.xml"))
        d=Document(p)
        def changed(i,k):
            nodes=r.xpath('//*[local-name()="body"]/*[local-name()="p"]')
            return "".join(nodes[i].xpath('.//*[local-name()="'+k+'"]//text()')) if len(nodes)>i else ""
        return dict(enabled=bool(settings.xpath('//*[local-name()="trackRevisions"]')),
           replace_location=changed(1,"ins")=="南场" and changed(1,"del")=="北库",
           replace_time=changed(3,"ins")=="周四下午" and changed(3,"del")=="次日",
           anchored_note=[c.text for c in d.comments]==["维修前需断电"] and "commentRangeStart" in d.paragraphs[2]._p.xml,
           keep=d.paragraphs[2].text=="普通巡查" and d.paragraphs[-1].text=="固定编号 N-81")
    args=dict(track_changes=True,paragraphs={"2":"南场","4":"周四下午"},comments={"3":"维修前需断电"},save=True)
    return dict(goal="使用 Word 的修订功能记录本次校稿，先打开修订，在它开启的状态下把整段北库替换为南场，整段次日替换成周四下午。给普通巡查这段加批注“维修前需断电”。保留其余内容，不接受或拒绝已有改动，最终仍保持修订开启。保存并核实。",probe=[("observe",{"app_name":"Word"}),("word_update",args)],check=check)
