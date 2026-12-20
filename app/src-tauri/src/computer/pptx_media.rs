//! Resolve embedded pictures by actual slide order, including reordered
//! presentations and reused media. Never open an external relationship.
use quick_xml::{
    Reader, XmlVersion,
    events::{BytesStart, Event},
};
use std::{collections::HashMap, fs::File, io::Read};
type Package = zip::ZipArchive<File>;

fn visit(zip: &mut Package, name: &str, mut f: impl FnMut(&BytesStart<'_>, usize)) -> Option<()> {
    let mut bytes = Vec::new();
    const MAX: u64 = 2 * 1024 * 1024;
    let entry = zip.by_name(name).ok()?;
    if entry.size() > MAX {
        return None;
    }
    entry.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > MAX as usize {
        return None;
    }
    let mut xml = Reader::from_reader(bytes.as_slice());
    let mut depth = 0usize;
    loop {
        match xml.read_event().ok()? {
            Event::Start(e) => {
                f(&e, depth);
                depth += 1;
            }
            Event::Empty(e) => f(&e, depth),
            Event::End(_) => depth = depth.checked_sub(1)?,
            Event::Eof => return (depth == 0).then_some(()),
            _ => {}
        }
    }
}

fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    let a = e.attributes().flatten().find(|a| a.key.as_ref() == name)?;
    Some(
        a.normalized_value(XmlVersion::Implicit1_0)
            .ok()?
            .into_owned(),
    )
}

// The relationship identifier (r:id) is distinct from a slide's numeric id.
fn reference(e: &BytesStart<'_>, name: &str) -> Option<String> {
    let a = e
        .attributes()
        .flatten()
        .find(|a| a.key.prefix().is_some() && a.key.local_name().as_ref() == name)?;
    Some(
        a.normalized_value(XmlVersion::Implicit1_0)
            .ok()?
            .into_owned(),
    )
}

fn relationships(zip: &mut Package, part: &str, kind: &str) -> Option<HashMap<String, String>> {
    let (base, file) = part.rsplit_once('/')?;
    let mut out = HashMap::new();
    visit(zip, &format!("{base}/_rels/{file}.rels"), |e, _| {
        if e.local_name().as_ref() != "Relationship"
            || attr(e, "TargetMode").is_some_and(|m| m != "Internal")
            || !attr(e, "Type").is_some_and(|t| t.ends_with(kind))
        {
            return;
        }
        let (Some(id), Some(to)) = (attr(e, "Id"), attr(e, "Target")) else {
            return;
        };
        if to.len() > 1024 {
            return;
        }
        let mut components: Vec<_> = if to.starts_with('/') {
            vec![]
        } else {
            base.split('/').collect()
        };
        for piece in to.split('/') {
            match piece {
                "" | "." => {}
                ".." => {
                    if components.pop().is_none() {
                        return;
                    }
                }
                p => components.push(p),
            }
        }
        out.insert(id, components.join("/"));
    })?;
    Some(out)
}

pub(in crate::computer) fn order(zip: &mut Package) -> Option<Vec<String>> {
    let main = "ppt/presentation.xml";
    let slides = relationships(zip, main, "/slide")?;
    let mut order = vec![];
    let mut in_list = false;
    // Only p:sldIdLst uses prefixed relationship ids. Section membership
    // can also contain numeric slide ids; those do not determine page order.
    visit(zip, main, |e, depth| {
        if depth == 1 {
            in_list = e.local_name().as_ref() == "sldIdLst";
        }
        if in_list && depth == 2 && e.local_name().as_ref() == "sldId" {
            order.push(
                reference(e, "id")
                    .and_then(|id| slides.get(&id).cloned())
                    .unwrap_or_default(),
            );
        }
    })?;
    Some(order)
}

pub(in crate::computer) fn images(zip: &mut Package, part: &str) -> Option<Vec<String>> {
    if !part.starts_with("ppt/slides/") || !part.ends_with(".xml") {
        return None;
    }
    let targets = relationships(zip, part, "/image")?;
    let mut out = vec![];
    visit(zip, part, |e, _| {
        if e.local_name().as_ref() == "blip"
            && let Some(id) = reference(e, "embed")
            && let Some(target) = targets.get(&id)
            && target
                .strip_prefix("ppt/media/")
                .is_some_and(|name| !name.is_empty() && !name.contains(['/', '\\']))
            && !out.contains(target)
            && out.len() < 64
        {
            out.push(target.clone());
        }
    })?;
    Some(out)
}

// Compare the actual parts rather than thumbnails, ZIP timestamps or page
// numbers inferred from file names. Keep this optional and bounded. Never
// block a save on unavailable evidence or follow external relationships.
#[cfg(any(windows, test))]
type PageStamp = (String, Vec<(String, [u8; 32])>);

#[cfg(any(windows, test))]
pub(in crate::computer) struct Pages(Vec<Option<PageStamp>>);

#[cfg(any(windows, test))]
impl Pages {
    pub(in crate::computer) fn read(path: &std::path::Path) -> Option<Self> {
        use sha2::{Digest, Sha256};
        let mut zip = Package::new(File::open(path).ok()?).ok()?;
        let parts = order(&mut zip)?;
        let mut remaining = 16 * 1024 * 1024u64;
        let mut hashes = HashMap::<String, [u8; 32]>::new();
        let mut stamp = |part: String| -> Option<PageStamp> {
            let (base, file) = part.rsplit_once('/')?;
            if base != "ppt/slides" || !file.ends_with(".xml") {
                return None;
            }
            let rels = format!("{base}/_rels/{file}.rels");
            let pictures = relationships(&mut zip, &part, "/image")?;
            if pictures.len() > 64 {
                return None;
            }
            let mut names = vec![part.clone(), rels];
            names.extend(pictures.into_values());
            names.sort_unstable();
            names.dedup();
            let mut entries = Vec::new();
            for name in names {
                if !hashes.contains_key(&name) {
                    let file = zip.by_name(&name).ok()?;
                    if file.size() > remaining {
                        return None;
                    }
                    let mut digest = Sha256::new();
                    let n = std::io::copy(&mut file.take(remaining + 1), &mut digest).ok()?;
                    remaining = remaining.checked_sub(n)?;
                    hashes.insert(name.clone(), digest.finalize().into());
                }
                entries.push((name.clone(), hashes[&name]));
            }
            Some((part, entries))
        };
        Some(Self(parts.into_iter().take(32).map(&mut stamp).collect()))
    }

    pub(in crate::computer) fn unchanged(&self, after: &Self) -> Vec<usize> {
        self.0
            .iter()
            .zip(&after.0)
            .enumerate()
            .filter_map(|(i, (a, b))| (a.is_some() && a == b).then_some(i + 1))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_evidence_excludes_missing_moved_or_changed_media() {
        let page = |id: &str, n| Some((id.to_owned(), vec![("image".into(), [n; 32])]));
        let a = Pages(vec![None, page("2", 2), page("3", 3), page("4", 4)]);
        let b = Pages(vec![None, page("2", 9), page("3", 3), page("5", 4)]);
        assert_eq!(a.unchanged(&b), [3]);
    }

    #[test]
    #[ignore = "Requires successive real saved editions of a deck before and after appending a slide"]
    fn real_appended_slide_preserves_first_page() {
        let read = |key| Pages::read(std::path::Path::new(&std::env::var(key).unwrap())).unwrap();
        let before = read("FAIRY_REAL_BEFORE");
        let after = read("FAIRY_REAL_AFTER");
        assert_eq!(before.0.len(), 1);
        assert_eq!(after.0.len(), 2);
        assert_eq!(before.unchanged(&after), [1]);
    }
}
