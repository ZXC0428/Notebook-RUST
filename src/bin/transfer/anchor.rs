use pdfium_render::prelude::*;
use std::error::Error;

#[derive(Clone, Debug)]
struct Glyph { c: char, x: f32, y: f32 }
pub struct TextPages(Vec<Vec<Glyph>>);

/// Move a group of stamps down only when new text has occupied their formerly
/// blank area and there is enough empty space for the entire group.
pub fn stamp_group_offset(old: &TextPages, new: &TextPages, old_page: u32, new_page: u32, rects: &[[f32;4]]) -> Option<f32> {
    if rects.is_empty() { return None; }
    let source = old.0.get(old_page.checked_sub(1)? as usize)?;
    let target = new.0.get(new_page.checked_sub(1)? as usize)?;
    let hits = |glyphs: &[Glyph], dy: f32| glyphs.iter().filter(|g| rects.iter().any(|r|
        g.x >= r[0] && g.x <= r[2] && g.y >= r[1] + dy && g.y <= r[3] + dy
    )).take(3).count();
    if hits(source, 0.) > 2 || hits(target, 0.) <= 2 { return None; }
    let bottom = rects.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
    let mut distance = 2.;
    while distance <= bottom - 15. {
        if hits(target, -distance) == 0 { return Some(-distance); }
        distance += 2.;
    }
    None
}

pub fn extract(pdfium: &Pdfium, filename: &str) -> Result<TextPages, Box<dyn Error>> {
    let doc = pdfium.load_pdf_from_file(filename, None)?;
    eprintln!("PDF opened: {} pages", doc.pages().len());
    let mut pages = Vec::new();
    for page in doc.pages().iter() {
        if pages.len()%50==0 { eprintln!("Text extraction page {}", pages.len()+1); }
        let text = page.text()?;
        if pages.is_empty() { eprintln!("Text handle opened"); }
        let mut glyphs = Vec::new();
        if pages.is_empty() { eprintln!("Text character count: {}", text.chars().len()); }
        for ch in text.chars().iter() {
            if let (Some(c), Ok(rect)) = (ch.unicode_char(), ch.loose_bounds()) {
                if !c.is_whitespace() && !c.is_control() {
                    glyphs.push(Glyph { c, x: rect.left().value, y: rect.bottom().value });
                }
            }
        }
        pages.push(glyphs);
    }
    Ok(TextPages(pages))
}

/// Find an exact text anchor near the annotation, then locate it near the mapped page.
/// Returns None if no sufficiently long match exists; no file-specific rules are used.
pub fn locate(old: &TextPages, new: &TextPages, old_page: u32, mapped_page: u32, rect: [f32;4]) -> Option<(u32,f32,f32)> {
    let source = old.0.get(old_page.checked_sub(1)? as usize)?;
    let center = ((rect[0]+rect[2])/2., (rect[1]+rect[3])/2.);
    let mut inside: Vec<usize> = source.iter().enumerate().filter(|(_,g)| g.x >= rect[0]-2. && g.x <= rect[2]+2. && g.y >= rect[1]-3. && g.y <= rect[3]+3.).map(|(i,_)| i).collect();
    if inside.len() < 4 {
        let (idx, glyph) = source.iter().enumerate().min_by(|(_,a),(_,b)| {
            let distance = |g: &Glyph| ((g.x-center.0).powi(2) + (g.y-center.1).powi(2)).sqrt();
            distance(a).total_cmp(&distance(b))
        })?;
        if ((glyph.x-center.0).powi(2)+(glyph.y-center.1).powi(2)).sqrt() > 80. { return None; }
        inside = (idx.saturating_sub(4)..(idx+8).min(source.len())).collect();
    }
    // Use the first contiguous run, preventing unrelated text from being concatenated.
    let start = *inside.first()?;
    let end = inside.iter().copied().take_while(|i| *i < start+24).last()? + 1;
    let sample = &source[start..end];
    for size in [16,12,8,6,4] {
        if sample.len() < size { continue; }
        let key: Vec<char> = sample[..size].iter().map(|g|g.c).collect();
        let mut best: Option<(f32,u32,f32,f32)> = None;
        // Search a small neighborhood around the page mapping. The legacy
        // migration can place an annotation one or two pages away when the
        // target edition inserts or removes pages near a section boundary.
        let first = mapped_page.saturating_sub(4).max(1);
        let last = mapped_page.saturating_add(4).min(new.0.len() as u32);
        for p in first..=last {
            let chars = &new.0[(p-1) as usize];
            for window in chars.windows(size) {
                if !window.iter().map(|g|g.c).eq(key.iter().copied()) { continue; }
                let dx=window[0].x-sample[0].x; let dy=window[0].y-sample[0].y;
                let score=(p as i32-mapped_page as i32).unsigned_abs() as f32*500. + (dx*dx+dy*dy).sqrt();
                if best.as_ref().is_none_or(|v| score<v.0) { best=Some((score,p,dx,dy)); }
            }
        }
        if let Some((_,p,dx,dy))=best { return Some((p,dx,dy)); }
    }
    None
}

