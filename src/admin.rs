//! Admin pages, rendered with the same markup as Notebook-Flask's
//! `admin.html` and `system_log.html`. User management actions are in `accounts.rs`.

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use crate::{database, layout::{self, escape}, AppState};

const POSITIONS: &[(&str, &str)] = &[
    ("Admin", "管理員 (Admin)"),
    ("Doctor", "醫師 (Doctor)"),
    ("Nurse", "護理師 (Nurse)"),
    ("CTR", "癌登師 (CTR)"),
    ("IT", "資訊部 (IT)"),
    ("Staff", "一般員工 (Staff)"),
    ("Other", "其他 (Other)"),
];

pub fn is_position(value: &str) -> bool { POSITIONS.iter().any(|(v, _)| *v == value) }

#[derive(Deserialize, Default)]
pub struct UserQuery {
    sort_by: Option<String>,
    search_name: Option<String>,
    filter_pos: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct LogQuery {
    date: Option<String>,
    sort: Option<String>,
    search: Option<String>,
}

async fn admin_user(state: &AppState, headers: &HeaderMap) -> Result<layout::NavUser, Response> {
    let user = layout::require_user(state, headers).await?;
    if !user.is_admin() {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    Ok(user)
}

fn selected(current: &str, value: &str) -> &'static str {
    if current == value { "selected" } else { "" }
}

pub async fn users(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<UserQuery>) -> Response {
    let user = match admin_user(&state, &headers).await { Ok(u) => u, Err(r) => return r };
    let sort = match query.sort_by.as_deref() {
        Some(v @ ("Last_login" | "Name" | "UserID" | "Position" | "Location")) => v,
        _ => "Last_login",
    };
    let order = if sort == "Last_login" { "DESC" } else { "ASC" };
    let search = query.search_name.unwrap_or_default().trim().to_owned();
    let filter_pos = query.filter_pos.unwrap_or_default();

    let rows = async {
        let mut db = database::connect_test_database().await?;
        let like = format!("%{search}%");
        // `sort`/`order` come from the fixed lists above, never from raw input.
        let sql = format!(
            "SELECT ID,UserID,Name,Position,COALESCE(Location,N'') AS Location,CONVERT(nvarchar(16),Last_login,120) AS LastLogin FROM dbo.Users WHERE (@P1=N'' OR Name LIKE @P2) AND (@P3=N'' OR Position=@P3) ORDER BY {sort} {order}"
        );
        let rows = db.query(sql, &[&search, &like, &filter_pos])
            .await
            .map_err(|e| e.to_string())?
            .into_first_result()
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(rows)
    }
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("admin users: {e}");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };

    let mut items = String::new();
    for row in &rows {
        let name = row.get::<&str, _>("Name").unwrap_or("");
        let initial = name.chars().next().map(String::from).unwrap_or_default();
        let position = row.get::<&str, _>("Position").unwrap_or("");
        let badge = match position {
            "Admin" => r#"<span class="badge bg-danger bg-opacity-10 text-danger border border-danger border-opacity-25 fw-normal px-3">Admin</span>"#.to_owned(),
            "Doctor" => r#"<span class="badge bg-primary bg-opacity-10 text-primary border border-primary border-opacity-25 fw-normal px-3">Doctor</span>"#.to_owned(),
            other => format!(r#"<span class="badge bg-secondary bg-opacity-10 text-secondary border border-secondary border-opacity-25 fw-normal px-3">{}</span>"#, escape(other)),
        };
        let location = row.get::<&str, _>("Location").unwrap_or("");
        let last_login = row.get::<&str, _>("LastLogin").unwrap_or("");
        let guid = row.get::<uuid::Uuid, _>("ID").map(|id| id.to_string()).unwrap_or_default();
        let data = serde_json::json!({"ID": guid, "UserID": row.get::<&str, _>("UserID").unwrap_or(""), "Name": name, "Position": position, "Location": location}).to_string();
        items.push_str(&format!(
            r#"
            <div class="card shadow-sm rounded-3 overflow-hidden">
                <div class="card-body p-3 p-md-4 d-flex flex-column flex-md-row align-items-md-center gap-4">
                    <div class="d-flex align-items-center gap-3" style="min-width: 200px;">
                        <div class="bg-secondary bg-opacity-10 text-secondary rounded-3 d-flex align-items-center justify-content-center fw-bold fs-4 flex-shrink-0" style="width: 50px; height: 50px;">
                            {initial}
                        </div>
                        <div>
                            <h5 class="mb-1 fw-bold text-dark">{name}</h5>
                            <span class="text-muted small font-monospace">{uid}</span>
                        </div>
                    </div>
                    <div style="min-width: 100px;">
                        {badge}
                    </div>
                    <div class="d-flex flex-wrap align-items-center gap-4 small text-muted flex-grow-1">
                        <div>
                            <span style="font-size: 0.8rem;">服務地點：</span>
                            <span class="text-dark fw-bold">{location}</span>
                        </div>
                        <div>
                            <span style="font-size: 0.8rem;">最後登入：</span>
                            <span class="text-dark fw-bold">{last_login}</span>
                        </div>
                    </div>
                    <div class="d-flex gap-2 ms-md-auto flex-shrink-0 mt-3 mt-md-0 border-start-md ps-md-3">
                        <button type="button" class="btn btn-sm btn-outline-dark px-3" data-user="{data}" onclick="editUser(this)">編輯</button>
                        <button type="button" class="btn btn-sm btn-outline-danger px-3" data-id="{guid}" data-uid="{uid}" onclick="deleteUser(this.dataset.id, this.dataset.uid)">刪除</button>
                    </div>
                </div>
            </div>"#,
            initial = escape(&initial),
            data = escape(&data),
            guid = guid,
            name = escape(name),
            uid = escape(row.get::<&str, _>("UserID").unwrap_or("")),
            location = if location.is_empty() { "未設定".to_owned() } else { escape(location) },
            last_login = if last_login.is_empty() { "尚未登入".to_owned() } else { escape(last_login) },
        ));
    }
    if rows.is_empty() {
        items.push_str(r#"
            <div class="col-12 text-center py-5">
                <div class="text-muted">目前沒有使用者資料</div>
            </div>"#);
    }

    let position_options: String = POSITIONS
        .iter()
        .map(|(value, label)| format!("\n                        <option value=\"{value}\" {}>{label}</option>", selected(&filter_pos, value)))
        .collect();
    let page = format!(
        r#"<div class="container-fluid px-4 px-lg-5 mx-xl-3" style="margin-top: 90px;">
        <div class="card bg-light shadow-sm rounded-3 mb-4">
            <div class="card-body p-4 d-flex justify-content-between align-items-center">
                <div>
                    <h5 class="fw-bold mb-1">使用者管理</h5>
                    <p class="text-muted small mb-0">管理系統使用者帳號與權限</p>
                </div>
                <div class="d-flex gap-2 admin-user-actions">
                    <button class="btn btn-dark px-4 text-nowrap" onclick="openModal('add')">新增使用者</button>
                </div>
            </div>
        </div>

        <div class="mb-4">
            <form method="GET" action="" class="d-flex align-items-center m-0 gap-3 w-100" id="filterForm">
                <div class="input-group flex-nowrap" style="flex: 1; min-width: 200px;">
                    <span class="input-group-text bg-white border-end-0"><i class="bi bi-search text-muted"></i></span>
                    <input type="text" name="search_name" class="form-control border-start-0 ps-0" placeholder="搜尋姓名..." value="{search}" onkeypress="if(event.key === 'Enter') this.form.submit()">
                </div>
                <div class="d-flex gap-2 flex-shrink-0">
                    <select name="filter_pos" class="form-select text-muted" style="width: 180px;" onchange="this.form.submit()">
                        <option value="">所有職位</option>{position_options}
                    </select>
                    <select name="sort_by" class="form-select text-muted" style="width: 180px;" onchange="this.form.submit()">
                        <option value="Last_login" {s_login}>依登入時間</option>
                        <option value="UserID" {s_id}>依編號</option>
                        <option value="Name" {s_name}>依姓名</option>
                        <option value="Position" {s_pos}>依職位</option>
                    </select>
                </div>
            </form>
        </div>

        <div class="d-flex flex-column gap-3">{items}
        </div>
    </div>
"#,
        search = escape(&search),
        s_login = selected(sort, "Last_login"),
        s_id = selected(sort, "UserID"),
        s_name = selected(sort, "Name"),
        s_pos = selected(sort, "Position"),
    );
    let page = page + include_str!("../templates/pages/admin_user_modal.html");
    layout::render(&user, "/admin/users", "使用者管理 - PDF做筆記", "    <link rel=\"stylesheet\" href=\"/static/css/admin.css\">  ", &page)
}

pub async fn logs(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<LogQuery>) -> Response {
    let user = match admin_user(&state, &headers).await { Ok(u) => u, Err(r) => return r };
    let date = query.date.unwrap_or_default().trim().to_owned();
    let date_ok = date.len() == 10 && date.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
    let date = if date_ok { date } else { String::new() };
    let sort = if query.sort.as_deref().map(str::to_ascii_lowercase).as_deref() == Some("asc") { "asc" } else { "desc" };
    let search = query.search.unwrap_or_default().trim().to_owned();

    let rows = async {
        let mut db = database::connect_test_database().await?;
        let like = format!("%{search}%");
        let sql = format!(
            "SELECT TOP 100 L.LogID,L.[Action],CONVERT(nvarchar(19),L.CreatedAt,120) AS Created,L.User_id,L.Remote_addr,L.Detail_json,U.Name AS UserName \
             FROM dbo.Audit_logs L LEFT JOIN dbo.Users U ON L.User_id=CONVERT(varchar(100),U.ID) OR L.User_id=U.UserID \
             WHERE (@P1=N'' OR CONVERT(nvarchar(10),L.CreatedAt,120)=@P1) \
             AND (@P2=N'' OR L.[Action] LIKE @P3 OR U.Name LIKE @P3 OR L.User_id LIKE @P3 OR L.Remote_addr LIKE @P3) \
             ORDER BY L.CreatedAt {sort}"
        );
        let rows = db.query(sql, &[&date, &search, &like])
            .await
            .map_err(|e| e.to_string())?
            .into_first_result()
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(rows)
    }
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("system log: {e}");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };

    let mut items = String::new();
    for row in &rows {
        let log_id = row.try_get::<i32, _>("LogID").ok().flatten().map(|v| v.to_string())
            .or_else(|| row.try_get::<i64, _>("LogID").ok().flatten().map(|v| v.to_string()))
            .or_else(|| row.try_get::<&str, _>("LogID").ok().flatten().map(str::to_owned))
            .unwrap_or_default();
        let log_id: String = log_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        let action = row.get::<&str, _>("Action").unwrap_or("");
        let lower = action.to_lowercase();
        let action_class = if lower.contains("login_failed") {
            "font-monospace text-dark bg-warning bg-opacity-10 border border-warning border-opacity-25 px-2 py-1 rounded small"
        } else if lower.contains("error") || lower.contains("failed") {
            "font-monospace text-danger bg-danger bg-opacity-10 border border-danger border-opacity-25 px-2 py-1 rounded small"
        } else {
            "font-monospace text-secondary bg-secondary bg-opacity-10 border border-secondary border-opacity-25 px-2 py-1 rounded small"
        };
        let user_name = match (row.get::<&str, _>("UserName"), row.get::<&str, _>("User_id")) {
            (Some(name), _) if !name.is_empty() => escape(name),
            (_, Some(id)) if !id.is_empty() => "已刪除使用者".to_owned(),
            _ => "未登入".to_owned(),
        };
        let ip = row.get::<&str, _>("Remote_addr").filter(|v| !v.is_empty()).map(escape).unwrap_or_else(|| "-".to_owned());
        let time = escape(row.get::<&str, _>("Created").unwrap_or(""));
        let detail = escape(row.get::<&str, _>("Detail_json").filter(|v| !v.is_empty()).unwrap_or("{}"));
        let action = escape(action);
        items.push_str(&format!(
            r##"
                        <tr>
                            <td class="ps-4 text-muted small">{time}</td>
                            <td>
                                    <span class="{action_class}">{action}</span>
                            </td>
                            <td>{user_name}</td>
                            <td class="text-muted small">{ip}</td>
                            <td class="text-end pe-4">
                                <button type="button" class="btn btn-sm btn-outline-dark" data-bs-toggle="modal" data-bs-target="#logModal{log_id}">查看</button>
                            </td>
                        </tr>
                        <div class="modal fade" id="logModal{log_id}" tabindex="-1" aria-labelledby="logModalLabel{log_id}" aria-hidden="true">
                            <div class="modal-dialog modal-lg modal-dialog-centered modal-dialog-scrollable">
                                <div class="modal-content shadow">
                                    <div class="modal-header">
                                        <h5 class="modal-title fw-bold" id="logModalLabel{log_id}">{action}</h5>
                                        <button type="button" class="btn-close" data-bs-dismiss="modal" aria-label="Close"></button>
                                    </div>
                                    <div class="modal-body">
                                        <dl class="row small mb-3">
                                            <dt class="col-sm-3 text-muted">時間</dt><dd class="col-sm-9">{time}</dd>
                                            <dt class="col-sm-3 text-muted">使用者</dt><dd class="col-sm-9">{user_name}</dd>
                                            <dt class="col-sm-3 text-muted">來源 IP</dt><dd class="col-sm-9">{ip}</dd>
                                        </dl>
                                        <h6 class="fw-bold">Detail JSON</h6>
                                        <pre class="audit-detail bg-light border rounded p-3 mb-0">{detail}</pre>
                                    </div>
                                </div>
                            </div>
                        </div>"##
        ));
    }
    if rows.is_empty() {
        items.push_str(r#"
                        <tr><td colspan="5" class="text-center py-5 text-muted">目前尚無系統日誌。</td></tr>"#);
    }
    let clear = if date.is_empty() && search.is_empty() {
        String::new()
    } else {
        r#"
                <a href="/admin/system_log" class="btn btn-sm btn-outline-danger" title="清除條件"><i class="bi bi-x-lg"></i></a>"#.to_owned()
    };

    let page = format!(
        r#"<div class="container-fluid px-4 px-lg-5 mx-xl-3" style="margin-top: 90px;">
    <div class="card bg-light shadow-sm rounded-3 mb-4">
        <div class="card-body p-4 d-flex flex-column flex-lg-row justify-content-between align-items-lg-center gap-3">
            <div>
                <h5 class="fw-bold mb-1">系統日誌</h5>
                <p class="text-muted small mb-0">統一顯示登入、使用者操作與錯誤紀錄</p>
            </div>
            <form action="/admin/system_log" method="GET" class="d-flex flex-wrap gap-2 align-items-center m-0">
                <div class="input-group input-group-sm" style="width: auto;">
                    <span class="input-group-text bg-white"><i class="bi bi-calendar3 text-muted"></i></span>
                    <input type="date" name="date" class="form-control" value="{date}" onchange="this.form.submit()">
                </div>
                <div class="input-group input-group-sm" style="width: auto;">
                    <span class="input-group-text bg-white"><i class="bi bi-sort-down text-muted"></i></span>
                    <select name="sort" class="form-select" onchange="this.form.submit()">
                        <option value="desc" {s_desc}>時間 (最新)</option>
                        <option value="asc" {s_asc}>時間 (最舊)</option>
                    </select>
                </div>
                <div class="input-group input-group-sm" style="width: 200px;">
                    <span class="input-group-text bg-white border-end-0"><i class="bi bi-search text-muted"></i></span>
                    <input type="text" name="search" class="form-control border-start-0 ps-0" placeholder="關鍵字..." value="{search}">
                    <button class="btn btn-outline-secondary" type="submit">搜尋</button>
                </div>{clear}
            </form>
        </div>
    </div>

    <div class="card rounded-3 border shadow-sm">
        <div class="card-body p-0">
            <div class="table-responsive">
                <table class="table table-hover align-middle mb-0">
                    <thead class="bg-light">
                        <tr>
                            <th class="ps-4 py-3 text-muted small fw-bold">時間</th>
                            <th class="py-3 text-muted small fw-bold">操作</th>
                            <th class="py-3 text-muted small fw-bold">使用者</th>
                            <th class="py-3 text-muted small fw-bold">來源 IP</th>
                            <th class="text-end pe-4 py-3 text-muted small fw-bold">明細</th>
                        </tr>
                    </thead>
                    <tbody>{items}
                    </tbody>
                </table>
            </div>
        </div>
    </div>
</div>
"#,
        date = escape(&date),
        s_desc = if sort == "desc" { "selected" } else { "" },
        s_asc = if sort == "asc" { "selected" } else { "" },
        search = escape(&search),
    );
    let extra_css = "    <link rel=\"stylesheet\" href=\"/static/css/admin.css\">\n    <style>\n        .audit-detail { max-height: 24rem; overflow: auto; white-space: pre-wrap; word-break: break-word; }\n    </style>";
    layout::render(&user, "/admin/system_log", "系統日誌 - PDF做筆記", extra_css, &page)
}
