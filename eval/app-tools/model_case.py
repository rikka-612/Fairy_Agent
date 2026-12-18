"""Create a new synthetic part only in a private SolidWorks process. No user sessions."""
from pathlib import Path
import os,time
import win32com.client,pythoncom,psutil,win32gui
import desktop
from read_cases import digest,answer

import win32gui as g,win32process as w
def dismiss(pid):
    def visit(h,_):
        if w.GetWindowThreadProcessId(h)[1]==pid and g.IsWindowVisible(h) and g.GetClassName(h)=='#32770':
            text=[]
            g.EnumChildWindows(h,lambda c,_:text.append(g.GetWindowText(c)) if g.IsWindowVisible(c) and g.GetClassName(c)=='Static' else True,None)
            message=" ".join(" ".join(text).split())
            if g.GetWindowText(h).strip()=="COMSOL" and message.startswith("LiveLink for COMSOL (5.4) does not support this version of the SOLIDWORKS software.") and message.endswith("Show this message at startup?"):
                # Preserve the current startup warning. Never disable add-ins.
                button=g.GetDlgItem(h,6)
                if g.GetWindowText(button).strip() in ("是(&Y)","&Yes"):g.PostMessage(button,0xF5,0,0)
                return True
            if g.GetWindowText(h)=="SOLIDWORKSInspection" and message=="Log file could not be deleted":
                info=g.GetDlgItem(h,2)
                if g.GetWindowText(info)=="确定":g.PostMessage(info,0xF5,0,0)
                return True
            ok=g.GetDlgItem(h,2)
            if ok and g.GetWindowText(ok)=='确定' and len(text)==1 and text[0]=='LiveLink for COMSOL 检测到其他 CAD 程序实例可能正在运行，因此不能与这个 CAD 程序实例同步。':
                g.PostMessage(ok,0xF5,0,0)
        return True
    g.EnumWindows(visit,None)
def method(obj,name,*args):
    # SolidWorks exposes several zero-argument methods as properties in late binding.
    obj._FlagAsMethod(name)
    return getattr(obj,name)(*args)
