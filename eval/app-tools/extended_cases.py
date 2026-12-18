"""Additional workflows after the first application comparison."""
from docx import Document
from pptx import Presentation
import time,re
import data_office
def publication(w):
    test=data_office.slides(w)
    path=next(w.work.glob("*.pptx"))
    test["goal"]+=" 另将前两页标题都设为 26 磅、加粗、居中、颜色 #185478，第一页正文改为 18 磅斜体。排版和文字都改完再导出。"
    header=dict(size=26,bold=True,align="center",color="#185478")
    test["probe"][1][1]["format"]={"1.1":header,"2.1":header,"1.2":{"size":18,"italic":True}}
    old=test["check"]
    def check(m):
        result=old(m)
        d=Presentation(path)
        def props(i,j):
            p=d.slides[i].shapes[j].text_frame.paragraphs[0]
            f=p.runs[0].font if p.runs else p.font
            def first(n):
                v=getattr(f,n)
                return v if v is not None else getattr(p.font,n)
            size=first("size")
            try:rgb=str((f.color if f.color.type is not None else p.font.color).rgb)
            except Exception:rgb=""
            # Plain text boxes inherit size from their slide master's
            # otherStyle and then the presentation's default paragraph level.
            effective=size.pt if size else None
            if effective is None:
                master=d.slides[i].slide_layout.slide_master
                level="a:lvl"+str(p.level+1)+"pPr/a:defRPr/@sz"
                values=(d.slides[i].shapes[j]._element.xpath("./p:txBody/a:lstStyle/"+level)
                    or master._element.xpath("./p:txStyles/p:otherStyle/"+level)
                    or d._element.xpath("./p:defaultTextStyle/"+level))
                if values:effective=int(values[0])/100
            return (effective,first("bold"),first("italic"),rgb,str(p.alignment))
        titles=[props(i,0) for i in range(2)]
        body=props(0,1)
        result.update(title_style=all(x[0]==26 and x[1] for x in titles),
            title_color=all(x[3]=="185478" for x in titles),
            title_align=all("CENTER" in x[4] for x in titles),body_style=body[0]==18 and body[2] is True)
        return result
    test["check"]=check
    return test

