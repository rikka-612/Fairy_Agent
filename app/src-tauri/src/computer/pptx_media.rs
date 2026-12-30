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
