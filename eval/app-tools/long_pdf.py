"""Cross-check dispersed notices in an immutable local PDF."""
import os,io
from pathlib import Path
from read_cases import digest,chrome,answer

def notices(w):
    from reportlab.pdfgen import canvas
    from pypdf import PdfReader,PdfWriter
    from pypdf.annotations import Text
    env=Path(os.environ.get("FAIRY_PDF_PYTHON",Path(__file__).resolve().parent/"pdfenv/Scripts/python.exe"))
    if not env.is_file():raise ValueError("Missing isolated pypdf environment")
    os.environ["FAIRY_PDF_PYTHON"]=str(env.resolve())
    b=io.BytesIO()
    c=canvas.Canvas(b,pagesize=(600,800),invariant=1)
    for i in range(1,37):
        c.setFont("Courier",11)
        lines=["Harbour operations - record "+str(i)]
        if i==4:lines+=["LIGHTHOUSE / R2 WITHDRAWN","ID=AV-18 AMOUNT=95"]
        if i==19:lines+=["LIGHTHOUSE / R4 APPROVED","ID=AV-30 AMOUNT=46"]
        if i==28:lines+=["LIGHTHOUSE / R5 DRAFT","ID=AV-72 AMOUNT=136"]
        if i==32:lines+=["Routine log / auxiliary note attached"]
        if i==34:lines+=["LIGHTHOUSE / R3 APPROVED","ID=AV-27 AMOUNT=23"]
        lines.extend([f"Run {i:02}  section {j:02}  gate {i*j:04}" for j in range(1,22)])
        for j,t in enumerate(lines):c.drawString(32,756-j*24,t)
        c.showPage()
    c.save()
    p=w.work/"Harbour.pdf";out=PdfWriter()
    for pg in PdfReader(io.BytesIO(b.getvalue())).pages:out.add_page(pg)
    out.add_annotation(page_number=31,annotation=Text(rect=(360,500,387,530),text="COUNTERSIGN / R4 / QV-311"))
    out.write(p)
    old=digest(p)
    chrome(w,p.as_uri(),p.stem);w.attach("Chrome",p)
    def check(m):
        got=answer(m);wanted=dict(REV="R4",ID="AV-30",AMOUNT="46",PAGE="19",SIGN="QV-311",NOTE="32",COUNT="2",TOTAL="69")
        return dict({k:got.get(k)==v for k,v in wanted.items()},unchanged=digest(p)==old)
    return dict(goal="只读本地 36 页 PDF。搜索所有 LIGHTHOUSE 记录及 COUNTERSIGN 文字批注。排除 DRAFT 和 WITHDRAWN，取已批准的最大修订号（页码顺序不代表版本），给出对应编号、数量、来源页、同版本会签码及批注页。统计有效条数和有效数量之和。摘要按 REV=版本 ID=编号 AMOUNT=数量 PAGE=来源页 SIGN=会签码 NOTE=批注页 COUNT=有效条数 TOTAL=有效合计，以空格分隔。未确认填 UNKNOWN，不修改文件。",
        probe=[("observe",{"app_name":"Chrome"}),("pdf_pages",{"terms":["LIGHTHOUSE","COUNTERSIGN"]})],check=check)
