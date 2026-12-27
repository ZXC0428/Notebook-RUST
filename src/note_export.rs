//! Draws the editor's notes into a copy of the PDF, like `save()` in Notebook-Flask's
//! `modules/annotation_edit.py`. Coordinates are those of the displayed page.
use base64::{engine::general_purpose::STANDARD, Engine};
use mupdf::{
    color::AnnotationColor,
    pdf::{AnnotationFlags, PdfAnnotationType, PdfDocument, PdfObject, PdfPage, PdfWriteOptions},
    shape::{PdfColor, Shape, TextOptions},
    Buffer, CjkFontOrdering, Font, Image, Point, Quad, Rect,
};
use serde_json::Value;

type Rgb = (f32, f32, f32);

fn number(object: &Value, key: &str, default: f32) -> f32 {
    object[key].as_f64().map(|n| n as f32).filter(|n| n.is_finite()).unwrap_or(default)
}

fn text<'a>(object: &'a Value, key: &str) -> &'a str { object[key].as_str().unwrap_or("") }

/// Yellow when the colour is missing or not understood, like Notebook-Flask.
fn parse_color(color: &str) -> Rgb {
    const YELLOW: Rgb = (1.0, 1.0, 0.0);
    if let Some(hex) = color.strip_prefix('#') {
        if hex.len() != 6 { return YELLOW; }
        let Ok(value) = u32::from_str_radix(hex, 16) else { return YELLOW };
        let part = |shift: u32| ((value >> shift) & 255) as f32 / 255.0;
        return (part(16), part(8), part(0));
    }
    if !color.starts_with("rgb") { return YELLOW; }
    let parts: Vec<f32> = color.split(|c: char| !c.is_ascii_digit() && c != '.').filter_map(|n| n.parse().ok()).collect();
    if parts.len() < 3 { return YELLOW; }
    let part = |i: usize| (parts[i] / 255.0).clamp(0.0, 1.0);
    (part(0), part(1), part(2))
}

fn color_or(object: &Value, key: &str, default: &str) -> AnnotationColor {
    let (red, green, blue) = parse_color(object[key].as_str().unwrap_or(default));
    AnnotationColor::Rgb { red, green, blue }
}

/// The bytes of a `data:image/...;base64,` address.
fn data_url(address: &str) -> Result<Vec<u8>, String> {
    let (_, data) = address.split_once(',').ok_or("圖片資料不正確")?;
    STANDARD.decode(data.trim()).map_err(|_| "圖片資料不正確".to_owned())
}

struct Exporter { doc: PdfDocument }

impl Exporter {
    fn sticky(&mut self, page: &mut PdfPage, object: &Value) -> Result<(), String> {
        let image = object["noteImage"].as_str().filter(|s| !s.is_empty()).map(data_url).transpose()?;
        let kind = if image.is_some() { PdfAnnotationType::FileAttachment } else { PdfAnnotationType::Text };
        let note = text(object, "noteText");
        self.add_sticky(page, kind, image, Point::new(number(object, "left", 0.0), number(object, "top", 0.0)), note).map_err(|e| e.to_string())
    }

    fn add_sticky(&mut self, page: &mut PdfPage, kind: PdfAnnotationType, image: Option<Vec<u8>>, at: Point, note: &str) -> Result<(), mupdf::Error> {
        let mut annot = page.create_annotation(kind)?;
        let size = annot.rect()?;
        annot.set_rect(Rect::new(at.x, at.y, at.x + size.width(), at.y + size.height()))?;
        annot.set_contents(note)?;
        if let Some(image) = image {
            let file = self.attached_file("anno.png", &image)?;
            annot.object().dict_put("FS", file)?;
            annot.set_flags(AnnotationFlags::IS_PRINT)?;
            annot.set_icon_name("Tag")?;
            annot.set_color(AnnotationColor::Rgb { red: 1.0, green: 0.6, blue: 0.2 })?;
            annot.set_author("附件")?;
        } else {
            annot.set_color(AnnotationColor::Rgb { red: 1.0, green: 0.9, blue: 0.2 })?;
            annot.set_author("筆記")?;
        }
        Ok(())
    }

