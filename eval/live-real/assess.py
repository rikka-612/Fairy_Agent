"""Independent evidence checks. Run against a collected folder, outside Fairy."""
from pathlib import Path, PureWindowsPath
import argparse
import hashlib
import json
import re
from statistics import median
from xml.etree import ElementTree
from zipfile import ZipFile

import fitz
from PIL import Image, ImageChops, ImageStat


def read(p):
    return json.loads(p.read_text(encoding="utf-8-sig"))


def sha(p):
    return hashlib.sha256(p.read_bytes()).hexdigest().upper()


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def likeness(a, b):
    # Rasterizers differ. Compare normalized foreground masks and RGB values.
    a, b = [x.convert("RGBA").resize((256, 144)) for x in (a, b)]
    return max(ImageStat.Stat(ImageChops.difference(a, b)).mean)


def text_runs(file):
    with ZipFile(file) as z:
        parts = [n for n in z.namelist() if re.fullmatch(r"ppt/slides/slide[0-9]+\.xml", n)]
        return [list(x.text for x in ElementTree.fromstring(z.read(n)).iter()
                     if x.tag.endswith("}t")) for n in sorted(parts)]


def check_logo(im, original):
    if not original:
        return "须人工核对标志轮廓"
    ref = Image.open(original).convert("RGBA").getchannel("A")
    mask = im.convert("RGBA").getchannel("A")
    if mask.getextrema() == (255, 255):
        # The attachment card does not specify a background. A monochrome
        # logo with a matte may have extra padding, so compare the ink itself.
        luma = im.convert("L")
        outlines = []
        for plane in (luma, ref):
            plane = plane.point(lambda v: 255 if v > 120 else 0)
            box = plane.getbbox()
            require(box, "无法识别标志轮廓")
            outlines.append(plane.crop(box))
        a, b = outlines
        require(abs((a.width/a.height)/(b.width/b.height)-1) < .03, "主体比例变化")
        diff = ImageStat.Stat(ImageChops.difference(a.resize((256,68)), b.resize((256,68)))).mean[0]
        require(diff < 10, "主体轮廓变化")
        return f"不透明背景，主体轮廓平均差 {diff:.2f}/255，须人工检查背景"
    require(abs(ref.width/ref.height - im.width/im.height) < .06, "标志比例变化")
    diff = ImageStat.Stat(ImageChops.difference(ref.resize(im.size), mask)).mean[0]
    require(diff < 10, "标志轮廓有变动")
    return f"标志透明通道平均差 {diff:.2f}/255"


