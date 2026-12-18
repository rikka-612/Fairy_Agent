---
name: literature-review
description: 系统地调研学术文献并写成综述报告。用户要“调研一下某个方向的文献/最新进展”“找几篇关于 X 的论文”“这个领域现在做到哪了”“帮我做文献综述”时使用。覆盖物理、计算机、化学、生物医学、数学等领域该去哪里找、怎么找全、怎么核实、怎么归纳。
---

# 文献调研

目标：交出一份**可信、可追溯**的调研结果。每条引用都是这次真的打开过的，结论能对应到具体文献。

## 简单检索

只问最近论文或想找几篇文章时，先用 paper_search，按最新排序并核对日期。来源缺失时用 web_search 补充，必要时用 web_fetch 阅读原文。给出可识别的论文信息、日期和简短要点，区分预印本和正式发表，说明只读到摘要的情况。证据足够即可结束。日常汇报无需另列来源，用户要链接或引用时再附上。用户要求综述、深入调研或报告时才按以下完整流程执行。

## 0. 先把问题定清楚

开工前，从任务描述里确定以下几点。缺了就按最合理的默认走，并在报告开头写明你的假设：
- **主题和边界**：具体到材料、体系、方法或问题，比如"双层镍酸盐 La₃Ni₂O₇ 的超导配对对称性"，而不是"镍基超导"。
- **时间范围**：默认近 3 年，再加上奠基性的经典工作。
- **深度**：速览（5–10 篇，1 页）、标准（15–30 篇）、全面（30 篇以上，分主题）。默认用标准。
- **用途**：开题、组会、写引言、找实验方案或找对比数据。不同用途侧重点不同。

## 1. 去哪里找（按领域）

优先用能直接返回结构化数据的接口，再用网页搜索补充。

**通用检索与核实**（任何领域都先用这些）
- Semantic Scholar：`https://api.semanticscholar.org/graph/v1/paper/search?query=<词>&fields=title,year,venue,authors,citationCount,externalIds,abstract&limit=20`
  - 查引用它的文章：`/graph/v1/paper/<ID>/citations?fields=title,year,venue`
  - 查它引用的文章：`/references`
  - ID 可以写成 `DOI:10.xxx` 或 `ARXIV:2401.01234`。
- OpenAlex：`https://api.openalex.org/works?search=<词>&filter=from_publication_date:2024-01-01&sort=cited_by_count:desc`
  - 想看最新的，把 sort 改成 `publication_date:desc`。
- Crossref：核实 DOI 和发表信息，`https://api.crossref.org/works/<DOI>`。
- Google Scholar 网页可以看"被引用次数"和相关文章。它有反爬，查不到就换上面的接口。

**物理**
- 期刊：
  - 综合类：Nature、Science、Nature Physics、Nature Materials、Nature Communications、Science Advances；
  - APS 系列：Physical Review Letters (PRL)、PRX、Physical Review B、Physical Review Research、Reviews of Modern Physics（综述）；
  - 其他：Reports on Progress in Physics（综述）、npj Quantum Materials、National Science Review、Chinese Physics Letters。
- 预印本：arXiv。凝聚态最常用的分类是 `cond-mat.supr-con`（超导）、`cond-mat.str-el`（强关联）、`cond-mat.mtrl-sci`（材料），量子相关看 `quant-ph`。
  - 检索接口：`http://export.arxiv.org/api/query?search_query=all:nickelate+AND+all:superconductivity&sortBy=submittedDate&sortOrder=descending&max_results=30`
  - 每日新文：`https://arxiv.org/list/cond-mat.supr-con/new`
- 高能物理用 INSPIRE（`https://inspirehep.net/api/literature?q=<词>&sort=mostrecent`），天体物理用 NASA ADS。
- 新结果通常先上 arXiv，几个月后才见刊。所以"最新进展"一定要查 arXiv；同时标注每篇有没有正式发表、发在哪。

**计算机**
- 预印本：arXiv `cs.*`，比如 cs.LG、cs.CL、cs.CV、cs.DC、cs.CR。新工作基本都先在这里出现。
- 顶会（计算机领域以会议为主）：
  - 机器学习：NeurIPS、ICML、ICLR；视觉：CVPR、ICCV、ECCV；NLP：ACL、EMNLP、NAACL；
  - 系统：OSDI、SOSP、NSDI、EuroSys、USENIX ATC；体系结构：ISCA、MICRO、ASPLOS、HPCA；
  - 数据库：SIGMOD、VLDB；网络：SIGCOMM；安全：IEEE S&P、USENIX Security、CCS、NDSS；
  - 程序语言：PLDI、POPL；软件工程：ICSE、FSE；人机交互：CHI；理论：STOC、FOCS。
  - 中文语境下可以参考 CCF 推荐列表来判断档次。