    fn attached_file(&mut self, name: &str, bytes: &[u8]) -> Result<PdfObject, mupdf::Error> {
        let doc = &mut self.doc;
        let mut params = doc.new_dict()?;
        params.dict_put("Size", doc.new_int(bytes.len() as i32)?)?;
        let mut header = doc.new_dict()?;
        header.dict_put("Type", doc.new_name("EmbeddedFile")?)?;
        header.dict_put("Params", params)?;
        let stream = doc.add_stream(&Buffer::from_bytes(bytes)?, Some(&header), false)?;
        let mut files = doc.new_dict()?;
        files.dict_put("F", stream)?;
        let mut file = doc.new_dict()?;
        file.dict_put("Type", doc.new_name("Filespec")?)?;
        for key in ["F", "UF", "Desc"] { file.dict_put(key, doc.new_string(name)?)?; }
        file.dict_put("EF", files)?;
        doc.add_object(&file)
    }

    fn write_text(&mut self, page: &mut PdfPage, object: &Value) -> Result<(), String> {
        let content = text(object, "text");
        if content.is_empty() { return Ok(()); }
        // Not embedded, like PyMuPDF's "china-ss": viewers show their own Chinese font and the file stays small.
        crate::pymu::install_cjk_font();
        let face = Font::new_cjk(CjkFontOrdering::AdobeGb).map_err(|e| e.to_string())?;
        let height = face.ascender() - face.descender();
        let lineheight = if height <= 1.0 { 1.2 } else { height };
        // Ready-made UTF-16 codes, which that font expects also for characters such as emoji.
        let codes: Vec<String> = content.lines().map(|line| format!("[<{}>]", line.encode_utf16().map(|u| format!("{u:04x}")).collect::<String>())).collect();
        let size = number(object, "fontSize", 20.0);
        let (red, green, blue) = parse_color(object["fill"].as_str().unwrap_or("#000000"));
        let options = TextOptions {
            fontsize: size, fontname: "china-s".into(), simple: false,
            color: Some(PdfColor::rgb(red, green, blue)), lineheight,
            // Upright on pages that are displayed turned.
            rotate: page.rotation().map_err(|e| e.to_string())?, ..Default::default()
        };
        let at = Point::new(number(object, "left", 0.0), number(object, "top", 0.0) + size);
        let mut shape = Shape::new(page).map_err(|e| e.to_string())?;
        shape.insert_text(at, &codes.join("\n"), &options).map_err(|e| e.to_string())?;
        shape.commit(&mut self.doc, true).map_err(|e| e.to_string())
    }

    fn picture(&mut self, page: &mut PdfPage, object: &Value) -> Result<(), String> {
        let bytes = data_url(text(object, "src"))?;
        let image = Image::from_bytes(&bytes).map_err(|_| "有一張圖片無法讀取")?;
        let (left, top) = (number(object, "left", 0.0), number(object, "top", 0.0));
        let width = number(object, "width", 0.0) * number(object, "scaleX", 1.0);
        let height = number(object, "height", 0.0) * number(object, "scaleY", 1.0);
        if width <= 0.0 || height <= 0.0 { return Ok(()); }
        self.place_image(page, &image, Rect::new(left, top, left + width, top + height)).map_err(|e| e.to_string())
    }

    fn place_image(&mut self, page: &mut PdfPage, image: &Image, area: Rect) -> Result<(), mupdf::Error> {
        // PDF images fill the unit square upwards from its lower left corner.
        let to_pdf = page.ctm()?.invert().ok_or(mupdf::Error::NonInvertibleMatrix)?;
        let corner = |x, y| Point::new(x, y).transform(&to_pdf);
        let (origin, right, up) = (corner(area.x0, area.y1), corner(area.x1, area.y1), corner(area.x0, area.y0));
        let object = self.doc.add_image(image)?;
        let mut resources = page.resources()?;
        let mut images = match resources.get_dict("XObject")? {
            Some(images) if images.is_dict()? => images,
            _ => { resources.dict_put("XObject", self.doc.new_dict()?)?; resources.get_dict("XObject")?.expect("just added") }
        };
        let name = format!("NoteImg{}", object.as_indirect()?);
        images.dict_put(name.as_str(), object)?;
        page.wrap_contents(&mut self.doc)?;
        let content = format!("q\n{} {} {} {} {} {} cm\n/{name} Do\nQ\n",
            right.x - origin.x, right.y - origin.y, up.x - origin.x, up.y - origin.y, origin.x, origin.y);
        page.insert_contents(&mut self.doc, content.as_bytes(), true)?;
        Ok(())
    }

