//! Why a comparison failed, in words for the people who use the site.
//! Notebook-Flask has the same rules in `modules/mapping/failure.py`.

use std::path::Path;

const UNEXPECTED: &str = "程式處理這兩份 PDF 時發生未預期的錯誤，請把下面的錯誤訊息提供給資訊人員。";

/// Find the usual problems before the comparison starts.
pub fn check_pdf(label: &str, path: &Path) -> Result<(), String> {
    if !path.is_file() { return Err(format!("找不到{label} PDF 檔案，請到「文件版本」重新上傳這份文件。")); }
    let unreadable = |error: mupdf::Error| format!("{label} PDF 無法開啟，檔案可能已損壞，請重新上傳。\n{error}");
    let document = mupdf::Document::open(&path.to_string_lossy().into_owned()).map_err(unreadable)?;
    if document.needs_password().map_err(unreadable)? { return Err(format!("{label} PDF 有密碼保護，請移除密碼後重新上傳。")); }
    if document.page_count().map_err(unreadable)? == 0 { return Err(format!("{label} PDF 沒有任何頁面，請重新上傳。")); }
    Ok(())
}

/// The reason to show, and the technical message below it.
/// A message written for people starts with Chinese; its technical part follows on the next lines.
pub fn explain(message: &str) -> (String, String) {
    let message = message.trim();
    if message == "Interrupted too often" { return ("比對途中網站關閉或重新啟動太多次，請重新比對。".into(), String::new()); }
    if message.chars().next().is_some_and(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        let (reason, detail) = message.split_once('\n').unwrap_or((message, ""));
        return (reason.trim().into(), detail.trim().into());
    }
    if message.is_empty() { return ("沒有留下失敗原因，請重新比對一次。".into(), String::new()); }
    (UNEXPECTED.into(), message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usual_problems_are_named() {
        let folder = std::env::temp_dir().join(format!("notebook-rust-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        assert!(check_pdf("舊版", &folder.join("gone.pdf")).unwrap_err().starts_with("找不到舊版 PDF"));
        let broken = folder.join("broken.pdf");
        std::fs::write(&broken, b"not a pdf").unwrap();
        assert!(check_pdf("新版", &broken).unwrap_err().starts_with("新版 PDF 無法開啟"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn messages_are_split_into_reason_and_detail() {
        assert_eq!(explain("舊版 PDF 無法開啟。\nbad xref"), ("舊版 PDF 無法開啟。".into(), "bad xref".into()));
        assert_eq!(explain("task 3 panicked"), (UNEXPECTED.into(), "task 3 panicked".into()));
        assert!(explain("Interrupted too often").0.contains("重新啟動"));
        assert!(explain("").0.contains("重新比對"));
    }
}