/// Locate the complete text span covered by a rectangular annotation.  The
/// older offset-only path preserved the old width and height, which is wrong
/// when a paragraph or table row is reflowed in the new edition.  This helper
/// anchors both ends of the source span and returns a newly-sized rectangle.
pub fn locate_box(old: &TextPages, new: &TextPages, old_page: u32, mapped_page: u32, rect: [f32;4]) -> Option<(u32,[f32;4])> {
    let source = old.0.get(old_page.checked_sub(1)? as usize)?;
    let center = ((rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5);
    let inside: Vec<usize> = source.iter().enumerate()
        .filter(|(_, g)| g.x >= rect[0] - 2. && g.x <= rect[2] + 2. && g.y >= rect[1] - 3. && g.y <= rect[3] + 3.)
        .map(|(i, _)| i)
        .collect();
    if inside.len() < 8 { return None; }
    let start = *inside.first()?;
    let end = *inside.last()?;
    let prefix_len = inside.len().min(12);
    let suffix_len = inside.len().min(12);
    let prefix: Vec<char> = inside[..prefix_len].iter().map(|i| source[*i].c).collect();
    let suffix: Vec<char> = inside[inside.len() - suffix_len..].iter().map(|i| source[*i].c).collect();
    let first_page = mapped_page.saturating_sub(4).max(1);
    let last_page = mapped_page.saturating_add(4).min(new.0.len() as u32);
    let mut best: Option<(f32, u32, usize, usize)> = None;
    for page in first_page..=last_page {
        let glyphs = &new.0[(page - 1) as usize];
        let starts: Vec<usize> = glyphs.windows(prefix.len()).enumerate()
            .filter_map(|(i, w)| w.iter().map(|g| g.c).eq(prefix.iter().copied()).then_some(i))
            .collect();
        let ends: Vec<usize> = glyphs.windows(suffix.len()).enumerate()
            .filter_map(|(i, w)| w.iter().map(|g| g.c).eq(suffix.iter().copied()).then_some(i))
            .collect();
        for start_hit in starts {
            let Some(&end_hit) = ends.iter().filter(|&&i| i >= start_hit && i - start_hit < 1200).min() else { continue; };
            let first = &glyphs[start_hit..start_hit + prefix.len()];
            let distance = (page as i32 - mapped_page as i32).unsigned_abs() as f32 * 500.
                + ((first[0].x - source[start].x).powi(2) + (first[0].y - source[start].y).powi(2)).sqrt();
            if best.as_ref().is_none_or(|b| distance < b.0) {
                best = Some((distance, page, start_hit, end_hit + suffix.len()));
            }
        }
    }
    let (_, page, first, last) = best?;
    let glyphs = &new.0[(page - 1) as usize][first..last];
    let min_x = glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
    let max_x = glyphs.iter().map(|g| g.x).fold(f32::NEG_INFINITY, f32::max);
    let min_y = glyphs.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let max_y = glyphs.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() { return None; }
    let width = (rect[2] - rect[0]).max(4.);
    let height = (rect[3] - rect[1]).max(4.);
    let pad_x = 3.0_f32.min(width * 0.15);
    let pad_y = 3.0_f32.min(height * 0.20);
    let new_rect = [min_x - pad_x, min_y - pad_y, (max_x + pad_x).max(min_x + width * 0.25), (max_y + pad_y).max(min_y + height * 0.25)];
    let _ = center; // retained in the signature's geometry rationale above
    Some((page, new_rect))
}



/// Match multiple nearby pieces of document text before moving a typed note.
/// A single repeated word is not sufficient evidence for a displacement.
pub fn locate_typed_note(old: &TextPages, new: &TextPages, old_page: u32, mapped_page: u32, rect: [f32;4]) -> Option<(u32,f32,f32)> {
    let source=old.0.get(old_page.checked_sub(1)? as usize)?;
    let target=new.0.get(mapped_page.checked_sub(1)? as usize)?;
    let cx=(rect[0]+rect[2])*0.5; let cy=(rect[1]+rect[3])*0.5;
    let mut candidates:Vec<(f32,f32,f32)>=Vec::new();
    for chunk in source.windows(8) {
        let g=&chunk[0];
        let distance=((g.x-cx).powi(2)+(g.y-cy).powi(2)).sqrt();
        if distance>130.0 || chunk.iter().any(|v|(v.y-g.y).abs()>8.0) {continue}
        let mut best:Option<(f32,f32,f32)>=None;
        for hit in target.windows(8) {
            if !hit.iter().map(|v|v.c).eq(chunk.iter().map(|v|v.c)) {continue}
            let dx=hit[0].x-g.x; let dy=hit[0].y-g.y;
            if dx.abs()>45.0 || dy.abs()>100.0 {continue}
            let score=dx.abs()+dy.abs();
            if best.as_ref().is_none_or(|x|score<x.0) {best=Some((score,dx,dy));}
        }
        if let Some((_,dx,dy))=best {candidates.push((distance,dx,dy));}
    }
    candidates.sort_by(|a,b|a.0.total_cmp(&b.0));
    candidates.truncate(24);
    let mut best:Vec<(f32,f32)>=Vec::new();
    for (_,x,y) in &candidates {
        let matches:Vec<_>=candidates.iter().filter(|(_,a,b)|(a-x).abs()<=4.0&&(b-y).abs()<=4.0).map(|(_,a,b)|(*a,*b)).collect();
        if matches.len()>best.len(){best=matches;}
    }
    if best.len()<2 {return None}
    let mut xs:Vec<_>=best.iter().map(|p|p.0).collect();let mut ys:Vec<_>=best.iter().map(|p|p.1).collect();
    xs.sort_by(f32::total_cmp);ys.sort_by(f32::total_cmp);
    Some((mapped_page,xs[xs.len()/2],ys[ys.len()/2]))
}


#[derive(Clone)]
struct CodeMark { code: [char;3], x:f32, y:f32 }
fn codes(page:&[Glyph])->Vec<CodeMark> {
    let mut out=Vec::new();
    for i in 0..page.len().saturating_sub(2) {
        let v=&page[i..i+3];
        if !v.iter().all(|g|g.c.is_ascii_digit()) || v.iter().any(|g|(g.y-v[0].y).abs()>3.0) {continue}
        if i>0 && page[i-1].c.is_ascii_digit() && (page[i-1].y-v[0].y).abs()<3.0 && (page[i-1].x-v[0].x).abs()<16.0 {continue}
        if page.get(i+3).is_some_and(|g|g.c.is_ascii_digit() && (g.y-v[0].y).abs()<3.0 && (g.x-v[2].x).abs()<16.0) {continue}
        out.push(CodeMark{code:[v[0].c,v[1].c,v[2].c],x:v[0].x,y:v[0].y});
    }
    out
}
/// Split a large rectangle around table codes when its rows moved onto adjacent pages.
pub fn split_table_rectangle(old:&TextPages,new:&TextPages,old_page:u32,mapped_page:u32,rect:[f32;4])->Vec<(u32,[f32;4])> {
    if rect[2]-rect[0]<200. || rect[3]-rect[1]<100. {return vec![]}
    let Some(source)=old.0.get(old_page.saturating_sub(1) as usize) else{return vec![]};
    let mut source:Vec<_>=codes(source).into_iter().filter(|c|c.x>=rect[0]-2. && c.x<=rect[0]+(rect[2]-rect[0])*0.3 && c.y>=rect[1]-2. && c.y<=rect[3]+2.).collect();
    if source.len()<4{return vec![]}
    let minx=source.iter().map(|c|c.x).fold(f32::INFINITY,f32::min);
    source.retain(|c|(c.x-minx).abs()<=12.);
    source.sort_by(|a,b|b.y.total_cmp(&a.y));
    if source.len()<4{return vec![]}
    let mut groups:Vec<(u32,Vec<(CodeMark,CodeMark)>)>=Vec::new();
    for code in &source {
        let mut best:Option<(u32,CodeMark,f32)>=None;
        for page in mapped_page.saturating_sub(3).max(1)..=mapped_page.saturating_add(3).min(new.0.len() as u32) {
            for found in codes(&new.0[(page-1) as usize]).into_iter().filter(|v|v.code==code.code && (v.x-code.x).abs()<70.) {
                let score=(page as i32-mapped_page as i32).unsigned_abs() as f32*1000. + (found.y-code.y).abs();
                if best.as_ref().is_none_or(|v|score<v.2){best=Some((page,found,score));}
            }
        }
        if let Some((page,found,_))=best {
            if groups.last().is_none_or(|g|g.0!=page){groups.push((page,Vec::new()));}
            groups.last_mut().unwrap().1.push((code.clone(),found));
        }
    }
    if groups.len()<2 || groups.len()>3 || groups.iter().any(|g|g.1.len()<2) || groups.windows(2).any(|w|w[0].0>=w[1].0){return vec![]}
    groups.into_iter().map(|(page,items)|{
        let mut offsets:Vec<f32>=items.iter().map(|(a,b)|b.x-a.x).collect();offsets.sort_by(f32::total_cmp);let dx=offsets[offsets.len()/2];
        let top=items.iter().map(|(_,b)|b.y).fold(f32::NEG_INFINITY,f32::max)+12.;
        let bottom=items.iter().map(|(_,b)|b.y).fold(f32::INFINITY,f32::min)-18.;
        (page,[rect[0]+dx,bottom,rect[2]+dx,top])
    }).collect()
}


/// Align a long vertical line to nearby three-digit table rows.
pub fn split_code_line(old:&TextPages,new:&TextPages,old_page:u32,mapped_page:u32,rect:[f32;4])->Vec<(u32,[f32;4])> {
    if rect[3]-rect[1]<60. || rect[2]-rect[0]>20. {return vec![]}
    let Some(source)=old.0.get(old_page.saturating_sub(1) as usize) else{return vec![]};
    let line_x=(rect[0]+rect[2])*0.5;
    let mut source:Vec<_>=codes(source).into_iter().filter(|c|c.y>=rect[1]-3. && c.y<=rect[3]+3. && (c.x-line_x).abs()<=18.).collect();
    source.sort_by(|a,b|b.y.total_cmp(&a.y));
    if source.len()<3{return vec![]}
    let mut grouped:std::collections::BTreeMap<u32,Vec<(CodeMark,CodeMark)>>=std::collections::BTreeMap::new();
    for code in &source {
        let mut best:Option<(u32,CodeMark,f32)>=None;
        for page in mapped_page.saturating_sub(3).max(1)..=mapped_page.saturating_add(3).min(new.0.len() as u32) {
            for found in codes(&new.0[(page-1) as usize]).into_iter().filter(|v|v.code==code.code && (v.x-code.x).abs()<70.) {
                let score=(page as i32-mapped_page as i32).unsigned_abs() as f32*1000. +(found.y-code.y).abs();
                if best.as_ref().is_none_or(|v|score<v.2){best=Some((page,found,score));}
            }
        }
        if let Some((page,found,_))=best {grouped.entry(page).or_default().push((code.clone(),found));}
    }
    if grouped.is_empty() || grouped.len()>3 || grouped.values().any(|g|g.len()<2){return vec![]}
    grouped.into_iter().map(|(page,items)|{
        let mut xs:Vec<f32>=items.iter().map(|(a,b)|line_x-a.x+b.x).collect();xs.sort_by(f32::total_cmp);let x=xs[xs.len()/2];
        let top=items.iter().map(|(_,b)|b.y).fold(f32::NEG_INFINITY,f32::max)+8.;
        let bottom=items.iter().map(|(_,b)|b.y).fold(f32::INFINITY,f32::min)-4.;
        (page,[x,bottom,x,top])
    }).collect()
}


/// Keep a typed note beside the same table code when its row moves.
pub fn locate_code_row(old:&TextPages,new:&TextPages,old_page:u32,mapped_page:u32,rect:[f32;4])->Option<(u32,f32,f32)> {
    let source=old.0.get(old_page.checked_sub(1)? as usize)?;
    let target=new.0.get(mapped_page.checked_sub(1)? as usize)?;
    let cy=(rect[1]+rect[3])*0.5;
    let source_codes=codes(source);
    let src=source_codes.iter().filter(|c|c.x<=rect[0]+20. && c.x<180. && c.y>=rect[1]-10. && c.y<=rect[3]+10.)
        .min_by(|a,b|(a.y-cy).abs().total_cmp(&(b.y-cy).abs()))?;
    let target_codes=codes(target);
    let dst=target_codes.iter().filter(|c|c.code==src.code && (c.x-src.x).abs()<70.)
        .min_by(|a,b|(a.y-src.y).abs().total_cmp(&(b.y-src.y).abs()))?;
    let dx=dst.x-src.x;let dy=dst.y-src.y;
    if dx.abs()>45. || dy.abs()>100. {return None}
    Some((mapped_page,dx,dy))
}


#[cfg(test)]
mod tests {
    use super::*;
    fn code(text:&str,x:f32,y:f32)->Vec<Glyph>{text.chars().enumerate().map(|(i,c)|Glyph{c,x:x+i as f32*5.,y}).collect()}
    #[test]
    fn typed_note_tracks_same_code_row() {
        let old=TextPages(vec![code("510",50.,400.)]);
        let new=TextPages(vec![code("510",53.,420.)]);
        let loc=locate_code_row(&old,&new,1,1,[80.,395.,120.,405.]).unwrap();
        assert_eq!(loc,(1,3.,20.));
    }
    #[test]
    fn typed_note_rejects_missing_code_and_large_displacement() {
        let old=TextPages(vec![code("510",50.,400.)]);
        let missing=TextPages(vec![code("511",50.,400.)]);
        let far=TextPages(vec![code("510",50.,550.)]);
        assert!(locate_code_row(&old,&missing,1,1,[80.,395.,120.,405.]).is_none());
        assert!(locate_code_row(&old,&far,1,1,[80.,395.,120.,405.]).is_none());
    }
    #[test]
    fn stamps_move_together_only_when_new_text_obstructs_blank_area() {
        let old = TextPages(vec![vec![]]);
        let target = TextPages(vec![vec![Glyph{c:'a',x:20.,y:110.}, Glyph{c:'b',x:25.,y:110.}, Glyph{c:'c',x:30.,y:110.}]]);
        let rects = [[10.,100.,40.,140.], [50.,100.,80.,140.]];
        assert_eq!(stamp_group_offset(&old, &target, 1, 1, &rects), Some(-32.));
        assert_eq!(stamp_group_offset(&target, &target, 1, 1, &rects), None);
    }
}

