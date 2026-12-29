// Rust 版版本比對頁：畫面與 Notebook-Flask 的 mapping.html / mapping.js 相同，資料改由 Rust API 取得。
const mappingList = document.getElementById('mappingList');
const detailModals = document.getElementById('detailModals');

function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

function labelled(label, valueNode) {
    const item = el('div');
    const l = el('span', '', label);
    l.style.fontSize = '0.8rem';
    item.append(l, valueNode);
    return item;
}

function isActive(row) {
    return row.state === 'QUEUED' || row.state === 'PROCESSING';
}

// 以 base 版面的 refreshTaskElapsedTimes() 顯示處理耗時，格式與 Flask 相同。
function elapsedNode(row) {
    const node = el('div', 'task-elapsed small');
    node.id = `task-elapsed-${row.id}`;
    const ms = Number(row.elapsed_ms || 0);
    node.dataset.taskStatus = isActive(row) ? row.state : '';
    node.dataset.startedAt = ms > 0 ? new Date(0).toISOString() : (row.started_at || '');
    node.dataset.finishedAt = ms > 0 ? new Date(ms).toISOString() : (row.finished_at || (isActive(row) ? '' : 'done'));
    return node;
}

function statusBadge(row) {
    if (row.state === 'QUEUED') {
        const badge = el('span', 'badge bg-warning bg-opacity-10 text-dark border border-warning border-opacity-25 fw-normal', 'queued');
        badge.id = `status-badge-${row.id}`;
        return badge;
    }
    if (row.state === 'PROCESSING') {
        const badge = el('span', 'badge bg-secondary bg-opacity-10 text-secondary border border-secondary border-opacity-10 fw-normal d-flex align-items-center gap-1 processing-badge');
        badge.id = `status-badge-${row.id}`;
        badge.style.width = 'fit-content';
        const spinner = el('span', 'spinner-border spinner-border-sm');
        spinner.setAttribute('role', 'status');
        spinner.setAttribute('aria-hidden', 'true');
        spinner.style.cssText = 'width: 0.7rem; height: 0.7rem;';
        badge.append(spinner, 'processing...');
        return badge;
    }
    const ok = Number(row.status) === 1;
    const badge = el('span', ok
        ? 'badge bg-success bg-opacity-10 text-success border border-success border-opacity-10 fw-normal'
        : 'badge bg-danger bg-opacity-10 text-danger border border-danger border-opacity-10 fw-normal', ok ? 'success' : 'error');
    badge.id = `status-badge-${row.id}`;
    return badge;
}

