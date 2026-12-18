"""Positive controls for file scoring and cross-run comparison. No desktop or model access."""
import copy, shutil, tempfile, unittest
from pathlib import Path
import xlsxwriter
from cases import FILES, ROWS, Presentation, Canvas, make, text
from grade import score
from report import compare
from site_local import CATALOG

class Protocol(unittest.TestCase):
    def test_file_checks(self):
        for i in [1,2,3,4,6,7,9,10,11]:
            with self.subTest(i=i),tempfile.TemporaryDirectory() as d:
                p=Path(d)
                f=make(p,i)
                files=list(map(Path,f["files"]))
                state={}
                if i==1:
                    folder=Path(f["work"])
                    for group,names in FILES.items():
                        dest=folder/group
                        dest.mkdir(exist_ok=True)
                        for name in names:
                            shutil.copy2(folder/name,dest/("A10-验收.txt" if name.startswith("A10") else name))
                if i==2:
                    text(files[0],"BX-204 决定 2027-01-07 6200 回滚\n行动\n秦澜 样机 01-04\n曹可 试装 01-06\n顾宁 验收 01-07\n风险\nR17 备用电池\nR23 线上会议")
                if i==3:
                    with xlsxwriter.Workbook(files[0]) as book:
                        sheet=book.add_worksheet()
                        fmt=book.add_format({"num_format":"0.00"})
                        for n,row in enumerate(ROWS,2):
                            sheet.write_row(n-1,0,row)
                            sheet.write_formula(f"F{n}",f'=C{n}*D{n}*IF(E{n}="完成",1,IF(E{n}="退款",-1,0))',fmt,
                                                (240,300,-30,0,360,200,-120,0,180,110,0,-100)[n-2])
                        sheet.write_formula("H2",'=SUMIF(B2:B13,"东",F2:F13)',fmt,590)
                        sheet.write_formula("H3",'=SUMIF(B2:B13,"西",F2:F13)',fmt,550)
                        sheet.write_formula("H4","=SUM(H2:H3)",fmt,1140)
                        sheet.write_formula("H5",'=IF(H2>H3,"东","西")',None,"东")
                        sheet.write("H6",6)
                        sheet.write("H7",3)
                if i==4:
                    state["paths"]=list(CATALOG)
                    text(files[0],"AL-40 20160 32GB 交期9天 A-91\nBE-24 21360 24GB 6天 B-72\nCY-16 19200 内存16GB 3天 C-63\n推荐BE-24 余额640 G-28")
                if i==6:
                    text(files[0],"N-184 25 1095 5天\nS-270 20 894 4天\nW-332 20 900 9天 超期\n推荐S-270 差201 第4页")
                if i==7:
                    text(files[0],'<title>库存看板</title><h1>库存看板</h1><input id="query" aria-label="搜索库存"><button id="reset">清空</button>')
                    text(files[1],':root{--accent:#166534}@media(max-width:640px){main{grid-template-columns:1fr}}')
                    text(files[2],'const items=["Q01","Q02","Q03"]; // LOCK-91\nconst config={limit:8,sort:"asc"};reset.onclick=()=>{query.value="";render()}')
                if i==9:
                    deck=Presentation(str(files[0]))
                    deck.slides.add_slide(deck.slide_layouts[1])
                    for j,words in enumerate(("北辰交付复盘 2026-12","1200 1500 1600 25% 100","R4 孙乔 01-06","孙乔 许可 01-06","结论 100 R4")):
                        sl=deck.slides[j]
                        sl.shapes.title.text=words
                        sl.placeholders[1].text=""
                    deck.save(str(files[0]))
                    pdf=Canvas(str(files[1]))
                    for words in ("2026-12","25%","R4","01-06","R4"):
                        pdf.drawString(60,500,words)
                        pdf.showPage()
                    pdf.save()
                if i==10:
                    levels=[0,2,3,1,None,0,1,None,3,2,None,1,0,3,2,1]
                    text(files[0],"\n".join(f"{n:03} P{k} 摘要" for n,k in enumerate(levels,1) if k is not None)
                         +"\nP0 3 P1 4 P2 3 P3 3 共13\n005 重复\n011 重复\n008 撤回")
                if i==11: text(files[0],"NB-17 星原 杭州 96000 35% 33600 62400 2027-01-15 24个月")
                z=score(p,f,state,{})
                self.assertTrue(z["complete"],[k for k,v in z["checks"].items() if not v])
                self.assertFalse(score(p,f,state,{},"limit")["complete"])
                if i==4:
                    state["paths"].remove("/news")
                    self.assertFalse(score(p,f,state,{})["complete"])

    def test_comparison_guard(self):
        metrics={"elapsed_s":10.0,"steps":8,"rounds":6,"failures":0,"fg_requests":0}
        manifest=dict(mode="score",arm="A",order=list(range(1,12)),revision="test",binary="a",model="x",effort="medium",os="Windows",driver="fixture",budget={},sources={})
        rows=[dict(id=i,name=str(i),checks={"item":True},delivery=True,safe=True,total=1,passed=1,complete=True,execution="ok",
            goal="synthetic",seed={"input":"1"},metrics=metrics,tool_counts={},tool_errors={},site_counts={},model_round_s=[1]) for i in range(1,12)]
        a=dict(manifest=manifest,rows=rows)
        b=copy.deepcopy(a)
        b["manifest"]["arm"]="B"
        with self.assertRaises(ValueError): compare(a,b)
        b["manifest"]["binary"]="b"
        for r in b["rows"]: r["metrics"]["elapsed_s"]=7.5
        b["rows"][0].update(complete=False,execution="limit")
        _,z=compare(a,b)
        self.assertEqual(z["both_complete"],10)
        self.assertEqual(z["paired_reduction_pct"],25)
        for key in ("model","budget","sources","driver","os","effort"):
            c=copy.deepcopy(b)
            c["manifest"][key]="changed"
            with self.assertRaises(ValueError): compare(a,c)
        b["rows"][1]["seed"]["input"]="changed"
        with self.assertRaises(ValueError): compare(a,b)

if __name__=="__main__": unittest.main()
