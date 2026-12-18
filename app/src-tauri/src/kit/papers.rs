//! Finding papers through the open scholarly APIs (Crossref for published work, arXiv
//! for preprints) instead of clicking through journal websites: filter by keywords,
//! journal, author, date and arXiv category in one call.

use serde_json::{json, Value};
use std::time::Duration;

pub fn tool_def() -> Value {
    json!({"type": "function", "function": {
        "name": "paper_search",
        "description": "查论文：用 Crossref（正式发表的期刊/会议论文）和 arXiv（预印本）的开放接口一次查完，可按关键词、期刊、作者、日期、arXiv 分类筛选，返回标题、作者、期刊、日期、DOI/链接（arXiv 带摘要）。找文献、追某期刊最近的文章、查某人的新论文时先用它，不要去网站上一页页点。拿到 DOI 后要全文再用浏览器打开。",
        "parameters": {"type": "object", "properties": {
            "query": {"type": "string", "description": "关键词（英文效果最好），可空（只按期刊/作者/日期找）"},
            "journal": {"type": "string", "description": "期刊名，如 Physical Review Letters、Nature Physics（只对 Crossref 有效）"},
            "author": {"type": "string"},
            "from": {"type": "string", "description": "起始日期 YYYY-MM-DD 或 YYYY-MM 或 YYYY"},
            "until": {"type": "string", "description": "截止日期，格式同上"},
            "category": {"type": "string", "description": "arXiv 分类，如 cond-mat.str-el、cs.CL（只对 arXiv 有效）"},
            "source": {"type": "string", "enum": ["both", "crossref", "arxiv"], "description": "默认 both"},
            "sort": {"type": "string", "enum": ["relevance", "newest"], "description": "默认有关键词按相关度、没关键词按最新"},
            "limit": {"type": "integer", "description": "每个来源最多几篇，默认 15，最多 50"}
        }}
    }})
}

#[derive(Debug, Default)]
struct Paper {
    title: String,
    authors: Vec<String>,
    venue: String,
    date: String,
    doi: String,
    url: String,
    summary: String,
}

pub async fn run(args: &Value) -> String {
    search(args).await.0
}

/// The second value signals a complete, nonempty response suitable for reuse.
pub(super) async fn search(args: &Value) -> (String, bool) {
    let s = |k: &str| args[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let (query, journal, author, category) = (s("query"), s("journal"), s("author"), s("category"));
    if query.is_none() && journal.is_none() && author.is_none() && category.is_none() {
        return ("至少给 query、journal、author、category 其中一个".into(), false);
    }
    let from = s("from").and_then(|d| norm_date(&d, false));
    let until = s("until").and_then(|d| norm_date(&d, true));
    let limit = args["limit"].as_u64().unwrap_or(15).clamp(1, 50) as usize;
    let newest = match args["sort"].as_str() {
        Some("newest") => true,
        Some("relevance") => false,
        _ => query.is_none(),
    };
    let source = args["source"].as_str().unwrap_or("both");
    // A journal only Crossref knows; a category only arXiv does.
    let use_crossref = source != "arxiv" && category.is_none() || source == "crossref";
    let use_arxiv = source != "crossref" && journal.is_none() || source == "arxiv";
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(25)).user_agent(crate::llm::USER_AGENT).build() {
        Ok(c) => c,
        Err(e) => return (format!("网络初始化失败：{e}"), false),
    };
    let q = Q { query, journal, author, category, from, until, limit, newest };
    let (cr, ax) = tokio::join!(
        async { if use_crossref { Some(crossref(&client, &q).await) } else { None } },
        async { if use_arxiv { Some(arxiv(&client, &q).await) } else { None } },
    );
    let sources = [cr.as_ref(), ax.as_ref()];
    let reusable = sources.iter().flatten().all(|r| r.is_ok())
        && sources.iter().flatten().any(|r| matches!(r, Ok(list) if !list.is_empty()));
    let mut out = String::new();
    for (name, r) in [("Crossref（已发表）", cr), ("arXiv（预印本）", ax)] {
        let Some(r) = r else { continue };
        match r {
            Ok(list) if list.is_empty() => out += &format!("【{name}】没有结果\n\n"),
            Ok(list) => out += &format!("【{name}】{} 篇\n{}\n", list.len(), format_list(&list)),
            Err(e) => out += &format!("【{name}】查询失败：{e}\n\n"),
        }
    }
    (out.trim_end().to_string(), reusable)
}

