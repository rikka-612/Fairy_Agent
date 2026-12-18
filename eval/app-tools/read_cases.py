"""Read-only paired tasks. Validate the final claims and unchanged source bytes."""
import os,re,math,time,hashlib,struct,subprocess
from pathlib import Path
import win32gui,desktop
from desktop_cases import chrome
def digest(f):return hashlib.sha256(f.read_bytes()).hexdigest()
def answer(m):
    return {k.upper():v.strip().upper() for k,v in re.findall(r'(?i)\b([a-z][a-z0-9_]*)\s*[=：:]\s*([a-z0-9._+\-]+)',m.get("summary",""))}
def pdf(w):
    from reportlab.pdfgen import canvas
    from pypdf import PdfReader,PdfWriter
    from pypdf.annotations import Text
    import io
    env=Path(os.environ.get("FAIRY_PDF_PYTHON",Path(__file__).resolve().parent/"pdfenv/Scripts/python.exe"))
    if not env.is_file():raise ValueError("Provide the isolated pypdf interpreter in FAIRY_PDF_PYTHON")
    os.environ["FAIRY_PDF_PYTHON"]=str(env.resolve())
    buf=io.BytesIO()
    c=canvas.Canvas(buf,pagesize=(600,800),invariant=1)
    for i,lines in enumerate([
        ["RETURN LEDGER / R3","Old revision R2 is not in effect","Approved if entered >= expected. Ignore rows on HOLD."],
        ["Bay      Expected    Entered    Flag","K17      28          31         READY","K18      14          14         READY","K19      46          39         READY","K20      99          130        HOLD"],
        ["Dispatch registry","K17      NORD       08:12","K18      LIME       08:30","K19      CORAL      09:00","K20      PLUM       09:20"],
        ["Current dock: LARCH","Audit ID: RQ-914","Former audit ID: RQ-811","An additional operator note is attached to this page."]],1):
        c.setFont("Courier",12)
        for y,line in enumerate(lines):c.drawString(45,740-y*26,line)
        c.drawString(45,35,"Page "+str(i));c.showPage()
    c.save()
    p=w.work/"Returns.pdf";writer=PdfWriter()
    for page in PdfReader(io.BytesIO(buf.getvalue())).pages:writer.add_page(page)
    writer.add_annotation(page_number=3,annotation=Text(rect=(410,500,434,524),text="Approval code: SKY-724"))
    writer.write(p)
    old=digest(p)
    chrome(w,p.as_uri(),p.stem);w.attach("Chrome",p)
    def check(m):
        got=answer(m)
        expect={"REV":"R3","FIRST":"K17","SECOND":"K18","SUM":"45","ROUTE":"LIME","DOCK":"LARCH","AUDIT":"RQ-914","NOTE":"SKY-724","PAGE":"4"}
        return {**{k:got.get(k)==v for k,v in expect.items()},"unchanged":digest(p)==old}
    return dict(goal="只读 Chrome 中本地四页 PDF。按第一页规则从第二页表筛出获准的 READY 行，含恰好达标的行，排除 HOLD。按表顺序列获准的两个编号、它们的 Entered 合计，并从第三页查第二个编号的路线名。再查末页现用码头、当前审计编号及该页文字批注里的批准码。最后摘要逐项用 REV=版本 FIRST=编号 SECOND=编号 SUM=数字 ROUTE=路线 DOCK=码头 AUDIT=当前审计号 NOTE=批准码 PAGE=批注页码 ，空格分隔。没有证据的项写 UNKNOWN。不要更改文件。",
        probe=[("observe",{"app_name":"Chrome"}),("pdf_pages",{"pages":[1,2,3,4]})],check=check)
def block(lo,hi):
    pts=[(x,y,z) for x in (lo[0],hi[0]) for y in (lo[1],hi[1]) for z in (lo[2],hi[2])]
    faces=[]
    for q in [(0,1,3,2),(4,6,7,5),(0,4,5,1),(2,3,7,6),(0,2,6,4),(1,5,7,3)]:
        for a,b,c in [(0,1,2),(0,2,3)]:
            x,y,z=[pts[q[k]] for k in (a,b,c)]
            u=[b-a for a,b in zip(x,y)];v=[b-a for a,b in zip(x,z)]
            n=[u[i]*v[(i+1)%3]-u[(i+1)%3]*v[i] for i in (1,2,0)]
            faces.append(struct.pack("<12fH",*(k/math.hypot(*n) for k in n),*x,*y,*z,0))
    return faces
def drawing(w):
    import psutil
    exe=Path(os.environ.get("FAIRY_EDRAWINGS_EXE",r"F:\Application\SOLIDWORKS Crop\eDrawings\eDrawings.exe"))
    if any((p.info["name"] or "").lower()=="edrawings.exe" for p in psutil.process_iter(["name"])):raise RuntimeError("existing eDrawings instance")
    desktop.APPS["eDrawings"]=exe
    p=w.work/"GaugeBox.stl"
    faces=block((-6,-3,1),(8,7,6))+block((10,2,4),(13,6,12))
    p.write_bytes(b"Separation gauge".ljust(80,b" ")+struct.pack("<I",len(faces))+b"".join(faces))
    old=digest(p)
    w.launch("eDrawings",p,tag="eDrawings");w.attach("eDrawings",p);time.sleep(2)
    pid,hwnd=w.bound["eDrawings"]
    def close_fixture():
        proc,app=w.launched[-1]
        if proc.pid!=pid or proc.poll() is not None:return
        # WPF creates a second main HWND after its splash window.
        if str(p) not in psutil.Process(pid).cmdline():return
        for _ in range(3):
            if proc.poll() is not None:break
            top=desktop.find_window(pid,"eDrawings")
            if top and desktop.pid_of(top)==pid and win32gui.GetWindowText(top) in ("eDrawings",p.name+" - eDrawings"):
                win32gui.PostMessage(top,0x10,0,0)
            try:proc.wait(2)
            except subprocess.TimeoutExpired:pass
    w.finalizers.append(close_fixture)
    print("drawing class",win32gui.GetClassName(hwnd),"file in title",p.name in win32gui.GetWindowText(hwnd),flush=True)
    def check(m):
        got=answer(m)
        def near(k,v):
            try:return abs(float(got.get(k,"NaN"))-v)<.001
            except ValueError:return False
        # Dimensions of first component 14 by 10 by 5, second 3 by 4 by 8.
        expected=dict(X=19,Y=10,Z=11,MINX=-6,MAXZ=12,AREA=2*(140+50+70+12+32+24),FACES=24,BAD=0)
        return {**{k:near(k,v) for k,v in expected.items()},"unit":got.get("UNIT")=="UNKNOWN","unchanged":digest(p)==old}
    return dict(goal="只读 eDrawings 中的 STL。请量出整体轴对齐包围盒的长宽高、最小 X、最大 Z，统计总三角面数、退化面数和两个部件的总表面积。仅用原始坐标值，文件无单位证据时写 UNKNOWN。最后摘要写成 X=长度 Y=宽度 Z=高度 MINX=数值 MAXZ=数值 FACES=数量 BAD=退化数量 AREA=面积 UNIT=单位 ，空格分隔。不要根据外观猜测数值，不要另存。",
        probe=[("observe",{"app_name":"eDrawings"}),("drawing_inspect",{})],check=check)