def typeset(w):
    p=w.work/"ReferenceSheet.docx";d=Document()
    for row in ["风速换算","测量参数","传感器先归零。","平均风速","需替换","不改变校验码 F-09。"]:d.add_paragraph(row)
    d.save(p);w.open("Word",p,p.stem,"/n","/q")
    sub={"size":14,"bold":True,"align":"left"}
    args=dict(styles={"1":"heading1","2":"heading2","4":"heading2"},
        format={"1":{"bold":True,"size":22,"align":"center","color":"#164F72"},"2":sub,"4":sub,"3":{"italic":True,"size":11}},
        equations={"5":"v=(s_2-s_1)/(t_2-t_1)"},comments={"3":"两次测量保持同一高度"},save=True)
    def check(_):
        doc=Document(p);ps=doc.paragraphs
        if len(ps)<6:return {k:False for k in ("title","headings","weight","size","align","color","sub","italic","comment","editable","keep")}
        from docx.oxml.ns import qn
        def effective(i,r,name):
            prop=getattr(r.font,name)
            style=ps[i].style
            while prop is None and style is not None:
                prop=getattr(style.font,name);style=style.base_style
            if name=="size" and prop is None:
                default=doc.styles.element.find(qn("w:docDefaults")+"/"+qn("w:rPrDefault")+"/"+qn("w:rPr")+"/"+qn("w:sz"))
                return int(default.get(qn("w:val")))/2 if default is not None else None
            return prop.pt if name=="size" and prop else prop
        def all_text(i,prop,value):
            runs=[r for r in ps[i].runs if r.text]
            return bool(runs) and all(effective(i,r,prop)==value for r in runs)
        def size(i,n):return all_text(i,"size",n)
        def left(i):
            v=ps[i].alignment;style=ps[i].style
            while v is None and style is not None:
                v=style.paragraph_format.alignment;style=style.base_style
            return v is None or "LEFT" in str(v)
        from complex_office import native,symbol,M
        eq=native(ps[4]._p,"f")
        return dict(title=ps[0].text=="风速换算" and ps[0].style.name.lower() in ("heading 1","标题 1"),
           headings=all(ps[i].style.name.lower() in ("heading 2","标题 2") for i in [1,3]),
           weight=all(all_text(i,"bold",True) for i in [0,1,3]),
           size=size(0,22),align="CENTER" in str(ps[0].alignment),color=all(str(r.font.color.rgb)=="164F72" for r in ps[0].runs),
           sub=all(size(i,14) and left(i) for i in (1,3)),
           italic=size(2,11) and all_text(2,"italic",True),
           comment="commentRangeStart" in ps[2]._p.xml and [c.text for c in doc.comments]==["两次测量保持同一高度"],
           editable=eq is not None and symbol(ps[4]._p)=="v=s2-s1t2-t1" and len(eq.findall(".//"+M+"sSub"))==4,
           keep=[ps[i].text for i in [1,2,3,5]]==["测量参数","传感器先归零。","平均风速","不改变校验码 F-09。"] and len(ps)==6)
    return dict(goal="编排 Word 风速换算说明。首段设置内置标题 1，22 磅、加粗、居中、文字色 #164F72。测量参数与平均风速设内置标题 2，14 磅加粗左对齐。第三段改为 11 磅斜体，并在这段批注“两次测量保持同一高度”。将需替换一段改成可编辑的专业公式，v 等于上下分式，分子为 s 下标 2 减 s 下标 1，分母为 t 下标 2 减 t 下标 1。保持其它文字和校验码不变，保存核对。",
       probe=[("observe",{"app_name":"Word"}),("word_update",args)],check=check)

def code(w):
    files={"index.html":'<div id="notice">10 units</div>\n<em>10 units</em>',
           "rule.js":"const capacity = 10;\nconst legacy = 10;\nfunction accept(n) { return n < capacity; }",
           "guide.md":"# Handling\nAccept below 10.\nOld run: 10 units."}
    paths=[w.work/k for k in files]
    for f,text in zip(paths,files.values()):f.write_text(text,encoding="utf8")
    w.launch("Code","--user-data-dir="+str(w.root/"profile"),"--disable-extensions","--new-window","--skip-welcome","--skip-release-notes",*paths,tag="index.html")
    w.attach("Code",*paths)
    patches={"index.html":[dict(before="10 units</div>",after="25 units</div>")],
         "rule.js":[dict(before="capacity = 10",after="capacity = 25"),dict(before="n < capacity",after="n <= capacity")],
         "guide.md":[dict(before="Accept below 10.",after="Accept up to 25.")]}
    def check(_):
        a,b,c=[f.read_text(encoding="utf8") for f in paths]
        return dict(html='<div id="notice">25 units</div>' in a,archive='<em>10 units</em>' in a,
            capacity="const capacity = 25;" in b,logic="return n <= capacity;" in b,
            legacy="const legacy = 10;" in b,guide="Accept up to 25." in c,
            unchanged="Old run: 10 units." in c and "# Handling" in c,
            count=len(list(w.work.iterdir()))==3 and [len(s.splitlines()) for s in [a,b,c]]==[2,3,3])
    return dict(goal="在 Code 三个标签里统一修改收货上限。规则改成 capacity 为 25，accept 应包含等于上限，继续引用 capacity，legacy 不变。index.html 只把 notice 文本改成 25 units，em 保留。guide.md 第二行改成 Accept up to 25.，原历史记录和标题保留。允许临时使用前台。只修改这些位置，保存所有改动并核验。",
       probe=[("observe",{"app_name":"Code"}),("editor_patch",dict(patches=patches,save=True,allow_foreground=True))],check=check)
