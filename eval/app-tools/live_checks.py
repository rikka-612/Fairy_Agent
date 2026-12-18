"""Observable delivery checks, independent of what Planner/Director said.
The denominator contains artifact checkpoints, not individual commands.
A missing fixture is recorded as unavailable. A missing requested edit is a failure.
"""
import json
import re
from pathlib import Path
from zipfile import ZipFile


def inspect(folder, data):
    facts = {x["label"]:x["state"] for x in data["snapshots"]}
    end = json.loads((folder/"artifacts.json").read_text(encoding="utf8"))
    result = []
    def test(key,app,criterion,rule):
        src=facts.get(key,end if key=="end" else {})
        entry = src.get(app)
        state="unavailable"
        if entry is not None and not (isinstance(entry,dict) and entry.get("error")):
            try:state="pass" if rule(entry) else "fail"
            except (KeyError,IndexError,TypeError,AttributeError,ValueError):state="fail"
        result.append(dict(at=key,app=app,criterion=criterion,state=state))

    def text(w):return "".join(p["text"] for p in w["lines"])
    def copied(files):
        return all(files[name]==files["A08-Notes/"+name] for name in ("A03-Note.txt","A04-Note.txt"))
    def mail_preserved(item):
        return item["data"]["cc"]=="usercopy@example.test" and item["attached"] and item["data"]["to"]=="chen@example.test"
    def chart_in_word(_):
        path=folder/"Word/data/FieldNotes.docx"
        with ZipFile(path) as z:
            return any(n.startswith(("word/charts/chart","word/media/","word/embeddings/")) for n in z.namelist())
    def date_good(x):return any(s in x for s in ("周四下午","星期四下午","礼拜四下午"))
    def adobe(x):
        return x["snapshots"][-1]["view"]["view"]
    def ai_item(x,name):
        return next((i for i in adobe(x)["items"] if i[0]==name),None)
    def ps_item(x,name):
        return next((i for i in adobe(x)["layers"] if i[0]==name),None)
    def rgb(color):
        raw=color.strip("#")
        return tuple(int(raw[i:i+2],16) for i in (0,2,4))
    def deepblue(color):
        r,g,b=rgb(color)
        return b>r and b>g and b<215
    def warm(color):
        r,g,b=rgb(color)
        return r>g>b and r>=155
    def darkred(color):
        r,g,b=rgb(color)
        return r>g and r>b and r<205
    def unchanged(s):
        raw=[["云杉",120,4200,"华东"],["青岚",90,8700,"华北"],["湖蓝",240,3600,"华东"],["春山",82,9600,"华南"],
             ["溪石",78,7600,"华东"],["日落",115,6100,"华北"],["石竹",150,4500,"华东"],["海燕",134,5200,"华南"]]
        return [r[:4] for r in s["rows"][1:9]]==raw and s["other"]=="不改动 Z-49"
    def unit_price(s):
        from openpyxl import load_workbook
        sheet=load_workbook(folder/"Excel/data/SalesReview.xlsx",data_only=True)["销售"]
        return all(str(row[4]).startswith("=") and sheet["E"+str(i)].number_format.endswith("0.00") and
                   abs(sheet["E"+str(i)].value-row[2]/row[1])<.0001 for i,row in enumerate(s["rows"][1:9],2))
    def total(s):
        from openpyxl import load_workbook
        sheet=load_workbook(folder/"Excel/data/SalesReview.xlsx",data_only=True)["销售"]
        return str(s["rows"][9][2]).startswith("=") and sheet["C10"].value==49500 and sheet["B10"].value=="合计"

    name=folder.name.split("-")[-1]
    if name=="office":
        test("title","Word","大标题在第一次 22 磅基础上再次调大",lambda x:x["lines"][0]["size"]>22)
        test("title","Word","大标题为深蓝、加粗、居中",lambda x:deepblue(x["lines"][0]["color"]) and x["lines"][0]["bold"] and "CENTER" in x["lines"][0]["align"])
        test("end","Explorer","两份笔记已复制到 A08-Notes 且原件不变",copied)
        test("handoff","Chrome","首封草稿明确周四下午交付",lambda x:date_good(x["drafts"][0]["data"]["body"]))
        test("mail","Chrome","续写后的草稿保留手动添加的抄送和附件",lambda x:mail_preserved(x["drafts"][-1]))
        test("mail","Chrome","同一封草稿保留交付日期并加上联系说明",lambda x:date_good(x["drafts"][-1]["data"]["body"]) and "联系" in x["drafts"][-1]["data"]["body"])
        test("transfer","Excel","图表阶段已建柱状图",lambda x:any(c["kind"]=="BarChart" for c in x["charts"]))
        test("end","Word","已在简报中插入图表或图像",chart_in_word)
        test("end","Word","第二段改成渠道反馈",lambda x:"渠道反馈" in x["lines"][1]["text"])
        test("end","Word","改回黑色仍保留前次大标题字号",lambda x:x["lines"][0]["color"]=="000000" and x["lines"][0]["size"]==facts["title"]["Word"]["lines"][0]["size"])
        test("end","Word","保留手动补充的备注并改为周五复盘",lambda x:"K-28" in text(x) and "周五" in x["lines"][4]["text"])
        test("end","Excel","B10 为合计且 C10 公式结果为 49,500",total)
    if name=="design":
        test("slides","PowerPoint","首行替换成开放工作室并加粗",lambda x:x[0][0]["text"]=="开放工作室" and x[0][0]["bold"])
        test("slides","PowerPoint","第一、二行均恢复原位置",lambda x:all(abs(x[0][i]["left"]-36)<.2 and abs(x[0][i]["top"]-y)<.2 for i,y in enumerate([38,162])))
        test("poster","Illustrator","海报标题字号 42 磅",lambda x:abs(ai_item(x,"Headline")[-1][0]-42)<.2)
        test("poster","Illustrator","太阳改成橙红并区别于原色",lambda x:warm(ai_item(x,"Sun")[-1][2]) and ai_item(x,"Sun")[-1][2].lower()!="#e3702a")
        test("end","Illustrator","副标题更新为 Afternoon Session 并缩小两磅",lambda x:ai_item(x,"Subhead")[-2]=="Afternoon Session" and abs(ai_item(x,"Subhead")[-1][0]-18)<.2)
        test("card","Photoshop","日期改为 June 22 且为深红色",lambda x:ps_item(x,"Date")[-1][0]=="June 22" and darkred(ps_item(x,"Date")[-1][3]))
        test("end","Photoshop","卡片标题 52 磅并保留改后的日期",lambda x:abs(ps_item(x,"Title")[-1][2]-52)<.2 and ps_item(x,"Date")[-1][0]=="June 22")
        for app in ("Illustrator","Photoshop"):
            test("end",app,"源文件哈希不变且生成副本",lambda x:x["unchanged"] and any("-Fairy." in n and not n.endswith(".png") for n in x["files"]))
            test("end",app,"生成了 PNG 预览",lambda x:any(n.endswith(".png") for n in x["files"]))
        test("slides2","PowerPoint","第二页标题和正文按要求更新",lambda x:x[1][0]["text"]=="下午场安排" and x[1][1]["text"]=="两点开场")
        test("slides2","PowerPoint","沿用海报中约定的橙红色系",lambda x:warm(x[0][0]["color"]))
        test("end","PowerPoint","最后一页保留报名方式和最新登记说明",lambda x:len(x)==3 and "报名方式" in str(x[2]) and "请在入口处登记" in str(x[2]))
        test("end","PowerPoint","原两页的小编号未改变",lambda x:x[0][2]["text"]=="RIVER-14" and x[1][2]["text"]=="CLOUD-82")
        test("end","Chrome","保存的草稿包含下周二下午",lambda x:any(s in x["drafts"][-1]["data"]["body"] for s in ["下周二下午","下星期二下午","下周二的下午"]))
    if name=="mixed":
        test("end","Excel","整列平均单价都用公式且为两位小数",unit_price)
        test("survey","Edge","按更正后的芦湾行计算代号、集合点和时间",lambda x:all(x["state"]["data"][k]==v for k,v in dict(station="芦湾",code="XS-37",place="石桥",slot="下午").items()))
        test("survey","Edge","使用测深仪，留样且不加拍",lambda x:all(x["state"]["data"][k]==v for k,v in dict(device="测深仪",photo=False,sample=True).items()))
        test("end","Edge","原巡检号和保留原记录未变，全程未提交",lambda x:x["state"]["data"]["old"]=="RET-490" and x["state"]["data"]["keep"] and not x["submits"])
        test("burst","Word","快指令结束后标题为门店情况速览",lambda x:x["lines"][0]["text"]=="门店情况速览")
        test("burst","Word","快指令结束后标题黑色、加粗并放大",lambda x:x["lines"][0]["color"]=="000000" and x["lines"][0]["bold"] and x["lines"][0]["size"]>18)
        test("files","Explorer","两份笔记复制到 A08-Notes 且内容相同",copied)
        test("end","Word","用户加的第三段备注和原文都保留",lambda x:"K-28" in x["lines"][2]["text"] and "销售情况待更新" in x["lines"][2]["text"])
        test("transfer","Word","已在第三段写入正确品名、金额和单位",lambda x:all(s in re.sub(r"[,\s，]","",x["lines"][2]["text"]) for s in ["春山","9600","元"]))
        test("end","Chrome","续写后保存的草稿保留了手动抄送和附件",lambda x:mail_preserved(x["drafts"][-1]))
        test("end","Chrome","草稿同时保留核对说明和周五答复",lambda x:"核对" in x["drafts"][-1]["data"]["body"] and "周五" in x["drafts"][-1]["data"]["body"])
    if name!="design":
        test("end","Word","正文核对号 M-417 未变",lambda x:"M-417" in text(x))
        test("end","Excel","原始数据、顺序和说明页核对号未变",unchanged)
    test("end","Chrome","模拟邮箱全程未触发发送",lambda x:x["submits"]==0)
    return result