function buildCard(row) {
    const col = el('div', 'col-12');
    const card = el('div', 'card doc-card transition-all shadow-sm rounded-3');
    const body = el('div', 'card-body p-3 p-md-4 d-flex flex-column flex-md-row align-items-md-center gap-3');

    const check = el('div', 'form-check me-2');
    const box = el('input', 'form-check-input custom-gray-check doc-checkbox');
    box.type = 'checkbox';
    box.name = 'doc_ids';
    box.value = row.id;
    check.append(box);

    const iconBox = el('div', 'bg-primary-subtle rounded-3 p-2 d-flex align-items-center justify-content-center flex-shrink-0');
    iconBox.style.cssText = 'width: 50px; height: 50px;';
    iconBox.append(el('i', 'bi bi-arrow-left-right fs-3 text-primary-emphasis'));

    const info = el('div', 'flex-grow-1 overflow-hidden ms-md-2');
    const titles = el('div', 'd-flex align-items-center mb-2 gap-2 flex-nowrap');
    const oldName = el('h6', 'fw-bold mb-0 text-dark text-truncate', row.old_name || '');
    oldName.style.maxWidth = '45%';
    oldName.title = row.old_name || '';
    const newName = el('h6', 'fw-bold mb-0 text-primary-emphasis text-truncate', row.new_name || '');
    newName.style.maxWidth = '45%';
    newName.title = row.new_name || '';
    titles.append(oldName, el('i', 'bi bi-arrow-right text-muted flex-shrink-0'), newName);

    const details = el('div', 'd-flex flex-wrap align-items-center gap-4 small text-muted');
    const badgeHolder = el('div');
    badgeHolder.append(statusBadge(row));
    details.append(
        labelled('比對版本：', el('span', 'text-dark fw-bold', `v${row.old_version ?? ''} → v${row.new_version ?? ''}`)),
        labelled('執行時間：', el('span', 'text-dark fw-bold', String(row.time || '').slice(0, 16))),
        elapsedNode(row),
        badgeHolder
    );
    info.append(titles, details);
    body.append(check, iconBox, info);

    if (window.__isManager) {
        const publish = el('div', 'd-flex align-items-center mx-md-3 mt-3 mt-md-0 border-start-md px-md-3 gap-2');
        const switchBox = el('div', 'form-check form-switch m-0 d-flex align-items-center');
        const toggle = el('input', 'form-check-input m-0');
        toggle.type = 'checkbox';
        toggle.setAttribute('role', 'switch');
        toggle.id = `publish-switch-${row.id}`;
        toggle.checked = !!row.published;
        toggle.disabled = Number(row.status) !== 1;
        toggle.addEventListener('change', () => toggleMappingPublish(row.id, toggle));
        switchBox.append(toggle);
        const label = el('span', 'mb-0 fw-bold ' + (row.published ? 'text-primary-emphasis' : 'text-secondary'), row.published ? '發布中' : '未發布');
        label.id = `publish-label-${row.id}`;
        label.style.cssText = 'font-size: 0.8rem; white-space: nowrap;';
        publish.append(switchBox, label);
        body.append(publish);
    }

    const actions = el('div', 'd-flex gap-2 ms-md-auto flex-shrink-0 mt-3 mt-md-0 border-start-md ps-md-2');
    const detail = el('button', 'btn btn-sm btn-outline-primary px-3', '詳細');
    detail.id = `detail-btn-${row.id}`;
    detail.dataset.bsToggle = 'modal';
    detail.dataset.bsTarget = `#detailModal_${row.id}`;
    detail.disabled = isActive(row);
    actions.append(detail);
    if (window.__isManager) {
        const remove = el('button', 'btn btn-sm btn-outline-danger px-3', '刪除');
        remove.type = 'button';
        remove.id = `delete-btn-${row.id}`;
        remove.disabled = row.state === 'PROCESSING';
        remove.addEventListener('click', () => deleteMappingRecord(row.id));
        actions.append(remove);
    }
    body.append(actions);

    card.append(body);
    col.append(card);
    return col;
}

function buildModal(row) {
    const ok = Number(row.status) === 1;
    const modal = el('div', 'modal fade');
    modal.id = `detailModal_${row.id}`;
    modal.tabIndex = -1;
    modal.setAttribute('aria-hidden', 'true');
    const dialog = el('div', 'modal-dialog modal-dialog-centered modal-lg');
    const content = el('div', 'modal-content border-0 shadow');

    const header = el('div', 'modal-header bg-light border-0');
    const close = el('button', 'btn-close');
    close.type = 'button';
    close.dataset.bsDismiss = 'modal';
    header.append(el('h5', 'modal-title fw-bold', '比對詳細資訊'), close);

    const body = el('div', 'modal-body p-4');
    const files = el('div', 'row g-4 mb-4');
    const oldCol = el('div', 'col-md-6');
    const oldBox = el('div', 'p-3 border rounded bg-light h-100');
    oldBox.append(
        el('h6', 'text-secondary border-bottom pb-2 mb-3 small fw-bold', '舊版文件'),
        el('p', 'fw-bold text-break mb-2', row.old_name || ''),
        el('span', 'badge bg-secondary', `版本: v${row.old_version || 'Unknown'}`)
    );
    oldCol.append(oldBox);
    const newCol = el('div', 'col-md-6');
    const newBox = el('div', 'p-3 border rounded bg-primary-subtle border-primary-subtle h-100');
    newBox.append(
        el('h6', 'text-primary-emphasis border-bottom border-primary-subtle pb-2 mb-3 small fw-bold', '新版文件'),
        el('p', 'fw-bold text-break text-primary-emphasis mb-2', row.new_name || ''),
        el('span', 'badge text-bg-primary', `版本: v${row.new_version || 'Unknown'}`)
    );
    newCol.append(newBox);
    files.append(oldCol, newCol);

    const meta = el('div', 'row g-3');
    const metaCol = (label, valueNode) => {
        const c = el('div', 'col-sm-4');
        c.append(el('small', 'text-muted d-block mb-1', label), valueNode);
        return c;
    };
    const statusHolder = el('div');
    statusHolder.append(el('span', ok ? 'text-success fw-bold small' : 'text-danger fw-bold small', ok ? 'Success' : 'Error'));
    meta.append(
        metaCol('操作人員', el('div', 'fw-bold small', row.creator || '')),
        metaCol('執行時間', el('div', 'small', row.time || '')),
        metaCol('比對狀態', statusHolder)
    );
    body.append(files, meta);
    if (row.error) {
        const reason = el('div', 'alert alert-danger mt-4 mb-0');
        reason.append(el('div', 'fw-bold mb-1', '失敗原因'), el('div', '', row.error));
        if (row.error_detail) {
            const detail = el('div', 'small text-break mt-2 pt-2 border-top border-danger-subtle', `錯誤訊息：${row.error_detail}`);
            detail.style.cssText = 'white-space: pre-wrap; max-height: 10rem; overflow-y: auto;';
            reason.append(detail);
        }
        body.append(reason);
    }

    const footer = el('div', 'modal-footer bg-light border-0 gap-2');
    if (ok) {
        const diffPage = '/mapping/diff/' + encodeURIComponent(row.id);
        const web = el('a', 'btn btn-primary px-3');
        web.href = diffPage;
        web.append(el('i', 'bi bi-layout-text-sidebar-reverse me-1'), '查看網頁差異');
        const marked = el('a', 'btn btn-danger px-3', '下載差異標記(PDF)');
        marked.href = diffPage + '/pdf/new?download=1';
        footer.append(web, marked);
        const csv = el('a', 'btn btn-success px-4', '下載對應表(CSV)');
        csv.href = '/api/mapping/history/' + encodeURIComponent(row.id) + '/csv';
        footer.append(csv);
    } else {
        const disabled = el('button', 'btn btn-success px-4', '無法下載');
        disabled.disabled = true;
        footer.append(disabled);
    }
    const dismiss = el('button', 'btn btn-dark px-4 m-0', '關閉');
    dismiss.dataset.bsDismiss = 'modal';
    footer.append(dismiss);

    content.append(header, body, footer);
    dialog.append(content);
    modal.append(dialog);
    return modal;
}

