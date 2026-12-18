"""Real desktop publishing and packaging work using RikkaAgent project files."""
from pathlib import Path
from functools import partial
from pptx import Presentation
from pptx.util import Pt
from project_office import ROOT, MANUAL
import time

SLIDES=[
    "把第一页标题改成“桌面任务指南”，左移到 32 磅、上边距 40 磅，保留第二页。",
    "把两页标题统一设置 26 磅、加粗、居中，其他内容保持原样。",
    "在第二页写入两行演讲者备注“演示任务入口”和“说明退出方式”，第一页不加备注。",
    "新增最后一页，标题“反馈”，正文“请记录软件版本与复现步骤”。保持原有页序。",
    "为两页分别设置自动换页，第一页 7 秒，第二页 11 秒，不改文字。",
    "第一页标题替换为“RikkaAgent”，第二页标题改成“任务操作”。另导出同目录同名 PDF，两页顺序不变。",
]

def deck(n,w):
    from zipfile import ZipFile
    import xml.etree.ElementTree as ET
    p=w.work/f"Guide{n+1:02}.pptx"
    prs=Presentation()
    original=[]
    for title,file in [("概述","overview.md"),("任务","tasks.md")]:
        body=next(line.strip() for line in (MANUAL/file).read_text("utf8").splitlines()
                  if len(line.strip())>20 and not line.startswith("#"))[:120]
        slide=prs.slides.add_slide(prs.slide_layouts[6])
        for y,text in [(60,title),(150,body)]:
            box=slide.shapes.add_textbox(Pt(50),Pt(y),Pt(590),Pt(200 if y>100 else 60))
            box.text_frame.word_wrap=True
            box.text=text
        original.append([title,body])
    prs.save(p)
    w.open("PowerPoint",p,p.stem)
    time.sleep(.4)
    def check(_):
        d=Presentation(p)
        a,b=d.slides[0],d.slides[1]
        title=a.shapes[0]
        expected=[r.copy() for r in original]
        if n==0:expected[0][0]="桌面任务指南"
        if n==5:expected[0][0],expected[1][0]="RikkaAgent","任务操作"
        checks=dict(content=[[s.text for s in page.shapes] for page in (a,b)]==expected,
                    count=len(d.slides)==(3 if n==3 else 2))
        if n==0:checks["placement"]=abs(title.left.pt-32)<.3 and abs(title.top.pt-40)<.3
        if n==1:
            for k,s in enumerate([a,b]):
                para=s.shapes[0].text_frame.paragraphs[0]
                r=para.runs[0].font
                size=r.size or para.font.size
                checks[f"title{k}"]=bool(size and size.pt==26 and (r.bold or para.font.bold) and int(para.alignment or 0)==2)
        if n==2:
            checks["speaker"]=b.has_notes_slide and b.notes_slide.notes_text_frame.text.strip()=="演示任务入口\n说明退出方式"
            checks["no_first_note"]=not a.has_notes_slide or not a.notes_slide.notes_text_frame.text.strip()
        if n==3:
            checks["append"]=len(d.slides)==3 and [s.text for s in d.slides[2].shapes if s.has_text_frame and s.text]==["反馈","请记录软件版本与复现步骤"]
        if n==4:
            with ZipFile(p) as z:
                for j,t in enumerate(["7000","11000"],1):
                    slide=ET.fromstring(z.read(f"ppt/slides/slide{j}.xml"))
                    checks[f"timer{j}"]=any(x.get("advTm")==t for x in slide.iter() if x.tag.endswith("}transition"))
        if n==5:
            from pypdf import PdfReader
            pdf=p.with_suffix(".pdf")
            pages=PdfReader(pdf).pages if pdf.exists() else []
            checks["export"]=len(pages)==2 and all(expected[i][0] in "".join(pages[i].extract_text().split()) for i in (0,1))
        return checks
    return dict(goal="在 PowerPoint 中编辑使用指南。"+SLIDES[n]+"未提及的文字保持原样，保存原演示文稿，复核结果。",check=check)

def package(n,w):
    files=["tasks.md","settings.md","data.md","limits.md","mobile.md"]
    source={f:(MANUAL/f).read_bytes() for f in files}
    for name,content in source.items():(w.work/name).write_bytes(content)
    w.prepare(1)
    w.attach("Explorer",w.work)
    targets=[
        {"Desktop/tasks.md":"tasks.md","Desktop/settings.md":"settings.md",
         "Phone/mobile.md":"mobile.md","Phone/data.md":"data.md"},
        {"01-tasks.md":"tasks.md","02-settings.md":"settings.md","03-limits.md":"limits.md"},
        {"Review/UserData.md":"data.md","Review/Scope.md":"limits.md"},
    ][n]
    jobs=[
        "创建 Desktop 存放 tasks.md 和 settings.md 的副本，创建 Phone 存放 mobile.md 和 data.md 的副本，保留原件。",
        "按阅读次序重命名原文件，把 tasks.md、settings.md、limits.md 依次改成 01-tasks.md、02-settings.md、03-limits.md，不新建文件。",
        "新建 Review 目录，把 data.md 和 limits.md 复制成该目录下的 UserData.md 和 Scope.md；保持原件。",
    ]
    def check(_):
        actual={f.relative_to(w.work).as_posix():f.read_bytes() for f in w.work.rglob("*") if f.is_file()}
        expected={f:b for f,b in source.items() if n!=1 or f not in targets.values()}
        expected.update({dst:source[src] for dst,src in targets.items()})
        return dict(paths=set(actual)==set(expected),contents=actual==expected,
                    folders={p.name for p in w.work.iterdir() if p.is_dir()}=={k.split("/")[0] for k in targets if "/" in k})
    return dict(goal="请在当前 Explorer 窗口整理项目使用手册。"+jobs[n]+"其余文件保持不变，核对结果。",check=check)

for i in range(len(SLIDES)):
    globals()[f"deck{i+1:02}"]=partial(deck,i)
for i in range(3):
    globals()[f"pack{i+1:02}"]=partial(package,i)
