"""One bounded real Adobe COM round-trip on a new unshared fixture.
Does not launch, kill or quit the host, process another document or use keyboard input.
"""
import argparse,ctypes,hashlib,json,os,struct,subprocess,time
from pathlib import Path
import win32gui,win32process,win32com.client,psutil

def cmd(ai):
    if ai:
        steps=[
            dict(op="board_edit",board=1,name="Index"),
            dict(op="board",name="Legend",x=660,y=0,w=280,h=240),
            dict(op="layer",name="Key"),
            dict(op="rect",layer="Key",name="Panel",x=24,y=112,w=592,h=156,radius=12,fill="#F0F5F4",stroke="#105959",weight=2),
            dict(op="text",layer="Key",name="Title",text="FIELD INDEX",x=34,y=26,size=24,fill="#084943"),
            dict(op="duplicate",source="Title",name="Second",text="Point 02",size=13,dx=0,dy=48),
            dict(op="edit",name="Origin",fill="#104854",dx=400),
            dict(op="ellipse",name="Sun",layer="Key",x=36,y=132,w=96,h=96,gradient=["#D7D460","#FFA151"]),
            dict(op="polygon",name="Token",layer="Key",x=170,y=160,w=78,h=78,sides=6,fill="#158577"),
            dict(op="star",name="Beacon",layer="Key",x=270,y=142,w=90,h=90,sides=5,fill="#EE7153"),
            dict(op="layout",members=["Sun","Token","Beacon"],x=55,y=142,gap=52,columns=3),
            dict(op="align",members=["Sun","Token","Beacon"],edge="centerY"),
            dict(op="path",name="Trace",layer="Key",points=[[33,332,33,332,155,250],[323,332,245,414,410,284],[582,332]],stroke="#008476",weight=4),
            dict(op="group",layer="Key",name="LegendShapes",members=["Token","Beacon"]),
            dict(op="ellipse",board=2,name="Mask",layer="Key",x=35,y=40,w=134,h=134,fill="#112233"),
            dict(op="rect",board=2,name="Tint",layer="Key",x=20,y=20,w=180,h=180,fill="#DDEC41"),
            dict(op="clip",layer="Key",name="Clip",members=["Mask","Tint"])]
    else:
        steps=[
            dict(op="group",name="Card"),
            dict(op="rect",name="Banner",x=20,y=20,w=600,h=135,fill="#04423E",layer="Card"),
            dict(op="text",name="Title",text="FIELD INDEX",x=38,y=70,size=28,fill="#FFFFFF",layer="Card"),
            dict(op="duplicate",name="Line2",source="Title",text="North shore",size=16,dx=0,dy=52,opacity=80),
            dict(op="edit",name="Line2",rename="Subhead",fill="#FFF08C"),
            dict(op="canvas",w=660,h=440),
            dict(op="resize",w=495,h=330)]
    return dict(steps=steps,png=True)

def create(ai,p,js):
    action="""var d=app.documents.add(DocumentColorSpace.RGB,640,420);d.layers[0].name="Source";
    var a=d.pathItems.rectangle(390,30,80,40);a.name="Origin";a.filled=true;
    var opts=new IllustratorSaveOptions();opts.pdfCompatible=true;""" if ai else """
    var d=app.documents.add(new UnitValue(640,"px"),new UnitValue(420,"px"),72,"CreativeFixture",NewDocumentMode.RGB,DocumentFill.TRANSPARENT);
    d.artLayers[0].name="Source";var opts=new PhotoshopSaveOptions();opts.layers=true;"""
    v=js('(function(p){if(app.documents.length||new File(p).exists)return "busy";'+action+
         'd.saveAs(new File(p),opts);return d.saved?"ready":"busy";})('+json.dumps(str(p))+');')
    if v!="ready":raise RuntimeError("Only an idle application with no documents and a fresh folder is supported")