struct Q {
    query: Option<String>,
    journal: Option<String>,
    author: Option<String>,
    category: Option<String>,
    from: Option<String>,
    until: Option<String>,
    limit: usize,
    newest: bool,
}

/// "2024" → 2024-01-01 (or -12-31 for an end), "2024-03" → 2024-03-01 / -31.
fn norm_date(d: &str, end: bool) -> Option<String> {
    let parts: Vec<&str> = d.split(['-', '/', '.']).collect();
    let y: u32 = parts.first()?.parse().ok()?;
    let m: u32 = parts.get(1).and_then(|m| m.parse().ok()).unwrap_or(if end { 12 } else { 1 });
    let last = match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    let day: u32 = parts.get(2).and_then(|d| d.parse().ok()).unwrap_or(if end { last } else { 1 });
    (1900..2200).contains(&y).then(|| format!("{y:04}-{m:02}-{:02}", day.clamp(1, last)))
}

async fn crossref(client: &reqwest::Client, q: &Q) -> Result<Vec<Paper>, String> {
    let mut params: Vec<(String, String)> = vec![
        ("rows".into(), q.limit.to_string()),
        ("select".into(), "DOI,title,author,container-title,issued,URL,abstract,type".into()),
    ];
    if let Some(v) = &q.query {
        params.push(("query.bibliographic".into(), v.clone()));
    }
    // A journal's ISSN filters exactly; its name in a query only ranks.
    let issn = match &q.journal {
        Some(j) => journal_issn(client, j).await,
        None => None,
    };
    if let (Some(v), None) = (&q.journal, &issn) {
        params.push(("query.container-title".into(), v.clone()));
    }
    if let Some(v) = &q.author {
        params.push(("query.author".into(), v.clone()));
    }
    // Repeated keys are ORed: real papers, not peer-review records or components.
    let mut filter: Vec<String> = ["journal-article", "proceedings-article", "posted-content", "book-chapter"].iter().map(|t| format!("type:{t}")).collect();
    if let Some((_, issns)) = &issn {
        filter.extend(issns.iter().map(|i| format!("issn:{i}")));
    }
    if let Some(d) = &q.from {
        filter.push(format!("from-pub-date:{d}"));
    }
    if let Some(d) = &q.until {
        filter.push(format!("until-pub-date:{d}"));
    }
    if !filter.is_empty() {
        params.push(("filter".into(), filter.join(",")));
    }
    if q.newest {
        params.push(("sort".into(), "published".into()));
        params.push(("order".into(), "desc".into()));
    }
    let resp = client.get("https://api.crossref.org/works").query(&params).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Crossref 返回 {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    let items = v["message"]["items"].as_array().cloned().unwrap_or_default();
    let journal = if issn.is_some() { None } else { q.journal.as_deref().map(|j| j.to_lowercase()) };
    Ok(items
        .iter()
        .map(|i| {
            let first = |k: &str| i[k].as_array().and_then(|a| a.first()).and_then(Value::as_str).unwrap_or_default().to_string();
            let date = i["issued"]["date-parts"][0]
                .as_array()
                .map(|p| p.iter().filter_map(Value::as_u64).map(|n| format!("{n:02}")).collect::<Vec<_>>().join("-"))
                .unwrap_or_default();
            Paper {
                title: tidy(&first("title")),
                authors: i["author"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| format!("{} {}", a["given"].as_str().unwrap_or_default(), a["family"].as_str().or(a["name"].as_str()).unwrap_or_default()).trim().to_string())
                    .collect(),
                venue: first("container-title"),
                date,
                doi: i["DOI"].as_str().unwrap_or_default().to_string(),
                url: i["URL"].as_str().unwrap_or_default().to_string(),
                summary: tidy(i["abstract"].as_str().unwrap_or_default()),
            }
        })
        // query.container-title ranks rather than filters: keep only that journal.
        .filter(|p| journal.as_ref().is_none_or(|j| p.venue.to_lowercase().contains(j.as_str()) || j.contains(&p.venue.to_lowercase())))
        .filter(|p| !p.title.is_empty())
        .collect())
}

/// The journal Crossref knows by this name, and its ISSNs.
async fn journal_issn(client: &reqwest::Client, name: &str) -> Option<(String, Vec<String>)> {
    let v: Value = client.get("https://api.crossref.org/journals").query(&[("query", name), ("rows", "10")]).send().await.ok()?.json().await.ok()?;
    let items = v["message"]["items"].as_array()?;
    let want = name.trim().to_lowercase().replace('&', "and");
    let norm = |t: &str| t.trim().to_lowercase().replace('&', "and");
    let pick = items
        .iter()
        .find(|i| i["title"].as_str().is_some_and(|t| norm(t) == want))
        .or_else(|| items.iter().find(|i| i["title"].as_str().is_some_and(|t| norm(t).starts_with(&want))))?;
    let issns: Vec<String> = pick["ISSN"].as_array()?.iter().filter_map(|i| i.as_str().map(str::to_string)).collect();
    (!issns.is_empty()).then(|| (pick["title"].as_str().unwrap_or_default().to_string(), issns))
}

async fn arxiv(client: &reqwest::Client, q: &Q) -> Result<Vec<Paper>, String> {
    let quote = |s: &str| {
        let s = s.replace('"', "");
        if s.contains(' ') { format!("\"{s}\"") } else { s }
    };
    let mut terms = Vec::new();
    if let Some(v) = &q.query {
        // Each word must appear somewhere (title, abstract, …): "all:" with AND.
        terms.extend(v.split_whitespace().filter(|w| w.len() > 1).map(|w| format!("all:{}", quote(w))));
    }
    if let Some(v) = &q.author {
        terms.push(format!("au:{}", quote(v)));
    }
    if let Some(v) = &q.category {
        terms.push(format!("cat:{v}"));
    }
    if q.from.is_some() || q.until.is_some() {
        let f = q.from.as_deref().unwrap_or("1991-01-01").replace('-', "");
        let u = q.until.as_deref().unwrap_or("2999-12-31").replace('-', "");
        terms.push(format!("submittedDate:[{f}0000 TO {u}2359]"));
    }
    let params = [
        ("search_query", terms.join(" AND ")),
        ("start", "0".to_string()),
        ("max_results", q.limit.to_string()),
        ("sortBy", if q.newest { "submittedDate" } else { "relevance" }.to_string()),
        ("sortOrder", "descending".to_string()),
    ];
    let resp = client.get("https://export.arxiv.org/api/query").query(&params).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("arXiv 返回 {}", resp.status()));
    }
    let xml = resp.text().await.map_err(|e| e.to_string())?;
    Ok(parse_arxiv(&xml))
}

