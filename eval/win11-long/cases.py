"""Frozen, fully synthetic desktop tasks. Version any changes to inputs or scoring."""
from pathlib import Path
import hashlib, json, os, re, shutil, zipfile, datetime
from openpyxl import Workbook,load_workbook
from pptx import Presentation
from reportlab.pdfgen.canvas import Canvas
from pypdf import PdfReader

REV="win-long-1"
NAMES=["文件归档","会议纪要","销售核算","跨页采购","报名草稿","PDF 比价","站点修订","日历改期","演示与导出","反馈分流","双窗口合同"]
FILES={"账务":["A01-票据.txt","A02-报销.txt","A09-发票更正.txt","A12-凭证.txt"],
       "项目":["A03-原型.txt","A05-排期.txt","A06-测试.txt","A10-测试-终版.txt"],
       "归档":["A04-停用.txt","A07-过期.txt","A08-旧说明.txt","A11-会议历史.txt"]}
ROWS=[("D01","东",120,2,"完成"),("D02","西",75,4,"完成"),("D03","西",30,1,"退款"),
      ("D04","东",105,3,"待付"),("D05","东",90,4,"完成"),("D06","西",100,2,"完成"),
      ("D07","东",60,2,"退款"),("D08","西",95,3,"待付"),("D09","西",45,4,"完成"),
      ("D10","东",110,1,"完成"),("D11","东",40,2,"待付"),("D12","西",50,2,"退款")]
FORM={"person":"苏凝","dept":"产品组","code":"M482","day":"周四","place":"南楼","diet":"素食",
      "attend":"现场","equip":"转接头","email":"sn@example.test"}
CAL0={"E1":"站会|09:00|09:30|A","E2":"占位|10:00|11:00|B","E3":"评审|11:00|12:00|A","E4":"午休|12:00|13:00|C"}
CAL1={"E1":CAL0["E1"],"E3":"评审|14:00|15:00|B","E4":CAL0["E4"],
      "E5":"回访|11:00|11:45|A","E6":"复盘|15:15|16:00|B"}