def check(ai,js,out):
    source="""return [d.artboards.length,d.artboards[1].name,d.layers.length,d.groupItems.getByName("Clip").clipped,
        d.groupItems.getByName("LegendShapes").pageItems.length,d.pathItems.getByName("Trace").pathPoints.length,
        d.pathItems.getByName("Sun").fillColor.typename,d.textFrames.getByName("Second").contents,d.textFrames.length,
        d.pathItems.getByName("Origin").left>350,Math.abs(d.pathItems.getByName("Sun").top-d.pathItems.getByName("Beacon").top)<8].join("|");""" if ai else """
        var g=d.layerSets.getByName("Card");var t=g.artLayers.getByName("Subhead");
        return [d.width.as("px"),d.height.as("px"),g.artLayers.length,t.textItem.contents,Math.round(t.opacity),
         g.artLayers.getByName("Title").textItem.contents,d.artLayers.getByName("Source").name].join("|");"""
    q='''(function(p){var d=app.open(new File(p));if(d.fullName.fsName!==p)return "wrong";
        try{'''+source+'''}finally{d.close(SaveOptions.DONOTSAVECHANGES);}})('''+json.dumps(str(out))+');'
    got=js(q)
    target="2|Legend|2|true|2|3|GradientColor|Point 02|2|true|true" if ai else "495|330|3|North shore|80|FIELD INDEX|Source"
    if got!=target:raise ValueError((got,target))
    return got
def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("host",choices=("Illustrator","Photoshop"))
    parser.add_argument("binary",type=Path)
    parser.add_argument("folder",type=Path)
    args=parser.parse_args()
    ai=args.host=="Illustrator"
    exe=args.binary.resolve(strict=True)
    root=args.folder.resolve()
    root.mkdir(exist_ok=False)
    windows=[]
    def visit(h,_):
        if win32gui.IsWindowVisible(h) and win32gui.GetClassName(h).lower()==args.host.lower():
            pid=win32process.GetWindowThreadProcessId(h)[1]
            if psutil.Process(pid).name().lower()==args.host.lower()+".exe":windows.append((pid,h))
        return True
    win32gui.EnumWindows(visit,None)
    if len(windows)!=1:raise ValueError("No unique Adobe main window")
    pid,hwnd=windows[0]
    def responsive():
        if ctypes.windll.user32.IsHungAppWindow(hwnd) or not win32gui.IsWindowEnabled(hwnd):raise RuntimeError("Adobe busy")
    responsive()
    a=win32com.client.GetActiveObject(args.host+".Application")
    js=a.DoJavaScript
    path=root/("CreativeFixture.ai" if ai else "CreativeFixture.psd")
    create(ai,path,js)
    def digest():return hashlib.sha256(path.read_bytes()).hexdigest()
    before=digest()
    try:
        spec=dict(hwnd=hwnd,pid=pid,app=args.host,command=cmd(ai))
        path.with_suffix(".json").write_text(json.dumps(spec),encoding="utf8")
        start=time.monotonic()
        test="computer::window_ops::adobe::synthetic_document_only"
        completed=subprocess.run([str(exe),"--exact",test,"--ignored","--nocapture"],cwd=root,
            env=dict(os.environ,FAIRY_ADOBE_FIXTURE=str(path)),capture_output=True,encoding="utf8",errors="replace",timeout=24)
        print(completed.stdout[-500:],completed.stderr[-380:])
        if completed.returncode or "1 passed" not in completed.stdout:raise RuntimeError("tool harness failed")
        elapsed=round(time.monotonic()-start,2)
        responsive()
        if before!=digest():raise RuntimeError("source changed")
        out=path.with_stem("CreativeFixture-Fairy")
        data=out.with_suffix(".png").read_bytes()
        if not data.startswith(b"\x89PNG") or struct.unpack(">II",data[16:24])!=((640,420) if ai else (495,330)):raise ValueError("preview size")
        result=check(ai,js,out)
        report=dict(version=a.Version,seconds=elapsed,app=args.host,ops=len(spec["command"]["steps"]),check=result,unchanged=True)
        print(report)
        (root/"report.json").write_text(json.dumps(report),encoding="utf8")
    finally:
        responsive()
        js('(function(p){if(app.documents.length&&app.activeDocument.fullName.fsName===p&&app.activeDocument.saved)app.activeDocument.close(SaveOptions.DONOTSAVECHANGES);return "done";})('+json.dumps(str(path))+');')
if __name__=="__main__":main()
