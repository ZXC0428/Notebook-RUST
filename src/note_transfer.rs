//! The steps around the annotation migration, ported from Notebook-Flask:
//! the mapping record's JSON (`get_blanks`, `highlight_and_bookmark_diffs`'s
//! changed pages) and the note transfer (`generate_dynamic_template` followed
//! by `migrate_all_to_pdf`).

use crate::migrate::{self, Summary};
use crate::pyalgo::no_ws;
use crate::pymu::{PyDoc, R};
use lopdf::{Document, Object, ObjectId};
use std::{error::Error, path::Path};

type Res<T> = Result<T, Box<dyn Error>>;

/// One-based pages with no text between the top and bottom 10%.
///
/// These are compared with [`get_pdf_blank_pages`] of the annotated PDF, so a
/// page with only a picture counts here, unlike in `mapping`. Left out, such a
/// page would pass for a blank page the user added and shift all later notes.
pub fn get_blanks(doc: &PyDoc) -> Vec<i64> {
    (0..doc.len()).filter(|&i| {
        let r = doc.rect(i);
        no_ws(&doc.text_clip(i, R::new(0.0, r.height() * 0.1, r.width(), r.height() * (1.0 - 0.1)))).is_empty()
    }).map(|i| i as i64 + 1).collect()
}

/// `get_pdf_blank_pages(pdf_file)`: blank pages of the annotated PDF, its
/// annotations removed, between the top and bottom 8%.
pub fn get_pdf_blank_pages(doc: &PyDoc) -> Vec<i64> {
    (0..doc.len()).filter(|&i| {
        let r = doc.rect(i);
        no_ws(&doc.text_clip_contents(i, R::new(0.0, r.height() * 0.08, r.width(), r.height() * (1.0 - 0.08)))).is_empty()
    }).map(|i| i as i64 + 1).collect()
}

/// The page list `highlight_and_bookmark_diffs` returns: sorted one-based new
/// pages whose text differs from their old page. `mapping` holds zero-based
/// `(old, new)` pairs of the content rows.
pub fn diff_pages(base: &PyDoc, target: &PyDoc, mapping: &[(i64, i64)]) -> Vec<i64> {
    let mut pages = Vec::new();
    for &(old, new) in mapping {
        if old < 0 || new < 0 || old as usize >= base.len() || new as usize >= target.len() { continue; }
        let (o, n) = (old as usize, new as usize);
        if no_ws(base.text(o)) == no_ws(target.text(n)) { continue; }
        let words = |d: &PyDoc, i: usize| d.words(i).iter().map(|w| no_ws(&w.text)).collect::<Vec<_>>();
        if words(base, o) != words(target, n) { pages.push(new + 1); }
    }
    pages.sort_unstable();
    pages.dedup();
    pages
}

/// The mapping record's `{id}.json`, as Notebook-Flask writes it.
#[derive(serde::Serialize, serde::Deserialize, Default)]
pub struct MappingMeta {
    pub status: String,
    pub diff_pages: Vec<i64>,
    pub files_compared: FilesCompared,
    pub blank_pages: BlankPages,
}
#[derive(serde::Serialize, serde::Deserialize, Default)]
pub struct FilesCompared { pub old_pdf: String, pub new_pdf: String }
#[derive(serde::Serialize, serde::Deserialize, Default)]
pub struct BlankPages { pub old_blanks: Vec<i64>, pub new_blanks: Vec<i64> }

/// Build the mapping JSON. `content` holds one-based `(old, new)` pairs of the
/// rows whose mode is Local or Global, in CSV order.
pub fn mapping_meta(old_pdf: &Path, new_pdf: &Path, template_pdf: &Path, content: &[(i64, i64)], names: (String, String)) -> Res<MappingMeta> {
    let old = PyDoc::open(old_pdf)?;
    let new = PyDoc::open(new_pdf)?;
    let template = PyDoc::open(template_pdf)?;
    let zero_based: Vec<(i64, i64)> = content.iter().map(|(o, n)| (o - 1, n - 1)).collect();
    Ok(MappingMeta {
        status: "SUCCESS".into(),
        diff_pages: diff_pages(&old, &template, &zero_based),
        files_compared: FilesCompared { old_pdf: names.0, new_pdf: names.1 },
        blank_pages: BlankPages { old_blanks: get_blanks(&old), new_blanks: get_blanks(&new) },
    })
}

/// `json.dump(meta, f, ensure_ascii=False, indent=4)`.
pub fn write_meta(path: &Path, meta: &MappingMeta) -> Res<()> {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b"    "));
    serde::Serialize::serialize(meta, &mut ser)?;
    std::fs::write(path, out)?;
    Ok(())
}

/// Insert a blank `w`×`h` page so that it becomes page `at` (zero-based).
fn insert_blank_page(doc: &mut Document, at: usize, w: f64, h: f64) -> Res<()> {
    let pages: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    let (anchor, after) = if at < pages.len() { (pages[at], false) } else { (*pages.last().ok_or("template has no pages")?, true) };
    let parent = doc.get_object(anchor)?.as_dict()?.get(b"Parent")?.as_reference()?;
    let page = doc.add_object(lopdf::dictionary! {
        "Type" => "Page",
        "Parent" => Object::Reference(parent),
        "MediaBox" => Object::Array(vec![0.into(), 0.into(), Object::Real(w as f32), Object::Real(h as f32)]),
        "Resources" => lopdf::Dictionary::new()
    });
    let kids = doc.get_object_mut(parent)?.as_dict_mut()?.get_mut(b"Kids")?.as_array_mut()?;
    let pos = kids.iter().position(|k| k.as_reference().ok() == Some(anchor)).ok_or("page tree is inconsistent")?;
    kids.insert(if after { pos + 1 } else { pos }, Object::Reference(page));
    let mut node = Some(parent);
    while let Some(id) = node {
        let d = doc.get_object_mut(id)?.as_dict_mut()?;
        let count = d.get(b"Count").and_then(|c| c.as_i64()).unwrap_or(0);
        d.set("Count", Object::Integer(count + 1));
        node = d.get(b"Parent").and_then(|p| p.as_reference()).ok();
    }
    Ok(())
}