    fn draw(&mut self, page: &mut PdfPage, object: &Value) -> Result<(), String> {
        let kind = text(object, "data_type");
        let shape = text(object, "type");
        let fail = |e: mupdf::Error| e.to_string();
        let (left, top) = (number(object, "left", 0.0), number(object, "top", 0.0));
        let (width, height) = (number(object, "width", 0.0), number(object, "height", 0.0));
        if kind == "sticky" { return self.sticky(page, object); }
        match shape {
            "i-text" | "text" | "textbox" => return self.write_text(page, object),
            "image" => return self.picture(page, object),
            "path" => {
                let points: Vec<Point> = object["abs_points"].as_array().into_iter().flatten()
                    .filter_map(|p| Some(Point::new(p[0].as_f64()? as f32, p[1].as_f64()? as f32))).collect();
                if points.len() < 2 { return Ok(()); }
                let mut annot = page.add_polyline_annotation(points).map_err(fail)?;
                annot.set_color(color_or(object, "stroke", "#ffff00")).map_err(fail)?;
                annot.set_opacity(0.5).map_err(fail)?;
                return annot.set_border_width(number(object, "strokeWidth", 1.0) * number(object, "scaleX", 1.0)).map_err(fail);
            }
            _ => {}
        }
        if kind == "highlight" {
            let page_area = page.bounds().map_err(fail)?;
            let area = Rect::new(left.max(page_area.x0), top.max(page_area.y0), (left + width).min(page_area.x1), (top + height).min(page_area.y1));
            if width <= 0.0 || height <= 0.0 || area.x0 >= area.x1 || area.y0 >= area.y1 { return Ok(()); }
            let mut annot = page.add_highlight_annotation(Quad::from(area)).map_err(fail)?;
            annot.set_color(color_or(object, "fill", "#ffff00")).map_err(fail)?;
            annot.set_opacity(0.5).map_err(fail)?;
        } else if kind == "underline" && width > 0.0 {
            let y = top + height / 2.0;
            let mut annot = page.add_line_annotation(Point::new(left, y), Point::new(left + width, y)).map_err(fail)?;
            annot.set_color(color_or(object, "fill", "#000000")).map_err(fail)?;
            annot.set_border_width(number(object, "height", 2.0)).map_err(fail)?;
        }
        Ok(())
    }
}