- 检索：
  - DBLP（`https://dblp.org/search/publ/api?q=<词>&format=json`），查作者和会议论文最全；
  - OpenReview（ICLR、NeurIPS 的审稿意见和分数，判断质量很有用）；
  - ACL Anthology（NLP 全文）；
  - Hugging Face Papers（每日热门 ML 论文）。
- 代码和复现：论文页面、GitHub 仓库的 star 和 issue 可以作为影响力和可复现性的旁证。

**化学 / 材料**：JACS、Angewandte Chemie、Nature Chemistry、Advanced Materials、ChemRxiv。

**生物医学**：
- PubMed（`https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi?db=pubmed&term=<词>&sort=date&retmode=json`）；
- 预印本：bioRxiv、medRxiv；期刊：Cell、Nature、Science、NEJM、Lancet、JAMA、BMJ。
- 临床问题优先看系统综述和 meta 分析。

**数学**：arXiv `math.*`、zbMATH Open、MathOverflow（看领域共识）。

**经济 / 社科**：NBER Working Papers、SSRN、RePEc。

不要用 Sci-Hub 之类绕过付费墙的来源。拿不到全文时，用 arXiv 版本、摘要、作者主页或机构新闻稿，并在报告里注明只读了摘要。

## 2. 怎么找全

1. **列检索词**：包括同义词、英文全称和缩写、具体化合物或模型名、中文说法。比如镍酸盐可以写成 nickelate、nickel oxide、La3Ni2O7、bilayer nickelate、Ruddlesden-Popper。
2. **先找综述**：搜"<主题> review"，或者看 Reviews of Modern Physics、Annual Review、Nature Reviews 系列，以及 arXiv 上标题带 review/perspective 的文章。综述能快速给出领域地图和关键文献。
3. **再按时间往近追**：用 arXiv 和 OpenAlex 按日期倒序看最近 6–12 个月的新文。
4. **引文追踪**：从 3–5 篇核心文章出发，用 Semantic Scholar 看它们引用了谁（往前找奠基工作），以及谁引用了它们（往后找最新跟进）。被很多核心文章共同引用的，一般就是必读文献。
5. **看组**：记下反复出现的课题组和作者，去他们最近的文章里找没被搜到的工作。
6. **什么时候停**：新搜到的文章大多已经在你的列表里了，就可以停。

## 3. 筛选和记录

每篇入选的文章记下：
- 作者（第一作者 et al.）、年份、期刊或会议，或注明"arXiv 预印本"；
- 链接（DOI 或 arXiv 号）；
- 研究对象和方法，比如样品、压力、温度、测量手段，或数据集、模型规模；
- 核心结论，写一句话，并给出关键数字：Tc、能隙大小、准确率、加速比等。

入选看三点：与主题的相关度、来源质量（顶刊顶会 > 一般期刊 > 预印本，但预印本可能是最新最重要的）、被引和后续跟进情况。互相矛盾的结果要两边都收，不要只挑一边。

## 4. 核实（必须做）

- **报告里的每一篇文献，都必须是这次会话中实际打开过页面或拿到过元数据的。**绝不能凭记忆写引用，标题、作者、年份、期刊、数字都不能编。
- 关键数字要回到原文或摘要里核对。
- 拿不准的地方明确标注，比如"仅见摘要""预印本，未经同行评审""两组结果矛盾"。

## 5. 归纳和成文

按下面的结构写，用中文写，论文标题保留英文原文：

1. **一句话结论**：这个方向现在的状态。
2. **背景**：问题是什么、为什么重要、领域的里程碑（按时间线）。
3. **主要进展**：按主题、路线或方法分组，不要按文章逐篇罗列。每组说清楚：
   - 做了什么、谁做的、关键结果（带数字）；
   - 哪些已经达成共识，哪些还有争议，争议的焦点在哪。
4. **对比表**：可比的定量数据放进表格，比如材料、条件、Tc、测量手段、文献。
5. **开放问题和可能的方向**：如果知道用户的研究背景，就结合背景说哪些和他相关。
6. **参考文献**：编号列出，每条带可点击的链接（DOI 或 arXiv），注明发表状态。
7. **检索说明**：用了哪些检索词和数据库、时间范围、大概看了多少篇、可能漏掉什么。

报告要保存成 Markdown 文件，放在任务的工作目录里。最后汇报时给出文件路径和最重要的 3–5 条发现。