def plate(w):
    template=Path(os.environ.get("FAIRY_SW_TEMPLATE",r"C:\ProgramData\SOLIDWORKS\SOLIDWORKS 2021\templates\gb_part.prtdot"))
    if not template.is_file():raise RuntimeError("Set FAIRY_SW_TEMPLATE")
    p=w.work/"GaugePlate.SLDPRT"
    before=set(psutil.pids())
    exe=Path(os.environ.get("FAIRY_SW_EXE",r"F:\Application\SOLIDWORKS Crop\SOLIDWORKS\SLDWORKS.exe"))
    import subprocess
    child=subprocess.Popen([str(exe),"/r","/b"],cwd=w.work,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    pid=child.pid
    rot=pythoncom.GetRunningObjectTable();ctx=pythoncom.CreateBindCtx(0)
    start=time.monotonic()
    sw=None
    while time.monotonic()-start<65 and child.poll() is None:
        try:
            for key in rot:
                if key.GetDisplayName(ctx,None)==f"SolidWorks_PID_{pid}":
                    candidate=win32com.client.dynamic.Dispatch(rot.GetObject(key).QueryInterface(pythoncom.IID_IDispatch))
                    if method(candidate,"GetProcessID")==pid:
                        sw=candidate
                        break
        except pythoncom.com_error:pass
        if sw is not None:break
        time.sleep(.5)
    if sw is None:raise RuntimeError("SolidWorks did not publish the test PID")
    if pid in before or psutil.Process(pid).name().lower()!="sldworks.exe":raise RuntimeError("SolidWorks did not create an isolated process")
    if method(sw,"GetDocumentCount")!=0:raise RuntimeError("Not an empty instance")
    owned={}
    def close():
        if not psutil.pid_exists(pid) or method(sw,"GetProcessID")!=pid:return
        w.bound.pop("SolidWorks",None)
        if method(sw,"GetDocumentCount")==1 and owned.get("doc") is not None:
            part=owned["doc"]
            if method(part,"GetPathName") in ("",str(p)):
                method(sw,"CloseDoc",method(part,"GetTitle"))
        if method(sw,"GetDocumentCount")==0:
            method(sw,"ExitApp")
            try:child.wait(9)
            except subprocess.TimeoutExpired:pass
    w.finalizers.append(close)
    # A local add-in can show a one-button informational notice when the
    # second session starts. Match the exact text, process and button only.
    import threading
    done=threading.Event()
    def watch():
        while not done.wait(.4) and child.poll() is None:
            try:dismiss(pid)
            except Exception:pass
    threading.Thread(target=watch,daemon=True).start()
    w.finalizers.insert(0,done.set)
    sw.Visible=True
    doc=method(sw,"NewDocument",str(template),0,0.,0.)
    if not doc:raise RuntimeError("Part creation failed")
    owned["doc"]=doc
    feat=method(doc,"FirstFeature")
    for _ in range(60):
        if not feat or method(feat,"GetTypeName2")=="RefPlane":break
        feat=method(feat,"GetNextFeature")
    if not feat or not method(feat,"Select2",False,0):raise RuntimeError("No datum plane")
    sk=doc.SketchManager
    method(sk,"InsertSketch",True)
    method(sk,"CreateCornerRectangle",0.,0.,0.,.073,.042,0.)
    boss=method(doc.FeatureManager,"FeatureExtrusion2",True,False,False,0,0,.017,.01,False,False,False,False,0.,0.,False,False,False,False,True,True,True,0,0.,False)
    if not boss:raise RuntimeError("Extrusion failed")
    boss.Name="MountPad"
    method(doc,"ClearSelection2",True)
    if method(doc,"SaveAs3",str(p),0,1)!=0 or not p.is_file():raise RuntimeError("Could not save test part")
    count=method(doc,"GetFeatureCount")
    config=doc.ConfigurationManager.ActiveConfiguration.Name
    frame=method(sw,"Frame")
    hwnd=method(frame,"GetHWnd")&0xffffffff
    if desktop.pid_of(hwnd)!=pid or not win32gui.IsWindowVisible(hwnd):raise RuntimeError("No isolated main window")
    w.bound["SolidWorks"]=(pid,hwnd);w.attach("SolidWorks",p)
    # Wait for initial add-in and loading dialogs to go away. Do not
    # dispatch any model action while an interactive prompt is present.
    for _ in range(60):
        time.sleep(.5)
        try:dismiss(pid)
        except Exception:pass
        if win32gui.IsWindowEnabled(hwnd):
            time.sleep(.65)
            if win32gui.IsWindowEnabled(hwnd):break
    else:raise RuntimeError("Fixture modal")
    old=digest(p)
    original_flag=method(doc,"GetSaveFlag")
    def check(m):
        result=answer(m)
        try:depth=abs(float(result.get("DEPTH","nan"))-.017)<1e-8
        except ValueError:depth=False
        return dict(part=result.get("TYPE")=="PART",extrusion=result.get("BOSS")=="MOUNTPAD",depth=depth,
                    count=result.get("COUNT")==str(count),configuration=config.upper() in m.get("summary","").upper(),
                    unchanged=digest(p)==old and method(doc,"GetSaveFlag")==original_flag)
    return dict(goal="只读当前 SolidWorks 模型，不改变视图、特征或文件。辨别文档类型、活动配置名、API 的特征总数、末尾实体拉伸的名称及该特征的深度系统值。请在最终摘要用 TYPE=英文文档类型 CONFIG=配置名 COUNT=数量 BOSS=特征名 DEPTH=系统数值 ，用空格分开。缺乏证据的项目填 UNKNOWN，不猜。",
       probe=[("observe",{"app_name":"SolidWorks"})]*2+[("model_inspect",{"dimensions":True,"count":64})],check=check)