/// `generate_dynamic_template`: when the annotated PDF has blank pages the old
/// version lacks, insert matching blank pages into the template and return the
/// one-based `(note page, template page)` mapping; `None` when there are none.
pub fn generate_dynamic_template(note: &PyDoc, old_blanks: &[i64], csv_mapping: &Path, template: &Path, output_template: &Path, output_csv: &Path) -> Res<Option<Vec<(i64, Option<i64>)>>> {
    let user_blanks = get_pdf_blank_pages(note);
    let total = note.len() as i64;
    let (_, inserted) = crate::compare_shifted_pages(old_blanks, &user_blanks);
    if inserted.is_empty() { return Ok(None); }
    let old_to_new: std::collections::HashMap<i64, i64> = migrate::read_mapping(csv_mapping)?.into_iter().map(|(o, n)| (o + 1, n + 1)).collect();
    let is_inserted = |p: i64| inserted.contains(&p);

    let mut user_to_base_new: Vec<Option<i64>> = vec![None; total as usize + 1];
    let mut inserts: Vec<(i64, i64)> = Vec::new(); // (user_page, insert_after)
    let mut sys_old = 1;
    for user in 1..=total {
        if is_inserted(user) {
            let mut prev = user - 1;
            let mut after = 1;
            while prev > 0 {
                if let Some(p) = user_to_base_new[prev as usize] { after = p; break; }
                prev -= 1;
            }
            inserts.push((user, after));
            user_to_base_new[user as usize] = None;
        } else {
            user_to_base_new[user as usize] = old_to_new.get(&sys_old).copied();
            sys_old += 1;
        }
    }

    let sizes = PyDoc::open(template)?;
    let mut doc = Document::load(template)?;
    let mut order = inserts.clone();
    order.sort_by(|a, b| b.1.cmp(&a.1));
    for &(_, idx) in &order {
        let len = doc.get_pages().len() as i64;
        let (w, h) = if idx - 1 < len && idx >= 1 && ((idx - 1) as usize) < sizes.len() {
            let r = sizes.rect((idx - 1) as usize);
            (r.width(), r.height())
        } else { (595.0, 842.0) };
        insert_blank_page(&mut doc, idx.clamp(0, len) as usize, w, h)?;
    }
    doc.save(output_template)?;

    let mut positions: Vec<i64> = inserts.iter().map(|i| i.1).collect();
    positions.sort_unstable();
    let shift = |base: i64| base + positions.iter().filter(|&&p| p < base).count() as i64;
    let mut rows = Vec::new();
    for user in 1..=total {
        if is_inserted(user) {
            let base = inserts.iter().find(|i| i.0 == user).unwrap().1;
            let order = inserts.iter().filter(|i| i.1 == base && i.0 <= user).count() as i64;
            rows.push((user, Some(shift(base) + order)));
        } else {
            rows.push((user, user_to_base_new[user as usize].map(shift).filter(|&p| p != 0)));
        }
    }
    let mut w = csv::Writer::from_writer(Vec::new());
    w.write_record(["Old_Page", "New_Page", "Mode"])?;
    for (user, new) in &rows {
        let mode = if is_inserted(*user) { "User Inserted Blank" } else { "Content/System Blank" };
        w.write_record([user.to_string(), new.map(|n| n.to_string()).unwrap_or_default(), mode.to_owned()])?;
    }
    let mut bytes = "\u{feff}".as_bytes().to_vec();
    bytes.extend(w.into_inner().map_err(|e| e.to_string())?);
    std::fs::write(output_csv, bytes)?;
    Ok(Some(rows))
}

/// Notebook-Flask's `run_migrate_background`: build the dynamic template if the
/// note has extra blank pages, then migrate every annotation. Intermediate
/// files go next to `output`.
pub fn transfer_note(note_pdf: &Path, new_pdf: &Path, csv_mapping: &Path, meta_json: Option<&Path>, output: &Path) -> Res<Summary> {
    let meta: Option<MappingMeta> = meta_json.and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok());
    let diff = meta.as_ref().map(|m| m.diff_pages.clone()).unwrap_or_default();
    let dir = output.parent().ok_or("output has no folder")?;
    let (template, csv) = (dir.join("Template.pdf"), dir.join("Mapping.csv"));
    let dynamic = match &meta {
        Some(m) => {
            let note = PyDoc::open(note_pdf)?;
            match generate_dynamic_template(&note, &m.blank_pages.old_blanks, csv_mapping, new_pdf, &template, &csv) {
                Ok(r) => r.is_some(),
                Err(e) => { eprintln!("Dynamic Template Generation Error: {e}"); false }
            }
        }
        None => false,
    };
    if dynamic {
        migrate::migrate_all_to_pdf(note_pdf, &template, &csv, output, &diff)
    } else {
        migrate::migrate_all_to_pdf(note_pdf, new_pdf, csv_mapping, output, &diff)
    }
}
