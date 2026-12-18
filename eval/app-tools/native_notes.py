"""Native Windows Notepad journeys. Read disk independently of the model's finish."""
from functools import partial

NOTES = [
    ("替换正文中的项目状态为已上线，别改历史行。","状态：待验收\n历史：待验收","状态：已上线\n历史：待验收"),
    ("按出现顺序去掉完全相同的重复行，大小写敏感。","Fox\nfox\nFox\nGale\nfox","Fox\nfox\nGale"),
    ("按右侧数值从小到大排序，数值相同的行保持原顺序。","K=10\nJ=2\nM=2\nB=5","J=2\nM=2\nB=5\nK=10"),
    ("补全总工时，只替换问号，单位为小时。","周一 2.5\n周二 3\n周三 1.5\n合计 ?","周一 2.5\n周二 3\n周三 1.5\n合计 7"),
    ("把每一行前的序号和紧跟的点去掉，其余原样。","1.a.b\n2.c.d\n3.e.f","a.b\nc.d\ne.f"),
    ("将 Markdown 清单中已合并项勾选，只改它的空格为小写 x。","- [ ] 已合并\n- [ ] 待发布","- [x] 已合并\n- [ ] 待发布"),
    ("把两个日期改成 YYYY-MM-DD 格式，其他内容不动。","开始 2027/2/5\n结束 2027/2/19","开始 2027-02-05\n结束 2027-02-19"),
    ("在两个段落之间插入一个空行，并把最后的英文句号改为中文句号。","准备就绪。\n待复核.","准备就绪。\n\n待复核。"),
    ("追加一行精确文本 END-42，只加一次，原文不要动。","BEGIN-42\nitem=42","BEGIN-42\nitem=42\nEND-42"),
    ("删除所有以井号开头的注释行，保留行内井号。","#start\ncolor=#ff9911\n#end\nwidth=16","color=#ff9911\nwidth=16"),
    ("将每行第一个等号替换成英文冒号加一个空格。","k=a=b\nm=c=d","k: a=b\nm: c=d"),
    ("遮盖两个电话中间四位为四个星号，保持原顺序和姓名。","甲 13800001234\n乙 13900005678","甲 138****1234\n乙 139****5678"),
]

def note(n,w):
    instruction,original,expected=NOTES[n]
    title=f"AB-note-{n+1:02}"
    p=w.work/(title+".txt")
    p.write_text(original,encoding="utf-8-sig",newline="\r\n")
    w.launch("Notepad",p,tag=title)
    w.attach("Notepad",p)
    def check(_):
        text=p.read_text(encoding="utf-8-sig")
        return dict(content=text.rstrip("\n")==expected,files=list(w.work.iterdir())==[p],
                    lines=text.splitlines()==expected.splitlines())
    return dict(goal=f"在已打开的记事本 {p.name} 中，{instruction}保存到当前原文件并复核，不另存，不关闭。允许使用前台快捷键。",check=check)

for n in range(len(NOTES)):
    globals()[f"note{n+1:02}"]=partial(note,n)
