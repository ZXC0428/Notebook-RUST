//! Copy annotations between PDF versions using a Rust page mapping and text anchors.
use lopdf::{Document, Object, ObjectId};
use std::{collections::HashMap, error::Error, path::Path};
#[path = "bin/transfer/anchor.rs"] mod anchor;

#[derive(Clone, Copy, Debug)]
pub struct TransferSummary { pub copied: usize, pub relocated: usize }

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
fn same_row_offset(note:[f32;4], offsets:&[([f32;4],u32,f32,f32)])->Option<(u32,f32,f32)> {
    offsets.iter().filter_map(|(r,page,dx,dy)| {
        let vertical=(r[1]-note[3]).max(note[1]-r[3]).max(0.);
        if vertical>14. {return None}
        let center=((r[1]+r[3]-note[1]-note[3])*0.5).abs();
        let horizontal=(r[0]-note[2]).max(note[0]-r[2]).max(0.);
        Some((vertical*100.+center*10.+horizontal*0.01,*page,*dx,*dy))
    }).min_by(|a,b|a.0.total_cmp(&b.0)).map(|(_,page,dx,dy)|(page,dx,dy))
}
fn clone_object(obj: &Object, src: &Document, dst: &mut Document, ids: &mut HashMap<ObjectId,ObjectId>) -> Result<Object,Box<dyn Error>> {
    Ok(match obj {
        Object::Reference(id) => {
            if let Some(target)=ids.get(id) { Object::Reference(*target) } else {
                let target=dst.new_object_id(); ids.insert(*id,target);
                let copy=clone_object(src.get_object(*id)?,src,dst,ids)?; dst.objects.insert(target,copy); Object::Reference(target)
            }
        }
        Object::Array(items) => Object::Array(items.iter().map(|v|clone_object(v,src,dst,ids)).collect::<Result<_,_>>()?),
        Object::Dictionary(dict) => { let mut copy=lopdf::Dictionary::new(); for (key,value) in dict.iter(){copy.set(key.clone(),clone_object(value,src,dst,ids)?);} Object::Dictionary(copy) }
        Object::Stream(stream) => { let dict=match clone_object(&Object::Dictionary(stream.dict.clone()),src,dst,ids)? {Object::Dictionary(d)=>d,_=>unreachable!()}; Object::Stream(lopdf::Stream::new(dict,stream.content.clone())) }
        other=>other.clone(),
    })
}
fn parse_mapping(path: &Path) -> Result<HashMap<u32,u32>,Box<dyn Error>> {
    let mut reader=csv::Reader::from_path(path)?; let headers=reader.headers()?.clone();
    let old=headers.iter().position(|h|h.trim_start_matches('\u{feff}').trim()=="Old_Page").ok_or("Missing Old_Page column")?;
    let new=headers.iter().position(|h|h.trim()=="New_Page").ok_or("Missing New_Page column")?;
    let mut map=HashMap::new();
    for row in reader.records(){let row=row?;let a:u32=row.get(old).ok_or("Missing old page")?.trim().parse()?;let v=row.get(new).ok_or("Missing new page")?.trim();if v.is_empty(){continue}let b:u32=v.parse()?;if a==0||b==0||map.insert(a,b).is_some(){return Err("Invalid or duplicate page mapping".into())}}
    Ok(map)
}


pub fn create_template(new_path:&Path,insert_pages:&[usize],output:&Path,pdfium:&pdfium_render::prelude::Pdfium)->Result<(),Box<dyn Error>> {
    let mut doc=pdfium.load_pdf_from_file(new_path,None)?;
    // `insert_pages` are final page numbers; inserting them in ascending order
    // puts every blank page after the same original page as the original
    // application's descending `insert_page(insert_after)` loop.
    let mut inserts=insert_pages.to_vec();inserts.sort_unstable();
    let original_len=doc.pages().len() as usize;
    for page_number in inserts {
        if doc.pages().is_empty(){return Err("New PDF has no pages".into())}
        let len=doc.pages().len() as usize;let at=page_number.saturating_sub(1).min(len);
        // insert_after 0 takes its size from doc[-1], the last page.
        let source=if at==0 {original_len-1} else {(at-1).min(len-1)};
        let page=doc.pages().get(source as i32)?;
        let size=pdfium_render::prelude::PdfPagePaperSize::new_custom(page.width(),page.height());drop(page);
        doc.pages_mut().create_page_at_index(size,at as i32)?;
    }
    doc.save_to_file(output)?;Ok(())
}