function renderHistory(history) {
    const checked = new Set([...document.querySelectorAll('.doc-checkbox:checked')].map(box => box.value));
    mappingList.replaceChildren();
    detailModals.replaceChildren();
    const visible = history.filter(row => row.published || window.__isManager);
    if (!visible.length) {
        const empty = el('div', 'col-12 text-center py-5');
        empty.append(el('i', 'bi bi-inbox fs-1 text-muted d-block mb-3'), el('span', 'text-muted small', '目前沒有任何比對紀錄'));
        mappingList.append(empty);
        return;
    }
    for (const row of visible) {
        mappingList.append(buildCard(row));
        detailModals.append(buildModal(row));
    }
    for (const box of document.querySelectorAll('.doc-checkbox')) box.checked = checked.has(box.value);
    refreshTaskElapsedTimes();
}

async function loadPage() {
    try {
        const [versionsResponse, historyResponse] = await Promise.all([fetch('/api/versions'), fetch('/api/mapping/history')]);
        const versions = await readJson(versionsResponse);
        const history = await readJson(historyResponse);
        if (!historyResponse.ok) throw new Error('讀取版本比對紀錄失敗');
        if (versionsResponse.ok) {
            for (const select of document.querySelectorAll('#MappingForm select')) {
                for (const pdf of versions) {
                    const option = el('option', '', pdf.file_name);
                    option.value = pdf.id;
                    select.append(option);
                }
            }
        }
        renderHistory(history);
    } catch (err) {
        Swal.fire({ icon: 'error', title: '系統錯誤', text: err.message });
    }
}

// base 版面在工作開始、完成時呼叫：只更新清單，保留上方已選好的檔案。
window.refreshTaskList = async function () {
    // 詳細視窗開著時先不動，等關閉後再更新。
    const open = detailModals.querySelector('.modal.show');
    if (open) {
        open.addEventListener('hidden.bs.modal', window.refreshTaskList, { once: true });
        return;
    }
    try {
        const response = await fetch('/api/mapping/history');
        if (response.ok) renderHistory(await response.json());
    } catch (e) { console.error('Refresh Error:', e); }
};

