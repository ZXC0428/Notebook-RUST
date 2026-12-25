//! Experimental annotation copier using an externally supplied page mapping.
//! This does not perform content-aware placement or automatic page mapping.
use lopdf::{Document, Object, ObjectId};
use std::{collections::HashMap, env, error::Error, path::Path};
#[path = "transfer/anchor.rs"] mod anchor;

fn move_points(value: &mut Object, dx: f32, dy: f32) {
    if let Object::Array(items) = value {
        if items.iter().all(|v| matches!(v, Object::Integer(_) | Object::Real(_))) {
            for (i, v) in items.iter_mut().enumerate() {
                if let Ok(n) = v.as_float() { *v = Object::Real(n + if i % 2 == 0 { dx } else { dy }); }
            }
        } else { for child in items { move_points(child, dx, dy); } }
    }
}

fn rect(dict: &lopdf::Dictionary) -> Option<[f32;4]> {
    let a = dict.get(b"Rect").ok()?.as_array().ok()?;
    if a.len()!=4 { return None; }
    Some([a[0].as_float().ok()?,a[1].as_float().ok()?,a[2].as_float().ok()?,a[3].as_float().ok()?])
}

fn clone_object(obj: &Object, src: &Document, dst: &mut Document,
                ids: &mut HashMap<ObjectId, ObjectId>) -> Result<Object, Box<dyn Error>> {
    Ok(match obj {
        Object::Reference(id) => {
            if let Some(target) = ids.get(id) { Object::Reference(*target) } else {
                let target = dst.new_object_id();
                ids.insert(*id, target);
                let child = src.get_object(*id)?;
                let copy = clone_object(child, src, dst, ids)?;
                dst.objects.insert(target, copy);
                Object::Reference(target)
            }
        }
        Object::Array(items) => Object::Array(items.iter().map(|v| clone_object(v, src, dst, ids)).collect::<Result<_,_>>()?),
        Object::Dictionary(dict) => {
            let mut copy = lopdf::Dictionary::new();
            for (key, value) in dict.iter() { copy.set(key.clone(), clone_object(value, src, dst, ids)?); }
            Object::Dictionary(copy)
        }
        Object::Stream(stream) => {
            let dict = match clone_object(&Object::Dictionary(stream.dict.clone()), src, dst, ids)? {
                Object::Dictionary(d) => d, _ => unreachable!(),
            };
            Object::Stream(lopdf::Stream::new(dict, stream.content.clone()))
        }
        x => x.clone(),
    })
}

fn parse_mapping(path: &str) -> Result<HashMap<u32,u32>, Box<dyn Error>> {
    let mut r = csv::Reader::from_path(path)?;
    let headers = r.headers()?.clone();
    let old = headers.iter().position(|h| h.trim_start_matches('\u{feff}').trim() == "Old_Page").ok_or("Missing Old_Page column")?;
    let new = headers.iter().position(|h| h.trim() == "New_Page").ok_or("Missing New_Page column")?;
    let mut map = HashMap::new();
    for row in r.records() {
        let row = row?;
        let a: u32 = row.get(old).ok_or("Missing old page")?.trim().parse()?;
        let v = row.get(new).ok_or("Missing new page")?.trim();
        if v.is_empty() { continue; }
        let b: u32 = v.parse()?;
        if a == 0 || b == 0 || map.insert(a,b).is_some() { return Err("Invalid or duplicate page mapping".into()); }
    }
    Ok(map)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() != 5 && args.len() != 6 { return Err("Usage: transfer <annotated.pdf> <target-template.pdf> <mapping.csv> <new-output.pdf> [pdfium.dll]".into()); }
    if Path::new(&args[4]).exists() { return Err("Output already exists; refusing to overwrite".into()); }
    let source = Document::load(&args[1])?;
    let mut target = Document::load(&args[2])?;
    let mapping = parse_mapping(&args[3])?;
    let source_pages = source.get_pages();
    let target_pages = target.get_pages();
    let text_pages = if args.len()==6 {
        eprintln!("Extracting source and target text coordinates...");
        let pdfium = pdfium_render::prelude::Pdfium::new(pdfium_render::prelude::Pdfium::bind_to_library(&args[5])?);
        Some((anchor::extract(&pdfium, &args[1])?, anchor::extract(&pdfium, &args[2])?))
    } else { None };
    let mut ids = HashMap::new();
    for (old,new) in &mapping {
        let a = source_pages.get(old).ok_or("Mapping references nonexistent source page")?;
        let b = target_pages.get(new).ok_or("Mapping references nonexistent target page")?;
        ids.insert(*a,*b);
    }
    let (mut copied,mut aligned) = (0usize,0usize);
    for (page_num, source_id) in &source_pages {
        let page = source.get_object(*source_id)?.as_dict()?;
        let annots = match page.get(b"Annots") {
            Ok(obj) => source.dereference(obj)?.1.as_array()?.clone(),
            Err(_) => continue,
        };
        if annots.is_empty() { continue; }
        let target_num = *mapping.get(page_num).ok_or_else(|| format!("Annotated page {page_num} has no mapping"))?;
        for annot in annots {
            let (id, obj) = source.dereference(&annot)?;
            let mut dict = obj.as_dict()?.clone();
            let subtype = dict.get(b"Subtype").ok().and_then(|v|v.as_name().ok()).unwrap_or(b"").to_vec();
            let can_align = matches!(subtype.as_slice(), b"Highlight"|b"Underline"|b"StrikeOut"|b"Squiggly"|b"FreeText"|b"Square"|b"Circle"|b"Line");
            let location = if can_align { text_pages.as_ref().and_then(|(a,b)| rect(&dict).and_then(|r| anchor::locate(a,b,*page_num,target_num,r))) } else { None };
            let actual_page=location.map_or(target_num, |v|v.0);
            let target_id = *target_pages.get(&actual_page).ok_or("Missing target page")?;
            if let Some((_,dx,dy)) = location {
                if dx.abs()>0.01 || dy.abs()>0.01 {
                    for key in [b"Rect".as_slice(), b"QuadPoints", b"Vertices", b"L", b"InkList"] {
                        if let Ok(value)=dict.get_mut(key) { move_points(value,dx,dy); }
                    }
                    // Some appearance streams encode absolute old-page coordinates.
                    if matches!(subtype.as_slice(),b"Highlight"|b"Underline"|b"StrikeOut"|b"Squiggly"|b"Line") { dict.remove(b"AP"); }
                    aligned+=1;
                }
            }
            dict.remove(b"P");
            let new_id = target.new_object_id();
            if let Some(old_id) = id { ids.insert(old_id, new_id); }
            let mut result = clone_object(&Object::Dictionary(dict), &source, &mut target, &mut ids)?.as_dict()?.clone();
            result.set("P", Object::Reference(target_id));
            target.objects.insert(new_id, Object::Dictionary(result));
            let mut existing = match target.get_object(target_id)?.as_dict()?.get(b"Annots") {
                Ok(obj) => target.dereference(obj)?.1.as_array()?.clone(), Err(_) => Vec::new(),
            };
            existing.push(Object::Reference(new_id));
            target.get_object_mut(target_id)?.as_dict_mut()?.set("Annots", Object::Array(existing));
            copied += 1;
        }
    }
    target.save(&args[4])?;
    println!("Copied {copied} PDF annotation objects; relocated {aligned} using text anchors. Experimental: manually review the result.");
    Ok(())
}
