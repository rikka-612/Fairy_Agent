//! Closed set of Windows capability providers. Discovery, background reads,
//! parameter schemas and dispatch share the same descriptor. The model may
//! choose a displayed operation, never a module, path, handle or COM member.
use super::*;

pub(super) struct Adapter {
    pub kind: Kind,
    pub tool: &'static str,
    apps: &'static [&'static str],
    classes: &'static [&'static str],
    extensions: &'static [&'static str],
    pub help: &'static str,
    pub read: fn(&mut Scope) -> Res<String>,
    pub run: fn(&Scope, &Value, &AtomicBool) -> Res<String>,
    pub read_only: bool,
}
const APPS: &[Adapter] = &[
    Adapter {
        kind: Kind::Illustrator,
        tool: "illustrator_update",
        apps: &["illustrator", "adobe illustrator"],
        classes: &["illustrator"],
        extensions: &["ai"],
        help: "仅在已保存文档副本上操作，生成同目录 -Fairy.ai，不覆盖。全部步骤合批。name 指唯一对象名，图层用 layer。板号从 1 起，默认首板，x y 是画板左上角向右下的点数，w h 为宽高，新增画板相对第一板。颜色 #RRGGBB 或 none，gradient 两种颜色。path 的 points 为 [x,y] 或 [x,y,左柄x,左柄y,右柄x,右柄y]。align 按首个对象对齐，edge 用 left/right/top/bottom/centerX/centerY。clip 首项为闭合蒙版。字号 pt，字体 PostScript 名，z 用 front/back，缩放与不透明度用百分数。PNG 可选。",
        read: adobe::view,
        run: adobe::apply,
        read_only: false,
    },
    Adapter {
        kind: Kind::Photoshop,
        tool: "photoshop_update",
        apps: &["photoshop", "adobe photoshop"],
        classes: &["Photoshop"],
        extensions: &["psd", "psb"],
        help: "全部步骤在已保存文档副本合批，生成同目录 -Fairy 副本，保留源文件，PNG 可选。name 唯一层名，layer 指父组。坐标和 w h 用像素，文字位置为基线，size 用点，颜色 #RRGGBB，font 用 PostScript 名。opacity 和 scale 为百分数，blend 用 normal/multiply/screen/overlay。canvas 居中修改画布，resize 重采样。",
        read: adobe::view,
        run: adobe::apply,
        read_only: false,
    },
    Adapter {
        kind: Kind::Model,
        tool: "model_inspect",
        apps: &["sldworks", "solidworks"],
        classes: &["SWFrame", "Afx:"],
        extensions: &["sldprt", "sldasm", "slddrw"],
        help: "读取 SolidWorks 活动模型的顶层特征、组件或工程图元数据，按需读取显示尺寸。from 从 1 开始，count 不超过 64。",
        read: cad::model_view,
        run: cad::model,
        read_only: true,
    },
    Adapter {
        kind: Kind::Drawing,
        tool: "drawing_inspect",
        apps: &["edrawings", "emodelviewer"],
        classes: &[
            "Afx:",
            "WindowsForms10.",
            "HwndWrapper[",
            "eDrawings",
            "Qt5QWindowIcon",
        ],
        extensions: &["stl"],
        help: "读取 eDrawings 已打开的二进制 STL 文件，给出 XYZ 包围盒、面片数和表面积。",
        read: cad::drawing_view,
        run: cad::drawing,
        read_only: true,
    },
    Adapter {
        kind: Kind::Pdf,
        tool: "pdf_pages",
        apps: &["chrome", "msedge", "edge"],
        classes: &["Chrome_WidgetWin_1"],
        extensions: &["pdf"],
        help: "读取本地 PDF 的页码、原文、表格列和批注。跨页问题请一次传全部相关页，便于交叉核对。pages 传 1 到 12 个从 1 起的页号，省略时只看前 12 页。query 可按关键词过滤这些页。terms 传 1 至 8 个关键词可搜索全文及批注，返回任一命中的行和邻文，省略 pages 时扫描整份 PDF，truncated 时缩小范围再查。",
        read: pdf::view,
        run: pdf::apply,
        read_only: true,
    },
    Adapter {
        kind: Kind::Folder,
        tool: "folder_copy",
        apps: &[
            "explorer",
            "文件资源管理器",
            "资源管理器",
            "windows 文件资源管理器",
            "file explorer",
            "windows explorer",
        ],
        classes: &["CabinetWClass", "ExploreWClass"],
        extensions: &[],
        help: "每个键是子目录，值是复制源文件名列表，改名副本用一对新旧名称 [旧名,新名]。自动建目录，保留原文件，拒绝覆盖并核对副本。若要求重命名原件，另用 folder_organize，操作间重新观察。",
        read: folder::view,
        run: folder::apply,
        read_only: false,
    },
    Adapter {
        kind: Kind::Sheet,
        tool: "sheet_update",
        apps: &["excel", "microsoft excel"],
        classes: &["XLMAIN"],
        extensions: &["xlsx"],
        help: "只向空白格写入。formulas 可用本簿可见表 名称!$B$2。highlight 给新写入区域加阈值底色。pivot 创建原生分组透视表，row、value 传首行标题，目标至少留两列，不能同时指定 filter 或 chart。values 按单格传入普通值，formulas 按单格或单列区间传首行表内公式，decimals 仅格式化本次目标。filter 按区域内列序号精确筛选，chart 通过数据区域和锚点新建图表。保存后核对。",
        read: sheet::view,
        run: sheet::apply,
        read_only: false,
    },
    Adapter {
        kind: Kind::Deck,
        tool: "slides_update",
        apps: &["powerpnt", "powerpoint", "microsoft powerpoint"],
        classes: &["PPTFrameClass"],
        extensions: &["pptx"],
        help: "format 以页号.图形号为键设置 size 字号、bold、italic、align 和 color（#RRGGBB）。details 按现有页码传 notes 讲者备注、advance_seconds 定时换页、table 可编辑表格（rows 二维文字，left/top/width/height 磅），不覆盖已有备注。按页号.图形号修改文字或 layout 位置和大小（磅），可追加新页及导出新 PDF。",
        read: slides::view,
        run: slides::apply,
        read_only: false,
    },
    Adapter {
        kind: Kind::Document,
        tool: "document_replace",
        apps: &["notepad", "记事本"],
        classes: &["Notepad"],
        extensions: &["txt"],
        help: "text 传修改后完整全文，save 为 true。执行器会在当前编辑器替换、保存并重新比对。",
        read: document::view,
        run: document::apply,
        read_only: false,
    },
    Adapter {
        kind: Kind::Word,
        tool: "word_update",
        apps: &["winword", "word", "microsoft word"],
        classes: &["OpusApp"],
        extensions: &["docx"],
        help: "始终传 save=true。用户要修订时，将 track_changes=true 与全部正文和批注改动合并为一次请求，先打开修订再改正文，不能单独切换。format 按段号设置 size 字号、bold、italic、align 和 color（#RRGGBB）。paragraphs 以段落编号为键替换普通段落或从末段下一号连续追加，styles 设置内置标题或正文样式，cells 按 表.行.列 修改，comments 添加批注，equations 按段号用 UnicodeMath 创建或替换可编辑的 Word 公式，分式 (a+b)/(c+d)，上下标 x_1^2，根号 √(a+b)。inline_math 的段号映射到 {find:原文唯一标记,formula:公式}，保留两侧正文。footnotes 按普通段号映射到段末脚注，不和其他改动重叠。仅本地已保存文档。",
        read: word::view,
        run: word::apply,
        read_only: false,
    },
];
impl Adapter {
    pub fn accepts(&self, p: &Path) -> bool {
        if self.extensions.is_empty() {
            return p.is_dir();
        }
        p.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|x| self.extensions.iter().any(|e| e.eq_ignore_ascii_case(x)))
    }
    pub fn window(&self, c: &str) -> bool {
        self.classes.iter().any(|k| {
            k.eq_ignore_ascii_case(c)
                || (matches!(*k, "Afx:" | "WindowsForms10." | "HwndWrapper[") && c.starts_with(k))
        })
    }
}
pub(super) fn find(app: &str, p: &Path, alias: bool) -> Option<Kind> {
    let lower = app.trim().to_lowercase();
    let name = lower.strip_suffix(".exe").unwrap_or(&lower);
    // Product labels can include a release suffix. Only normalize a numeric
    // year or version, never a partial process name or an arbitrary suffix.
    let name = [
        "adobe illustrator",
        "illustrator",
        "adobe photoshop",
        "photoshop",
    ]
    .iter()
    .copied()
    .find(|base| {
        name.strip_prefix(*base)
            .and_then(|v| v.strip_prefix(' '))
            .is_some_and(|v| {
                let version = v.strip_prefix("cc ").unwrap_or(v);
                (1..=4).contains(&version.split('.').count())
                    && version.split('.').all(|p| {
                        !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit())
                    })
            })
    })
    .unwrap_or(name);
    let mut items = APPS.iter().filter(|a| {
        a.accepts(p)
            && (a.apps.contains(&name)
                || (alias && a.kind == Kind::Document && name.starts_with("notepad-")))
    });
    let k = items.next()?.kind;
    items.next().is_none().then_some(k)
}
pub(super) fn foreground_kind(exe: &str, class: &str) -> Option<Kind> {
    let name = exe.to_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    let mut matches = APPS
        .iter()
        .filter(|a| a.apps.contains(&stem) && a.window(class));
    let kind = matches.next()?.kind;
    matches.next().is_none().then_some(kind)
}
pub(super) fn reserved(name: &str) -> bool {
    name == "folder_organize" || APPS.iter().any(|a| a.tool == name)
}
impl Kind {
    pub(super) fn adapter(self) -> &'static Adapter {
        APPS.iter()
            .find(|a| a.kind == self)
            .expect("unregistered Windows operation")
    }
    pub(super) fn tool(self) -> &'static str {
        self.adapter().tool
    }
    pub(super) fn params(self) -> Value {
        match self {
            Kind::Illustrator | Kind::Photoshop => adobe::params(self == Kind::Illustrator),
            Kind::Pdf => {
                json!({"type":"object","properties":{"pages":{"type":"array","minItems":1,"maxItems":12,"uniqueItems":true,"items":{"type":"integer","minimum":1,"maximum":256}},"query":{"type":"string"},"terms":{"type":"array","maxItems":8,"minItems":1,"items":{"type":"string"}}},"additionalProperties":false})
            }
            Kind::Drawing => json!({"type":"object","properties":{},"additionalProperties":false}),
            Kind::Model => {
                json!({"type":"object","properties":{"dimensions":{"type":"boolean"},"from":{"type":"integer","minimum":1,"maximum":256},"count":{"type":"integer","minimum":1,"maximum":64}},"additionalProperties":false})
            }
            Kind::Word => word::params(),
            Kind::Sheet => {
                json!({"type":"object","properties":{"highlight":{"type":"object","properties":{"range":{"type":"string"},"op":{"type":"string","enum":["<",">","=","<>",">=","<="]},"threshold":{"type":"number"},"color":{"type":"string"}},"required":["range","op","threshold","color"],"additionalProperties":false},"pivot":{"type":"object","properties":{"range":{"type":"string"},"anchor":{"type":"string"},"row":{"type":"string"},"value":{"type":"string"},"aggregate":{"type":"string","enum":["sum","count","average"]}},"required":["range","anchor","row","value","aggregate"],"additionalProperties":false},"filter":{"type":"object","properties":{"range":{"type":"string"},"field":{"type":"integer"},"equals":{"type":"string"}},"required":["range","field","equals"],"additionalProperties":false},"chart":{"type":"object","properties":{"range":{"type":"string"},"title":{"type":"string"},"anchor":{"type":"string"},"kind":{"type":"string","enum":["bar","column","line"]}},"required":["range","anchor","kind","title"],"additionalProperties":false},"values":{"type":"object","additionalProperties":{"type":["number","string","boolean"]}},"formulas":{"type":"object","additionalProperties":{"type":"string"}},"decimals":{"type":"object","additionalProperties":{"type":"integer"}},"save":{"type":"boolean"}},"required":["save"],"additionalProperties":false})
            }
            Kind::Folder => {
                json!({"type":"object","additionalProperties":{"type":"array","items":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"string"},"minItems":2,"maxItems":2}]}}})
            }
            Kind::Document => {
                json!({"type":"object","properties":{"text":{"type":"string"},"save":{"type":"boolean"}},"required":["text","save"],"additionalProperties":false})
            }
            Kind::Deck => {
                json!({"type":"object","properties":{"details":{"type":"object","additionalProperties":{"type":"object","properties":{"notes":{"type":"string"},"advance_seconds":{"type":"number"},"table":{"type":"object","properties":{"rows":{"type":"array","items":{"type":"array","items":{"type":"string"}}},"left":{"type":"number"},"top":{"type":"number"},"width":{"type":"number"},"height":{"type":"number"}},"required":["rows","left","top","width","height"]}},"additionalProperties":false}},"format":typography::params(),"layout":{"type":"object","additionalProperties":{"type":"object","properties":{"left":{"type":"number"},"top":{"type":"number"},"width":{"type":"number"},"height":{"type":"number"}},"additionalProperties":false}},"replace":{"type":"object","additionalProperties":{"type":"string"}},"append":{"type":"array","items":{"type":"object","properties":{"title":{"type":"string"},"body":{"type":"string"}},"required":["title","body"]}},"save":{"type":"boolean"},"export_pdf":{"type":"boolean"}},"required":["save"],"additionalProperties":false})
            }
        }
    }
    pub(super) fn example(self) -> Value {
        match self {
            Kind::Illustrator | Kind::Photoshop => {
                json!({"steps":[{"op":"text","name":"Title","text":"Overview","x":28,"y":50,"size":24,"fill":"#073864"}]})
            }
            Kind::Pdf => json!({"pages":[1]}),
            Kind::Drawing => json!({}),
            Kind::Model => json!({"from":1,"count":32,"dimensions":true}),
            Kind::Word => json!({"paragraphs":{"2":"新段落"},"save":true}),
            Kind::Sheet => {
                json!({"formulas":{"C2:C5":"=A2*B2","C6":"=SUM(C2:C5)"},"decimals":{"C2:C6":2},"save":true})
            }
            Kind::Folder => json!({"子目录名":["原文件名",["另一文件名","新名称"]]}),
            Kind::Document => json!({"text":"修改后的完整全文","save":true}),
            Kind::Deck => {
                json!({"replace":{"1.1":"标题","2.2":"正文完整文字"},"append":[{"title":"标题","body":"正文"}],"save":true,"export_pdf":false})
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_is_unambiguous_and_schemas_are_closed() {
        let mut names = std::collections::BTreeSet::new();
        for a in APPS {
            assert!(names.insert(a.tool));
            assert!(a.kind.tool() == a.tool && reserved(a.tool));
            assert!(a.kind.params()["type"] == "object" && a.kind.example().is_object());
            for ext in a.extensions {
                for app in a.apps {
                    assert!(
                        find(
                            &format!("{app}.exe"),
                            Path::new(&format!("data.{ext}")),
                            false
                        ) == Some(a.kind)
                    );
                }
            }
        }
        assert!(find("EXCEL.EXE", Path::new("unsafe.xlsm"), true).is_none());
        assert!(find("notepad", Path::new("a.docx"), false).is_none());
        assert!(find("Word", Path::new("a.docx.url"), true).is_none());
        assert_eq!(
            find("Adobe Illustrator 2027", Path::new("x.AI"), false),
            Some(Kind::Illustrator)
        );
        assert_eq!(
            find("Photoshop 28.1", Path::new("x.psd"), false),
            Some(Kind::Photoshop)
        );
        assert_eq!(
            find("Adobe Photoshop CC 2023", Path::new("x.psb"), false),
            Some(Kind::Photoshop)
        );
        for name in [
            "Illustrator helper",
            "Illustrator 2027.exe.bak",
            "Illustrator 31.0 helper",
        ] {
            assert!(find(name, Path::new("x.ai"), false).is_none());
        }
        assert!(!reserved("invoke_raw"));
    }
}