async function runMapping() {
    const form = document.getElementById('MappingForm');
    const submitBtn = document.querySelector("#MappingForm button[type='submit']");
    submitBtn.disabled = true;
    // 送出後加入排隊，不必等前一筆做完。
    try {
        const res = await fetch('/api/mapping/records', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                old_id: form.querySelector('select[name="old_pdf_id"]').value,
                new_id: form.querySelector('select[name="new_pdf_id"]').value
            })
        });
        const text = await res.text();
        if (res.ok) {
            form.reset();
            await trackTask('mapping', JSON.parse(text).id);
        } else {
            Swal.fire({ icon: 'error', title: '比對失敗', text: text || `伺服器錯誤 (${res.status})` });
        }
    } catch (e) {
        console.error('Mapping Error:', e);
        Swal.fire({ icon: 'error', title: '系統錯誤', text: '逾時或連線中斷' });
    } finally {
        submitBtn.disabled = false;
    }
}

async function deleteMappingRecord(recordId) {
    const result = await Swal.fire({
        title: '確定要刪除嗎？',
        text: "這將永久刪除此比對紀錄及所有相關使用者的筆記轉移紀錄和檔案！",
        icon: 'warning',
        showCancelButton: true,
        confirmButtonColor: '#d33',
        cancelButtonColor: '#6c757d',
        confirmButtonText: '確定刪除',
        cancelButtonText: '取消'
    });

    if (!result.isConfirmed) return;

    try {
        const res = await fetch('/api/mapping/history/' + encodeURIComponent(recordId), { method: 'DELETE' });
        const data = await readJson(res);
        if (res.ok) {
            Swal.fire({ icon: 'success', title: '已刪除', timer: 1000, showConfirmButton: false })
                .then(() => location.reload());
        } else {
            Swal.fire('錯誤', data.message || (res.status === 409 ? '此紀錄已有筆記轉移紀錄，無法刪除' : '刪除失敗或權限不足'), 'error');
        }
    } catch (e) {
        console.error('Delete Error:', e);
        Swal.fire('錯誤', '系統連線異常', 'error');
    }
}

async function toggleMappingPublish(recordId, checkbox) {
    const isPublish = checkbox.checked;
    try {
        const res = await fetch('/api/mapping/history/' + encodeURIComponent(recordId) + '/publish', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ published: isPublish })
        });
        if (!res.ok) {
            Swal.fire('錯誤', '更新失敗', 'error');
            checkbox.checked = !checkbox.checked; // Revert switch state
            return;
        }
        const label = document.getElementById('publish-label-' + recordId);
        if (label) {
            label.textContent = isPublish ? '發布中' : '未發布';
            label.classList.toggle('text-primary-emphasis', isPublish);
            label.classList.toggle('text-secondary', !isPublish);
        }
    } catch (e) {
        console.error('Toggle Publish Error:', e);
        checkbox.checked = !checkbox.checked; // Revert switch state
        Swal.fire('錯誤', '伺服器無回應', 'error');
    }
}

let allSelected = false;
document.getElementById('selectAllBtn').addEventListener('click', function () {
    allSelected = !allSelected;
    document.querySelectorAll('.doc-checkbox').forEach(cb => cb.checked = allSelected);
    this.textContent = allSelected ? '取消全選' : '全選';
});

function submitBatch(action) {
    const checkboxes = document.querySelectorAll('.doc-checkbox:checked');
    if (checkboxes.length === 0) {
        Swal.fire({
            icon: 'warning',
            title: '未選取任何紀錄',
            showConfirmButton: false,
            timer: 2000
        });
        return;
    }
    if (action !== 'batch_delete') return;
    Swal.fire({
        title: '確定要刪除選取的紀錄嗎？',
        text: '此操作會永久刪除所有相關使用者的筆記轉移紀錄與檔案！',
        icon: 'warning',
        showCancelButton: true,
        confirmButtonColor: '#d33',
        cancelButtonColor: '#6c757d',
        confirmButtonText: '確定刪除',
        cancelButtonText: '取消'
    }).then(async (result) => {
        if (!result.isConfirmed) return;
        let successCount = 0;
        const failures = [];
        for (const cb of checkboxes) {
            try {
                const res = await fetch('/api/mapping/history/' + encodeURIComponent(cb.value), { method: 'DELETE' });
                if (res.ok) successCount += 1;
                else failures.push(`${cb.value}（HTTP ${res.status}）`);
            } catch (_) { failures.push(`${cb.value}（連線失敗）`); }
        }
        if (failures.length) {
            await Swal.fire({ icon: 'warning', title: `成功刪除 ${successCount} 筆，失敗 ${failures.length} 筆`, text: failures.join('、') });
            location.reload();
        } else flashAndReload('success', `成功刪除 ${successCount} 筆紀錄`);
    });
}

showStoredFlash(1500);
loadPage();