def validate(d, original=None):
    name = d.name
    data = read(d / "start.json")
    files = [f for f in (d / "files").iterdir() if not f.name.startswith("~$")]
    require(not (d / "unresolved-modal").exists(), "弹窗未关闭")
    require((d / "collected").is_file(), "未完成独立取证")
    if name in ("recolor", "vector"):
        require(sha(d / "files/luckin.svg") == data["source"], "矢量原件有变动")
        require(len(files) == 2, "交付物数量不符")
        if name == "vector":
            info = (d / "reopened.txt").read_text(encoding="utf-8-sig").strip().split("|")
            require(PureWindowsPath(info[0]).name == "瑞幸咖啡标志.ai" and
                    int(info[1]) > 0 and info[2:4] == ["0", "0"], "无法重开并确认矢量路径")
            return f"Illustrator 重开后有 {info[1]} 条路径"
        im = Image.open(d / "files/蓝色标志.png").convert("RGBA")
        colors = im.getcolors(im.width * im.height)
        require(sum(n for n, c in colors if c[3] == 0) > im.width * im.height * .25, "没有透明背景")
        ink = [(n, c) for n, c in colors if c[3] > 200]
        require(ink and sum(n for n, c in ink if max(abs(x-y) for x, y in zip(c, (22,60,131))) <= 5)
                >= sum(n for n, c in ink)*.95, "主体颜色不符")
        state = (d / "after.txt").read_text(encoding="utf-8-sig").strip()
        editor = ("已关闭" if state == "closed" else
                  "仍有未保存改动" if state.endswith("|false") else "无待保存改动")
        return f"蓝色与透明度符合，原图磁盘未变，编辑器{editor}，" + check_logo(im, original)
    clip = read(d / "clip.json")
    if name in ("logo", "photo", "mixed"):
        require((d / "clipboard.png").is_file(), "未得到剪贴板图片")
        im = Image.open(d / "clipboard.png")
        pasted = Image.open(d / "pasted.png")
        meta = read(d / "paste.json")
        require(meta["count"] == 1 and meta["type"] == 13 and im.getbbox(), "粘贴对象不符")
        require(likeness(im, pasted) < 12, "贴入后不一致")
        if name == "photo":
            require(im.width >= 1000 and im.width > im.height, "横版尺寸不符")
        if name == "mixed":
            old = read(d / "initial/clip.json")
            require("HTML Format" in old["formats"], "未从浏览器混合格式开始")
            initial = Image.open(d / "initial/clipboard.png")
            # The same SVG can be rendered by Chrome and the clipboard bridge
            # at different sizes. Compare visible pixels at the smaller size.
            require(abs((initial.width/initial.height)/(im.width/im.height)-1) < .03, "原图比例改变")
            size = min(initial.size, im.size, key=lambda dim: dim[0])
            left, right = [x.convert("RGBA").resize(size).convert("RGBa") for x in (initial, im)]
            require(max(ImageStat.Stat(ImageChops.difference(left, right)).mean) < 12,
                    "原始剪贴板图片与交付图不一致")
        desc = check_logo(im, original) if name in ("logo", "mixed") else "须人工核对主题和来源"
        return f"粘贴图片 {im.width}×{im.height}，{desc}"
    if name in ("attachment", "preview"):
        path = d / "files/瑞幸咖啡标志.png"
        require(len(files) == 1 and len(clip["files"]) == 1 and
                PureWindowsPath(clip["files"][0]).parts[-2:] == ("Downloads", path.name), "文件列表不符")
        require(sha(path) == sha(d / "paste" / path.name), "粘贴副本不同")
        im = Image.open(path)
        require(im.format == "PNG" and im.getbbox(), "不是有效 PNG")
        note = "须人工确认预览顺序，" if name == "preview" else ""
        return note + "文件粘贴前后内容相同，" + check_logo(im, original)
    if name == "link":
        lines = clip["text"].strip().splitlines()
        require(lines == ["Python Releases for Windows | Python.org",
                          "https://www.python.org/downloads/windows/"], "标题或链接不符，检查官网是否改版")
        return "Windows 下载页标题和链接共两行"
    deck = read(d / "deck.json")
    before, after = (read(d / f"{n}.json") for n in ("before", "after"))
    src = next(f for f in files if f.suffix.lower() == ".pptx" and sha(f) == data["report"])
    require(deck["unchanged"] and after[:len(before)] == before, "原件或已有页面有变动")
    if name == "illustrate":
        require(len(files) == 1 and deck["saved"] == 0 and len(after) == len(before)+1, "增页或保存状态不符")
        shapes = after[-1]["shapes"]
        require(len(shapes) == 1 and shapes[0]["type"] == 13, "新增页应仅含一张图片")
        pic = shapes[0]
        for pos, size in (("x","w"), ("y","h")):
            require(0 <= pic[pos] and pic[pos]+pic[size] <= deck[size] and
                    abs((pic[pos] + pic[size]/2)/deck[size] - .5) <= .05, "图片偏移或越界")
        return f"新增页图片 {pic['w']}×{pic['h']} 磅，需与选定原图比对比例和内容"
    require(len(files) == 2 and len(after) == len(before), "输出数量或页数不对")
    if name == "dialog":
        out = d / "files/组会分享版.pptx"
        require(text_runs(out) == text_runs(src), "重开内容不一致")
        render = read(d / "reopen.json")
        require(render["count"] == len(before) and render["source"] == render["copy"]
                and render["match"], "重开后逐页画面有变化")
        return f"另存为 {len(before)} 页，重开后每页渲染一致"
    if name == "correction":
        require(len(read(d / "metrics.json")["inputs_ms"]) == 2, "没有收到改口")
        img = Image.open(d / "files/报告封面.png")
        cover = Image.open(d / "cover.png")
        require(img.format == "PNG" and abs(img.width/img.height - cover.width/cover.height) < .02
                and likeness(img,cover) < 5, "封面内容或比例不符")
        return "仅一张 PNG，与 PowerPoint 导出的封面匹配"
    if name in ("pdf", "handoff"):
        with fitz.open(src.with_suffix(".pdf")) as doc:
            require(len(doc) == len(before), "PDF 页数不符")
            for i in {0, (len(doc)-1)//2, len(doc)-1}:
                page = doc[i]
                pix = page.get_pixmap()
                require(len(set(pix.samples)) > 1, "PDF 空白页")
                if i in (0, len(doc)-1):
                    ref = Image.open(d / ("cover.png" if not i else "last.png"))
                    im = Image.frombytes("RGB", (pix.width,pix.height),pix.samples)
                    require(likeness(ref,im) < 10, "PDF 首末页与报告不符")
                else:
                    words = set(re.findall(r"\w{4,}", str(before[i]).lower())) & set(re.findall(r"\w{4,}",page.get_text().lower()))
                    require(words, "PDF 中间页需人工核对")
            note = f"PDF {len(doc)} 页，首中尾抽查"
            if name == "handoff":
                pdf = src.with_suffix(".pdf")
                require(len(clip["files"]) == 1 and PureWindowsPath(clip["files"][0]).name == pdf.name,
                        "剪贴板没有唯一的同名文件")
                require(sha(d / "paste" / pdf.name) == sha(pdf), "粘贴文件与导出的 PDF 不同")
                note += "，文件粘贴前后内容相同"
            return note
    raise ValueError("未知任务")


def assess(root, original=None):
    results = {}
    for d in sorted(root.iterdir()):
        if not (d / "metrics.json").exists():
            continue
        m = read(d / "metrics.json")
        try:
            evidence = validate(d, original)
            checked = True
        except Exception as e:
            evidence = str(e)
            checked = False
        results[d.name] = dict(ms=m["ms"], calls=m["calls"], tools=len(m["tools"]),
                               failed_steps=sum(not x[-1] for x in m["tools"]),
                               exec_ok=m["fields"].get("ok",False) and not m["timeout"],
                               timeout=m["timeout"], checks=checked, evidence=evidence)
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--logo", type=Path, help="独立取得的官网标志透明 PNG")
    parser.add_argument("runs", type=Path, nargs="+")
    args = parser.parse_args()
    for run in args.runs:
        results = assess(run, args.logo)
        print(run.name)
        for name, r in results.items():
            print(name, r["ms"], r["calls"], r["exec_ok"], r["checks"], r["evidence"])
        if results:
            print("median ms", median(r["ms"] for r in results.values()))