fn parse_arxiv(xml: &str) -> Vec<Paper> {
    let tag = |s: &str, name: &str| -> String {
        let open = format!("<{name}");
        let Some(i) = s.find(&open) else { return String::new() };
        let Some(gt) = s[i..].find('>') else { return String::new() };
        let start = i + gt + 1;
        let close = format!("</{name}>");
        s[start..].find(&close).map(|e| s[start..start + e].to_string()).unwrap_or_default()
    };
    xml.split("<entry>")
        .skip(1)
        .map(|e| {
            let id = tag(e, "id");
            let cat = e.find("<arxiv:primary_category").and_then(|i| {
                let rest = &e[i..];
                let s = rest.find("term=\"")? + 6;
                Some(rest[s..s + rest[s..].find('"')?].to_string())
            });
            Paper {
                title: tidy(&tag(e, "title")),
                authors: e.split("<author>").skip(1).map(|a| tidy(&tag(a, "name"))).collect(),
                venue: cat.map(|c| format!("arXiv {c}")).unwrap_or_else(|| "arXiv".into()),
                date: tag(e, "published").chars().take(10).collect(),
                doi: tidy(&tag(e, "arxiv:doi")),
                url: id.trim().replace("http://", "https://"),
                summary: tidy(&tag(e, "summary")),
            }
        })
        .filter(|p| !p.title.is_empty())
        .collect()
}

