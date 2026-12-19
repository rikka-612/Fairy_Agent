//! Create a private template only from Excel's just-created blank workbook.
//! Excel reads autoCompressPictures when creating the new draft. Never patch
//! an open workbook, change the user's defaults or replace an existing file.
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub(super) fn prepare(blank: &Path, template: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut book = ZipArchive::new(File::open(blank)?)?;
    let mut xml = String::new();
    book.by_name("xl/workbook.xml")?
        .take(1024 * 1024)
        .read_to_string(&mut xml)?;
    // Only modify the unambiguous form written by Excel. An unusual template
    // or an explicit existing preference is left alone.
    let begin = xml.find("<workbookPr").ok_or("no workbookPr")? + "<workbookPr".len();
    let tail = &xml[begin..];
    if !tail.starts_with([' ', '/', '>'])
        || tail
            .split('>')
            .next()
            .unwrap_or_default()
            .contains("autoCompressPictures")
        || !tail.contains("</workbook>")
    {
        return Err("unrecognized or preconfigured workbook".into());
    }
    xml.insert_str(begin, " autoCompressPictures=\"0\"");
    let mut out = ZipWriter::new(File::create_new(template)?);
    for i in 0..book.len() {
        let entry = book.by_index(i)?;
        if entry.name() == "xl/workbook.xml" {
            out.start_file(entry.name(), SimpleFileOptions::default())?;
            out.write_all(xml.as_bytes())?;
        } else {
            out.raw_copy_file(entry)?;
        }
    }
    out.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requires a real Excel-generated workbook before picture insertion"]
    fn read_real_workbook_template() {
        let input = std::env::var("FAIRY_REAL_XLSX").unwrap();
        let output =
            std::env::temp_dir().join(format!("fairy-receipt-{}.xlsx", std::process::id()));
        prepare(Path::new(&input), &output).unwrap();
        let mut src = ZipArchive::new(File::open(input).unwrap()).unwrap();
        let mut dst = ZipArchive::new(File::open(&output).unwrap()).unwrap();
        std::fs::remove_file(&output).unwrap();
        assert_eq!(src.len(), dst.len());
        for i in 0..src.len() {
            let mut entry = src.by_index(i).unwrap();
            let mut saved = dst.by_name(entry.name()).unwrap();
            let (mut a, mut b) = (Vec::new(), Vec::new());
            entry.read_to_end(&mut a).unwrap();
            saved.read_to_end(&mut b).unwrap();
            if entry.name() == "xl/workbook.xml" {
                let xml = String::from_utf8(b).unwrap();
                assert!(xml.contains("autoCompressPictures=\"0\""));
                assert_eq!(xml.replace(" autoCompressPictures=\"0\"", "").as_bytes(), a);
            } else {
                assert!(a == b);
            }
        }
    }
}