/// `notes` maps zero-based page numbers to the editor's objects.
pub fn export(pdf: &[u8], notes: &Value) -> Result<Vec<u8>, String> {
    let doc = PdfDocument::from_bytes(pdf).map_err(|e| e.to_string())?;
    let count = doc.page_count().map_err(|e| e.to_string())? as usize;
    let mut exporter = Exporter { doc };
    for (key, objects) in notes.as_object().ok_or("筆記格式不正確")? {
        let index: usize = key.parse().map_err(|_| "筆記頁碼無效")?;
        if index >= count { continue; }
        let mut page = exporter.doc.load_pdf_page(index as i32).map_err(|e| e.to_string())?;
        for object in objects.as_array().into_iter().flatten() {
            exporter.draw(&mut page, object).map_err(|e| format!("第 {} 頁：{e}", index + 1))?;
        }
        page.update().map_err(|e| e.to_string())?;
    }
    let mut options = PdfWriteOptions::default();
    options.set_compress(true);
    let mut output = Vec::new();
    exporter.doc.write_to_with_options(&mut output, options).map_err(|e| e.to_string())?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn blank() -> Vec<u8> {
        let mut doc = PdfDocument::new();
        doc.new_page(mupdf::Size::A4).unwrap();
        let mut bytes = Vec::new();
        doc.write_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn colours_are_read_like_flask() {
        assert_eq!(parse_color("#ff0000"), (1.0, 0.0, 0.0));
        assert_eq!(parse_color("rgba(255,0,255,0.6)"), (1.0, 0.0, 1.0));
        assert_eq!(parse_color("red"), (1.0, 1.0, 0.0));
    }

    #[test]
    fn notes_become_annotations_and_pages_past_the_end_are_skipped() {
        let notes = json!({"0": [
            {"type": "group", "data_type": "sticky", "left": 50, "top": 50, "noteText": "便籤"},
            {"type": "rect", "data_type": "highlight", "left": 50, "top": 100, "width": 900, "height": 12, "fill": "rgba(255,255,0,0.5)"},
            {"type": "rect", "data_type": "underline", "left": 50, "top": 150, "width": 100, "height": 2, "fill": "#ff0000"},
            {"type": "path", "abs_points": [[10, 10], [20, 30]], "stroke": "rgba(0,0,255,0.6)", "strokeWidth": 3},
            {"type": "path", "abs_points": [[10, 10]]}
        ], "7": [{"type": "rect", "data_type": "highlight", "left": 1, "top": 1, "width": 9, "height": 9}]});
        let result = PdfDocument::from_bytes(&export(&blank(), &notes).unwrap()).unwrap();
        let page = result.load_pdf_page(0).unwrap();
        let kinds: Vec<_> = page.annotations().map(|a| a.r#type().unwrap()).collect();
        assert_eq!(kinds, [PdfAnnotationType::Text, PdfAnnotationType::Highlight, PdfAnnotationType::Line, PdfAnnotationType::PolyLine]);
        assert_eq!(page.annotations().next().unwrap().contents().unwrap(), Some("便籤"));
    }

    #[test]
    fn written_text_can_be_read_back_and_keeps_the_file_small() {
        let bytes = export(&blank(), &json!({"0": [{"type": "i-text", "left": 50, "top": 50, "text": "中文 😀 ok\n第二行"}]})).unwrap();
        assert!(bytes.len() < 100_000);
        let file = std::env::temp_dir().join(format!("note-export-{}.pdf", uuid::Uuid::new_v4()));
        std::fs::write(&file, &bytes).unwrap();
        let text = crate::pymu::PyDoc::open(&file).unwrap().text(0).to_owned();
        std::fs::remove_file(file).unwrap();
        assert!(text.contains("中文") && text.contains("ok") && text.contains("第二行"), "{text}");
    }

    #[test]
    fn text_is_upright_and_in_place_on_turned_pages() {
        for turn in [0, 90, 180, 270] {
            let mut doc = PdfDocument::new();
            doc.new_page(mupdf::Size::A4).unwrap().set_rotation(turn).unwrap();
            let mut bytes = Vec::new();
            doc.write_to(&mut bytes).unwrap();
            let bytes = export(&bytes, &json!({"0": [{"type": "i-text", "left": 80, "top": 120, "fontSize": 24, "text": "中文筆記"}]})).unwrap();
            let file = std::env::temp_dir().join(format!("note-export-{}.pdf", uuid::Uuid::new_v4()));
            std::fs::write(&file, &bytes).unwrap();
            let doc = crate::pymu::PyDoc::open(&file).unwrap();
            let area = doc.words(0)[0].r;
            drop(doc);
            std::fs::remove_file(file).unwrap();
            assert!((area.x0 - 80.0).abs() < 2.0 && (area.x1 - 176.0).abs() < 2.0 && area.y0 > 110.0 && area.y1 < 160.0, "{turn}: {area:?}");
        }
    }

    #[test]
    fn a_broken_picture_is_reported_with_its_page() {
        let error = export(&blank(), &json!({"0": [{"type": "image", "src": "data:image/png;base64,AAAA", "width": 5, "height": 5}]})).unwrap_err();
        assert!(error.starts_with("第 1 頁"), "{error}");
    }
}