pub fn transfer_annotations(source_path:&Path,target_template_path:&Path,mapping_path:&Path,output_path:&Path,pdfium:&pdfium_render::prelude::Pdfium)->Result<TransferSummary,Box<dyn Error>> {
    if output_path.exists(){return Err("Output already exists; refusing to overwrite".into())}
    let source=Document::load(source_path)?; let mut target=Document::load(target_template_path)?; let mapping=parse_mapping(mapping_path)?;
    let source_pages=source.get_pages(); let target_pages=target.get_pages();
    let source_name=source_path.to_string_lossy();let target_name=target_template_path.to_string_lossy();
    let text_pages=(anchor::extract(pdfium,&source_name)?,anchor::extract(pdfium,&target_name)?);
    let mut copied=0usize;let mut relocated=0usize;let mut shared_objects=HashMap::new();
    for (page_num,source_id) in &source_pages {
        let page=source.get_object(*source_id)?.as_dict()?;
        let annots=match page.get(b"Annots"){Ok(obj)=>source.dereference(obj)?.1.as_array()?.clone(),Err(_)=>continue};
        if annots.is_empty(){continue}
        let target_num=*mapping.get(page_num).ok_or_else(||format!("Annotated source page {page_num} has no mapping"))?;
        let stamp_rects:Vec<_> = annots.iter().filter_map(|item| {
            let dict = source.dereference(item).ok()?.1.as_dict().ok()?;
            if dict.get(b"Subtype").ok()?.as_name().ok()? != b"Stamp" { return None; }
            rect(dict)
        }).collect();
        let stamp_dy = anchor::stamp_group_offset(&text_pages.0, &text_pages.1, *page_num, target_num, &stamp_rects);
        // Collect text-markup offsets before moving nearby typed notes. This
        // makes the result independent of the order of PDF annotation objects.
        let mut row_offsets:Vec<([f32;4],u32,f32,f32)>=Vec::new();
        for item in &annots {
            let (_,object)=source.dereference(item)?;
            let Ok(item_dict)=object.as_dict() else {continue};
            let subtype=item_dict.get(b"Subtype").ok().and_then(|v|v.as_name().ok()).unwrap_or(b"");
            if !matches!(subtype,b"Highlight"|b"Underline"|b"StrikeOut"|b"Squiggly") {continue}
            if let Some(r)=rect(item_dict) {
                if let Some((page,dx,dy))=anchor::locate(&text_pages.0,&text_pages.1,*page_num,target_num,r) {
                    if page==target_num && dx.abs()<=45. && dy.abs()<=100. {row_offsets.push((r,page,dx,dy));}
                }
            }
        }
        for annot in annots {
            let (id,obj)=source.dereference(&annot)?;let mut dict=obj.as_dict()?.clone();
            let subtype=dict.get(b"Subtype").ok().and_then(|v|v.as_name().ok()).unwrap_or(b"").to_vec();
            if subtype.as_slice()==b"Line" {
                let pieces=rect(&dict).map(|r|anchor::split_code_line(&text_pages.0,&text_pages.1,*page_num,target_num,r)).unwrap_or_default();
                if !pieces.is_empty() {
                    for (piece_page,line) in pieces {
                        let target_id=*target_pages.get(&piece_page).ok_or("Split line references nonexistent target page")?;
                        let mut part=dict.clone();part.set("L",Object::Array(line.into_iter().map(Object::Real).collect()));
                        part.set("Rect",Object::Array([line[0]-1.5,line[1]-1.5,line[2]+1.5,line[3]+1.5].into_iter().map(Object::Real).collect()));part.remove(b"AP");part.remove(b"P");
                        let new_id=target.new_object_id();let mut part=clone_object(&Object::Dictionary(part),&source,&mut target,&mut shared_objects)?.as_dict()?.clone();part.set("P",Object::Reference(target_id));target.objects.insert(new_id,Object::Dictionary(part));
                        let mut existing=match target.get_object(target_id)?.as_dict()?.get(b"Annots"){Ok(obj)=>target.dereference(obj)?.1.as_array()?.clone(),Err(_)=>Vec::new()};existing.push(Object::Reference(new_id));target.get_object_mut(target_id)?.as_dict_mut()?.set("Annots",Object::Array(existing));copied+=1;
                    }
                    relocated+=1;continue;
                }
            }
            if subtype.as_slice()==b"Square" {
                let pieces=rect(&dict).map(|r|anchor::split_table_rectangle(&text_pages.0,&text_pages.1,*page_num,target_num,r)).unwrap_or_default();
                if !pieces.is_empty() {
                    for (piece_page,box_rect) in pieces {
                        let target_id=*target_pages.get(&piece_page).ok_or("Split references nonexistent target page")?;
                        let mut part=dict.clone();part.set("Rect",Object::Array(box_rect.into_iter().map(Object::Real).collect()));part.remove(b"AP");part.remove(b"P");
                        let new_id=target.new_object_id();let mut part=clone_object(&Object::Dictionary(part),&source,&mut target,&mut shared_objects)?.as_dict()?.clone();part.set("P",Object::Reference(target_id));target.objects.insert(new_id,Object::Dictionary(part));
                        let mut existing=match target.get_object(target_id)?.as_dict()?.get(b"Annots"){Ok(obj)=>target.dereference(obj)?.1.as_array()?.clone(),Err(_)=>Vec::new()};existing.push(Object::Reference(new_id));target.get_object_mut(target_id)?.as_dict_mut()?.set("Annots",Object::Array(existing));copied+=1;
                    }
                    relocated+=1;continue;
                }
                // For smaller table/paragraph boxes, moving only dx/dy keeps
                // the old width and height.  Re-anchor both ends of the text
                // span so the box follows reflowed lines in the new edition.
                if let Some((actual_page,box_rect))=rect(&dict).and_then(|r|anchor::locate_box(&text_pages.0,&text_pages.1,*page_num,target_num,r)) {
                    let target_id=*target_pages.get(&actual_page).ok_or("Box references nonexistent target page")?;
                    dict.set("Rect",Object::Array(box_rect.into_iter().map(Object::Real).collect()));
                    dict.remove(b"AP");dict.remove(b"P");
                    let new_id=target.new_object_id();
                    let mut result=clone_object(&Object::Dictionary(dict),&source,&mut target,&mut shared_objects)?.as_dict()?.clone();
                    result.set("P",Object::Reference(target_id));target.objects.insert(new_id,Object::Dictionary(result));
                    let mut existing=match target.get_object(target_id)?.as_dict()?.get(b"Annots"){Ok(obj)=>target.dereference(obj)?.1.as_array()?.clone(),Err(_)=>Vec::new()};
                    existing.push(Object::Reference(new_id));target.get_object_mut(target_id)?.as_dict_mut()?.set("Annots",Object::Array(existing));
                    copied+=1;relocated+=1;continue;
                }
            }
            let can_align=matches!(subtype.as_slice(),b"Highlight"|b"Underline"|b"StrikeOut"|b"Squiggly"|b"FreeText"|b"Square"|b"Circle"|b"Line");
            let location=if subtype.as_slice()==b"Stamp" {
                stamp_dy.map(|dy|(target_num,0.,dy))
            } else if subtype.as_slice()==b"FreeText" {
                rect(&dict).and_then(|r|anchor::locate_code_row(&text_pages.0,&text_pages.1,*page_num,target_num,r).or_else(||same_row_offset(r,&row_offsets)).or_else(||anchor::locate_typed_note(&text_pages.0,&text_pages.1,*page_num,target_num,r)))
            } else if can_align {
                rect(&dict).and_then(|r|anchor::locate(&text_pages.0,&text_pages.1,*page_num,target_num,r))
            } else {None};
            let actual_page=location.map_or(target_num,|v|v.0);let target_id=*target_pages.get(&actual_page).ok_or("Mapping references nonexistent target page")?;
            if let Some((located_page,dx,dy))=location{if located_page!=target_num||dx.abs()>0.01||dy.abs()>0.01{for key in [b"Rect".as_slice(),b"QuadPoints",b"Vertices",b"L",b"InkList"]{if let Ok(value)=dict.get_mut(key){move_points(value,dx,dy)}}if matches!(subtype.as_slice(),b"Highlight"|b"Underline"|b"StrikeOut"|b"Squiggly"|b"Line"|b"FreeText"){dict.remove(b"AP");}relocated+=1;}}
            dict.remove(b"P");let new_id=target.new_object_id();if let Some(old_id)=id{shared_objects.insert(old_id,new_id);}
            let mut result=clone_object(&Object::Dictionary(dict),&source,&mut target,&mut shared_objects)?.as_dict()?.clone();result.set("P",Object::Reference(target_id));target.objects.insert(new_id,Object::Dictionary(result));
            let mut existing=match target.get_object(target_id)?.as_dict()?.get(b"Annots"){Ok(obj)=>target.dereference(obj)?.1.as_array()?.clone(),Err(_)=>Vec::new()};existing.push(Object::Reference(new_id));target.get_object_mut(target_id)?.as_dict_mut()?.set("Annots",Object::Array(existing));copied+=1;
        }
    }
    target.save(output_path)?;Ok(TransferSummary{copied,relocated})
}
