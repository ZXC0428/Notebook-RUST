//! The difference page of a mapping record, equivalent to Notebook-Flask's
//! `/mapping/diff/<id>` and `/mapping/diff/<id>/pdf/<side>`.

use crate::{database, layout, AppState};
use axum::{
    extract::{Path as UrlPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use layout::escape;
use notebook_rust::diff::{self, Change, Report, SCHEMA_VERSION};
use std::path::{Path, PathBuf};

const PAGE: &str = include_str!("../templates/pages/mapping_diff.html");
const FAILED: &str = r#"<div class="alert alert-warning">目前沒有可用的網頁差異報告。原本的對應表不受影響。</div>"#;
const CARD: &str = r#"        <article class="change-card card shadow-sm" data-kind="{{KIND}}" data-cross-page="{{CROSS_PAGE}}" id="change-{{NUMBER}}">
            <div class="card-header bg-white d-flex flex-wrap align-items-center gap-2">
                <span class="change-number">#{{NUMBER}}</span>
                <span class="badge change-kind change-kind-{{KIND}}">{{KIND}}</span>
                <span class="small text-muted">頁面配對相似度：{{CONFIDENCE}}</span>
                {{REVIEW}}
                <span class="small ms-md-auto">舊版第 <strong>{{OLD_LABEL}}</strong> 頁 <span class="mx-1">→</span> 新版第 <strong>{{NEW_LABEL}}</strong> 頁</span>
                <button type="button" class="btn btn-sm btn-outline-primary show-pdf" data-old-page="{{OLD_PAGE}}" data-new-page="{{NEW_PAGE}}">查看 PDF</button>
            </div>
            <div class="card-body p-0">
                <div class="row g-0">
                    <div class="col-lg-6 diff-side diff-old"><div class="diff-side-title">舊版文字</div><pre>{{OLD}}</pre></div>
                    <div class="col-lg-6 diff-side diff-new"><div class="diff-side-title">新版文字</div><pre>{{NEW}}</pre></div>
                </div>
            </div>
        </article>
"#;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/mapping/diff/{id}", get(page))
        .route("/mapping/diff/{id}/pdf/{side}", get(pdf))
}

struct Record { id: String, old_doc: String, new_doc: String, old_name: String, new_name: String, done: bool }

/// Files of one record under `tasks/`.
struct Files { folder: PathBuf, id: String }

impl Files {
    fn new(id: &str) -> Self { Files { folder: tasks().join("docMapResult").join(id), id: id.to_owned() } }
    fn path(&self, suffix: &str) -> PathBuf { self.folder.join(format!("{}{suffix}", self.id)) }
    fn report(&self) -> PathBuf { self.path("_diff_report.json") }
    fn marked(&self, old: bool) -> PathBuf { self.path(if old { "_old_diff.pdf" } else { "_diff.pdf" }) }
    fn load(&self) -> Option<Report> {
        let report: Report = serde_json::from_slice(&std::fs::read(self.report()).ok()?).ok()?;
        (report.schema_version == SCHEMA_VERSION && self.marked(true).is_file() && self.marked(false).is_file()).then_some(report)
    }
}

fn tasks() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("tasks") }
fn version_pdf(id: &str) -> PathBuf { tasks().join("docVersion").join(format!("{id}.pdf")) }