/// Collapse whitespace, drop markup (Crossref abstracts are JATS XML), unescape entities.
fn tidy(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#39;", "'").replace("&amp;", "&");
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    out.strip_prefix("Abstract ").unwrap_or(&out).to_string()
}

fn format_list(list: &[Paper]) -> String {
    let mut out = String::new();
    for (i, p) in list.iter().enumerate() {
        let authors = match p.authors.len() {
            0 => String::new(),
            1..=3 => p.authors.join(", "),
            n => format!("{} 等 {n} 人", p.authors[..3].join(", ")),
        };
        out += &format!("{}. {}\n   {authors}｜{}｜{}", i + 1, p.title, p.venue, p.date);
        if !p.doi.is_empty() {
            out += &format!("｜DOI {}", p.doi);
        }
        if !p.url.is_empty() && (p.doi.is_empty() || p.venue.starts_with("arXiv")) {
            out += &format!("｜{}", p.url);
        }
        if !p.summary.is_empty() {
            let short: String = p.summary.chars().take(240).collect();
            out += &format!("\n   摘要：{short}{}", if p.summary.chars().count() > 240 { "…" } else { "" });
        }
        out += "\n";
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates_fill_in() {
        assert_eq!(super::norm_date("2024", false).as_deref(), Some("2024-01-01"));
        assert_eq!(super::norm_date("2024-02", true).as_deref(), Some("2024-02-29"));
        assert_eq!(super::norm_date("2023/11/5", false).as_deref(), Some("2023-11-05"));
        assert_eq!(super::norm_date("abc", false), None);
    }

    #[test]
    fn arxiv_atom_parses() {
        let xml = r#"<feed><entry><id>http://arxiv.org/abs/2401.00001v1</id><published>2024-01-02T00:00:00Z</published>
<title>Kagome   metals &amp; flat bands</title><summary> We study  things. </summary>
<author><name>A. One</name></author><author><name>B. Two</name></author>
<arxiv:doi>10.1000/xyz</arxiv:doi><arxiv:primary_category term="cond-mat.str-el" scheme="x"/></entry></feed>"#;
        let p = super::parse_arxiv(xml);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].title, "Kagome metals & flat bands");
        assert_eq!(p[0].authors, vec!["A. One", "B. Two"]);
        assert_eq!(p[0].venue, "arXiv cond-mat.str-el");
        assert_eq!(p[0].date, "2024-01-02");
        assert_eq!(p[0].doi, "10.1000/xyz");
        assert_eq!(p[0].url, "https://arxiv.org/abs/2401.00001v1");
    }

    #[test]
    fn jats_abstract_is_cleaned() {
        assert_eq!(super::tidy("<jats:p>Abstract</jats:p><jats:p>We show <jats:italic>x</jats:italic>.</jats:p>"), "We show x .");
    }

    /// `cargo test --lib papers_live -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn papers_live() {
        let out = super::run(&serde_json::json!({"query": "kagome superconductivity", "from": "2024", "limit": 3})).await;
        println!("{out}");
        assert!(out.contains("【Crossref（已发表）】") && out.contains("【arXiv（预印本）】"));
        let out = super::run(&serde_json::json!({"journal": "Physical Review Letters", "from": "2025-01", "limit": 3})).await;
        println!("{out}");
        assert!(out.contains("Physical Review Letters"), "{out}");
    }
}