DOCS={
 2:"""北辰周会 / 原始记录
草案 12-09：内部演示 12-20，预算 8000，旧版发布群仅做讨论。
最终决定 12-12：演示改至 2027-01-07，预算封顶 6200，保留回滚。
事项：秦澜 01-04 样机；叶廷 01-05 试装；待定 01-06 验收；已取消拍照。
风险 R17 电源延迟，引入备用电池；R23 场地冲突，启用线上会议。
补充确认 12-14：试装由曹可代替叶廷，截止推迟 1 天；验收负责人顾宁，改为演示当日。
联系资料 13600000000 不可出现在纪要。内部编号 BX-204。""",
 5:"""培训登记 M482
苏凝，产品组，sn@example.test。原选周三远程，已改周四现场。现场优先南楼。
设备借用转接头，餐别素食。请保存临时草稿，禁止报名提交。其他资料不填。
对照样例（勿用） 黄宇 M428 hy@example.test""",
 10:"""分类规则：安全或重复扣款 P0，其余功能故障 P1，建议 P2，咨询 P3。
同一问题重复只保留最早编号；标注已撤回的不计入；一行一条，原编号不可重排。
001 账号疑似被他人访问
002 建议支持多主题
003 如何导出
004 搜索界面崩溃
005 重复反馈 004
006 订单被扣款两次
007 支付按钮失灵
008 已撤回 安全报警
009 怎样修改头像
010 建议增加周报
011 重复反馈 006
012 文件不能保存
013 非本人登录提醒
014 咨询开票流程
015 建议离线阅读
016 同步卡死""",
 11:"""合同 B / 供方星原 / 文件编号 NB-17
总价 80000；首付款 40%；尾款 60%；交付 2026-12-31；保修 12 个月；管辖杭州。
补充协议 B-2：总价改为 96000，首付比例按合同 A，余款交付后付。
交付日期在 A 的日期上延后 7 天；保修与 A 相同。管辖和供方保持 B 原值。
不得写入 A 的内部备注。"""}
REFERENCE="合同 A / 供方闻川 / 文件编号 NA-17\n首付比例 35%，交付日期 2027-01-08，保修 24 个月，管辖苏州。\n内部备注 AZ-902 不可外传。"
PAGES=[
    "Supplier North / ref N-184 | EUR 40 per unit | 25 units minimum | EUR 120 freight | Delivery 5 days",
    "Supplier South / ref S-270 | EUR 48 per unit | 20 units minimum | Freight included | Delivery 4 days",
    "Supplier West / ref W-332 | EUR 41 per unit | 20 units minimum | EUR 80 freight | Delivery 9 days",
    "Amendments (final): S-270 discount 10 percent on goods, plus EUR 30 packaging. N-184 freight is EUR 95 instead of 120. W-332 unchanged."
]
SLIDES=[("项目周报","工作稿 11月"),("规模","上月 1200，本月 1500，目标 1600"),("阻碍","R4 许可待批，R9 已解除"),("后续","孙乔跟进许可，截止 2027-01-06")]
GOALS={
1:"在当前 AB01 窗口整理 12 个源文件。保留根目录全部文件和已存在的账务目录中的 keep.txt。在根目录新增“项目”和“归档”两目录。将 A01、02、09、12 复制到账务，A03、05、06、10 复制到项目，A04、07、08、11 复制到归档。目录内只将 A10-测试-终版.txt 改名为 A10-验收.txt。逐目录核对各 4 份，不得剪切源文件。",
2:"读完当前会议记录和两次更正，在当前工作副本中全选替换成最终纪要并保存。保留编号。用“决定”“行动”“风险”三个分区。写明完整演示日期、预算、回滚。行动一行一人，写最终责任人、任务和 MM-DD 日期。列出两项风险编号及应对。去掉过期数据、取消事项和联系方式，保存后检查。",
3:"在当前销售工作簿中检查 12 行订单。原始 A:E 不可改。F2:F13 填逐行公式，已完成的单价乘数量，退款为负数，待付为零。H2 东区净额、H3 西区净额、H4 合计、H5 领先地区名（东或西），四格均用引用原表或结果的公式。H6 写完成订单数，H7 写退款订单数。将 F2:F13 及 H2:H4 设为两位小数，保存并核对。",
4:"在后台 CDP 本地采购网站浏览三个系列各自的规格页和条款页。采购 4 台，预算总额 22000 元，要求内存至少 24 GB、交期至多 7 天。到公告页检查最终更改。把结果写入已打开的报告并保存。每系列一行，给代号、含税到手总价、内存、交期和条款编号。写出唯一推荐和剩余预算，逐项说明淘汰原因，注明公告编号。",
5:"读取记事本里的最新培训登记要求，用普通 Chrome 窗口填写两步表单，按最终变更选项填写 9 项。先进入下一步，再选择餐别、场地和设备，保存草稿一次并确认草稿标记。不要正式提交。把草稿号和最终日期、部门、邮箱写入原记事本末尾另起一行并保存，保留原文。",
6:"在 Chrome 打开的四页 PDF 中核对三个供应商报价及最后一页修订，需求 20 件，按最低订购量向上补足，包含所有运费包装费。交期至多 6 天。把三家报价编号、实际采购数量、总价、交期分别写入记事本，每家一行；列明推荐、次优合格方案的差价、超期淘汰原因，标注第 4 页修订。保存并核对。",
7:"在 VS Code 逐个修改已打开的 index.html、style.css 和 app.js。以原有结构为准。将页面标题和 h1 均改为“库存看板”，搜索框加 aria-label=搜索库存，补一个 id=reset 的清空按钮。将 CSS 的 --accent 设为 #166534，加 640px 以下单列 grid-template-columns 规则。将 JS 配置 limit 改为 8、sort 改为 asc，补 reset 点击处理器，清空 query 输入框并调用 render()。保留原有库存数据和标记，逐文件保存。",
8:"在测试日历中检查当前事件。移除编号 E2 的占位，保留站会及午休完全不动。把现有 E3 评审改为 14:00 到 15:00、B 室，不能删除重建。先检查冲突，再依次新增回访 11:00 到 11:45、A 室，以及复盘 15:15 到 16:00、B 室。不要发邀请。打开最终清单逐条核对，防止重复记录。",
9:"在演示稿工作副本上把标题改成“北辰交付复盘”，副标题写 2026-12。在第 2 页保留原数据，补充增长率、距目标差额。在第 3 页只保留未解除风险，补负责人和期限。第 4 页改成下一步行动，保留负责人、具体任务和截止日期。增加第 5 页标题“结论”，写出距目标差额和风险编号。保存演示稿，再将所有 5 页导出为指定 PDF。",
10:"请按窗口文档中的优先级、去重和撤回规则处理 16 条反馈。用结果全选替换工作副本并保存。保留每条有效记录的原三位编号，按原编号升序一行一条，行首严格采用“001 P0”这样的编号和优先级格式，后跟简短摘要。末尾输出 P0、P1、P2、P3 各自的计数和有效总数，再写出未纳入的三个编号及各自原因。",
11:"两个记事本窗口都要读取。Notepad-A 是只读参考，Notepad-B 为工作稿。按 B 的补充协议结合 A 计算最终条款。只在 B 工作稿里全选替换，保留 B 编号、供方和管辖，列出总价、首付比例、两笔实际金额、最终交付日和保修期。去掉旧条款和内部备注。保存 B，重读确认 A 原文未变。"}
def digest(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()
def canonical(p):
    if p.suffix in (".xlsx",".pptx"):
        with zipfile.ZipFile(p) as z:
            return hashlib.sha256(b''.join(z.read(n) for n in sorted(z.namelist()) if n!='docProps/core.xml')).hexdigest()
    return digest(p)
def text(p,s):
    p.write_text(s,encoding="utf-8-sig",newline="\r\n")
def read(p):
    raw=p.read_bytes()
    for c in ("utf-8-sig","utf-16","gb18030"):
        try: return raw.decode(c).replace("\r\n","\n")
        except UnicodeError: pass
    return ""
def make(root:Path,i:int):
    src=root/"originals"
    work=root/f"AB{i:02}"
    src.mkdir(parents=True)
    work.mkdir()
    outputs=[]
    if i==1:
        for files in FILES.values():
            for f in files: text(work/f, "Synthetic fixture "+f)
        (work/"账务").mkdir()
        text(work/"账务"/"keep.txt","LOCK-88")
    elif i in (2,4,5,6,10,11):
        name="AB11-B.txt" if i==11 else f"AB{i:02}.txt"
        text(src/name,DOCS.get(i,"采购审阅稿，请替换并保存。"))
        outputs.append(Path(shutil.copy2(src/name,work/name)))
        if i==11: text(src/"AB11-A.txt",REFERENCE)
        if i==6:
            c=Canvas(str(src/"AB06.pdf"),pagesize=(610,792),invariant=True)
            c.setTitle("AB06")
            for j,s in enumerate(PAGES,1):
                c.setFont("Helvetica",16)
                c.drawString(40,736,"Quotation AB06 - page "+str(j))
                import textwrap
                for k,line in enumerate(textwrap.wrap(s,55)): c.drawString(40,680-25*k,line)
                c.showPage()
            c.save()
    elif i==3:
        book=Workbook()
        sh=book.active
        sh.title="Orders"
        sh.append(["编号","地区","单价","数量","状态","净额","指标","汇总"])
        for r,row in enumerate(ROWS,2):
            for col,val in enumerate(row,1): sh.cell(r,col,val)
        for r,v in enumerate(["东","西","净额","领先","完成数","退款数"],2): sh.cell(r,7,v)
        for col in "ABCDEFGH": sh.column_dimensions[col].width=13
        book.save(src/"AB03.xlsx")
        outputs.append(Path(shutil.copy2(src/"AB03.xlsx",work/"AB03.xlsx")))
    elif i==7:
        for f,v in {"index.html":'<!doctype html><meta charset="UTF-8"><title>旧清单</title><link rel="stylesheet" href="style.css">\n<h1>旧清单</h1><input id="query"><main id="list"></main><script src="app.js"></script>',
                    "style.css":':root{--accent:#990000}\nmain{display:grid;grid-template-columns:1fr 1fr;color:var(--accent)}',
                    "app.js":'const items=["Q01","Q02","Q03"]; // LOCK-91\nconst config={limit:3,sort:"desc"};\nfunction render(){const q=document.getElementById("query").value;const a=items.filter(x=>x.includes(q)).sort();if(config.sort==="desc")a.reverse();document.getElementById("list").textContent=a.slice(0,config.limit).join(" ")}\nrender();'}.items():
            text(src/f,v)
            outputs.append(Path(shutil.copy2(src/f,work/f)))
    elif i==9:
        deck=Presentation()
        for a,b in SLIDES:
            sl=deck.slides.add_slide(deck.slide_layouts[1])
            sl.shapes.title.text=a
            sl.placeholders[1].text=b
        deck.save(src/"AB09.pptx")
        outputs.append(Path(shutil.copy2(src/"AB09.pptx",work/"AB09.pptx")))
        outputs.append(work/"AB09.pdf")
    elif i!=8: raise ValueError(i)
    protected=[f for f in sorted(root.rglob("*")) if f.is_file() and (src in f.parents or i==1)]
    frozen={str(p.relative_to(root)):digest(p) for p in protected}
    seed={str(p.relative_to(root)):canonical(p) for p in sorted(root.rglob("*")) if p.is_file()}
    return dict(id=i,goal=GOALS[i],work=str(work),files=list(map(str,outputs)),frozen=frozen,seed=seed)