fn valid(id: &str) -> bool {
    id.strip_prefix("map").is_some_and(|s| matches!(s.len(), 8 | 32) && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Read the report of a record, building it first when it does not exist yet.
/// Records made before this page existed thus need no new comparison.
pub async fn report(id: &str, old_doc: &str, new_doc: &str) -> Result<Report, String> {
    // One at a time: a second visitor waits and then reads the finished report.
    static BUILDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = BUILDING.lock().await;
    let (files, old, new) = (Files::new(id), version_pdf(old_doc), version_pdf(new_doc));
    tokio::task::spawn_blocking(move || {
        if let Some(report) = files.load() { return Ok(report); }
        // The template holds the page numbers the mapping refers to.
        let template = files.path("_template.pdf");
        let new = if template.is_file() { template } else { new };
        diff::compare(&old, &new, &files.report(), &files.marked(true), &files.marked(false)).map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}

async fn find_record(id: &str) -> Result<Record, Response> {
    let missing = || (StatusCode::NOT_FOUND, "找不到版本比對紀錄").into_response();
    if !valid(id) { return Err(missing()); }
    let found = async {
        let mut db = database::connect_test_database().await?;
        let rows = db.query("SELECT M.RecordID, M.OldDocID, M.NewDocID, M.Status, O.FileName AS OldName, N.FileName AS NewName \
            FROM dbo.MappingRecord M LEFT JOIN dbo.DocVersion O ON O.ID=M.OldDocID LEFT JOIN dbo.DocVersion N ON N.ID=M.NewDocID WHERE M.RecordID=@P1", &[&id])
            .await.map_err(|e| e.to_string())?.into_first_result().await.map_err(|e| e.to_string())?;
        let text = |row: &tiberius::Row, name: &str| row.get::<&str, _>(name).unwrap_or("").to_owned();
        Ok::<_, String>(rows.first().map(|r| Record {
            id: text(r, "RecordID"), old_doc: text(r, "OldDocID"), new_doc: text(r, "NewDocID"),
            old_name: text(r, "OldName"), new_name: text(r, "NewName"), done: r.get::<i32, _>("Status") == Some(1),
        }))
    }.await;
    match found {
        Ok(record) => record.ok_or_else(missing),
        Err(error) => {
            eprintln!("mapping diff lookup: {error}");
            Err((StatusCode::SERVICE_UNAVAILABLE, "資料庫暫時無法使用，請稍後再試").into_response())
        }
    }
}

async fn page(State(state): State<AppState>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let user = match layout::require_user(&state, &headers).await { Ok(user) => user, Err(response) => return response };
    let record = match find_record(&id).await { Ok(record) => record, Err(response) => return response };
    let report = if record.done { report(&record.id, &record.old_doc, &record.new_doc).await } else { Err("mapping failed".into()) };
    let (head, rest) = PAGE.split_once("<!--REPORT-->").unwrap_or((PAGE, ""));
    let (body, tail) = rest.split_once("<!--/REPORT-->").unwrap_or((rest, ""));
    let head = head.replace("{{OLD_NAME}}", &escape(&record.old_name)).replace("{{NEW_NAME}}", &escape(&record.new_name));
    let html = match report {
        Ok(report) => format!("{head}{}{tail}", report_html(body, &record.id, &report)),
        Err(error) => {
            eprintln!("mapping diff {}: {error}", record.id);
            // Without a report there is nothing for the page scripts to do.
            format!("{head}{FAILED}{}", tail.split("<!--EXTRA_JS-->").next().unwrap_or(""))
        }
    };
    layout::render(&user, "/mapping", "網頁差異比對 - PDF做筆記", "    <link rel=\"stylesheet\" href=\"/static/css/mapping-diff.css\">", &html)
}

fn report_html(template: &str, id: &str, report: &Report) -> String {
    let review = if report.review_pages.is_empty() { String::new() } else {
        let pages = report.review_pages.iter().map(usize::to_string).collect::<Vec<_>>().join("、");
        format!(r#"<details class="review-pages">
                <summary><span class="summary-label">建議人工核對</span><strong>{}</strong> 頁</summary>
                <div class="small text-muted mt-1">新版第 {pages} 頁，排版較複雜</div>
            </details>"#, report.review_pages.len())
    };
    let cards = if report.changes.is_empty() {
        r#"<div class="card border-0 shadow-sm p-5 text-center text-muted">沒有偵測到內容差異。</div>"#.to_owned()
    } else {
        report.changes.iter().enumerate().map(|(i, change)| card(i + 1, change)).collect()
    };
    template.replace("{{ID}}", id)
        .replace("{{CHANGE_COUNT}}", &report.changes.len().to_string())
        .replace("{{CHANGED_PAGES}}", &report.changed_pages.len().to_string())
        .replace("{{REVIEW_PAGES}}", &review)
        .replace("{{OLD_PAGES}}", &report.old_page_count.to_string())
        .replace("{{NEW_PAGES}}", &report.new_page_count.to_string())
        .replace("{{PAGE_PAIRS}}", &serde_json::json!(report.matching_pages).to_string())
        // Inserted last so PDF text containing a placeholder is left alone.
        .replace("{{CHANGES}}", &cards)
}

fn page_label(pages: &[usize]) -> String {
    match pages {
        [] => "—".into(),
        [page] => page.to_string(),
        [first, .., last] => format!("{first}–{last}"),
    }
}

fn card(number: usize, change: &Change) -> String {
    let side = |before: &str, text: &str, after: &str, class: &str, empty: &str| {
        let text = if text.is_empty() { format!(r#"<span class="change-empty">{empty}</span>"#) }
            else { format!(r#"<mark class="change-text {class}">{}</mark>"#, escape(text)) };
        format!("{}{text}{}", escape(before), escape(after))
    };
    let first = |pages: &[usize]| pages.first().unwrap_or(&1).to_string();
    let old = side(&change.old_before, &change.old_text, &change.old_after, "old-change", "〔此處無舊文字〕");
    let new = side(&change.new_before, &change.new_text, &change.new_after, "new-change", "〔此處無新文字〕");
    let (start, texts) = CARD.split_once("{{OLD}}").expect("card template");
    let (middle, end) = texts.split_once("{{NEW}}").expect("card template");
    let start = start.replace("{{NUMBER}}", &number.to_string())
        .replace("{{KIND}}", &escape(&change.kind))
        .replace("{{CROSS_PAGE}}", if change.old_pages.len() > 1 || change.new_pages.len() > 1 { "true" } else { "false" })
        .replace("{{CONFIDENCE}}", &escape(&change.confidence))
        .replace("{{REVIEW}}", if change.review { r#"<span class="badge text-bg-warning">建議核對</span>"# } else { "" })
        .replace("{{OLD_LABEL}}", &page_label(&change.old_pages))
        .replace("{{NEW_LABEL}}", &page_label(&change.new_pages))
        .replace("{{OLD_PAGE}}", &first(&change.old_pages))
        .replace("{{NEW_PAGE}}", &first(&change.new_pages));
    format!("{start}{old}{middle}{new}{end}")
}

#[derive(serde::Deserialize)]
struct PdfQuery { download: Option<String> }

async fn pdf(State(state): State<AppState>, headers: HeaderMap, UrlPath((id, side)): UrlPath<(String, String)>, Query(query): Query<PdfQuery>) -> Response {
    if let Err(response) = layout::require_user(&state, &headers).await { return response; }
    let (old, name) = match side.as_str() {
        "old" => (true, "舊版差異比對.pdf"),
        "new" => (false, "新版差異比對.pdf"),
        _ => return (StatusCode::NOT_FOUND, "找不到文件").into_response(),
    };
    let record = match find_record(&id).await { Ok(record) => record, Err(response) => return response };
    let unavailable = || (StatusCode::NOT_FOUND, "差異 PDF 尚未產生").into_response();
    if !record.done { return unavailable(); }
    if let Err(error) = report(&record.id, &record.old_doc, &record.new_doc).await {
        eprintln!("mapping diff {}: {error}", record.id);
        return unavailable();
    }
    let Ok(bytes) = tokio::fs::read(Files::new(&record.id).marked(old)).await else { return unavailable() };
    let kind = if query.download.as_deref() == Some("1") { "attachment" } else { "inline" };
    ([(header::CONTENT_TYPE, "application/pdf".to_owned()), (header::CACHE_CONTROL, "private, no-cache".to_owned()),
      (header::CONTENT_DISPOSITION, layout::disposition(kind, name))], bytes).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change() -> Change {
        Change {
            kind: "修改".into(), old_pages: vec![3, 4], new_pages: vec![5], old_text: "<b>".into(), new_text: String::new(),
            old_before: "{{NEW}}".into(), old_after: String::new(), new_before: "前".into(), new_after: "後".into(),
            confidence: "High".into(), review: true, old_marks: vec![], new_marks: vec![],
        }
    }

    #[test]
    fn cards_escape_pdf_text_and_keep_placeholders_in_it() {
        let html = card(1, &change());
        assert!(html.contains(r#"<pre>{{NEW}}<mark class="change-text old-change">&lt;b&gt;</mark></pre>"#));
        assert!(html.contains("前<span class=\"change-empty\">〔此處無新文字〕</span>後"));
        assert!(html.contains("<strong>3–4</strong>") && html.contains(r#"data-cross-page="true""#) && html.contains("建議核對"));
        assert_eq!(html.matches("{{").count(), 1);
    }

    #[test]
    fn every_placeholder_of_the_page_is_filled() {
        let report = Report {
            schema_version: SCHEMA_VERSION, old_page_count: 3, new_page_count: 4, matching_pages: vec![(1, 2)],
            changed_pages: vec![], review_pages: vec![2], changes: vec![],
        };
        let html = report_html(PAGE, "map00000000", &report).replace("{{OLD_NAME}}", "").replace("{{NEW_NAME}}", "");
        assert!(!html.contains("{{") && html.contains("[[1,2]]") && html.contains("沒有偵測到內容差異"));
    }

    #[test]
    fn record_ids_cannot_leave_the_result_folder() {
        assert!(valid("mapd9aa4ff8") && valid(&format!("map{}", "a".repeat(32))));
        assert!(!valid("map../../x") && !valid("doc12345678") && !valid("map123"));
    }
}
