// Rust 版筆記轉移頁：畫面與 Notebook-Flask 的 notes.html / notes.js 相同，資料改由 Rust API 取得。
const transferList = document.getElementById('transferList');
const sortSelect = document.getElementById('sort_by');
const sortKey = new URLSearchParams(location.search).get('sort_by') || 'CreateTime';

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

function resultState(row) {
    const result = String(row.result || '');
    if (result === 'QUEUED' || result === 'PROCESSING') return result;
    if (result === 'ERROR' || !result.toLowerCase().endsWith('.pdf')) return 'ERROR';
    return 'DONE';
}

const NOTE_KINDS = {
    Highlight: '螢光標記', Underline: '底線', Squiggly: '波浪底線', StrikeOut: '刪除線', FreeText: '文字方塊', Text: '便利貼',
    Square: '方框', Circle: '圓框', Line: '線條', PolyLine: '折線', Polygon: '多邊形', Ink: '手寫', Stamp: '圖章', FileAttachment: '附加檔案'
};

// 找不到原文、只能先放在推算位置的筆記；較早的紀錄沒有這項資料，就不顯示。
function unsureNotes(row) {
    if (!row.unsure?.length) return null;
    const box = el('details', 'alert alert-warning small py-2 px-3 mt-3 mb-0');
    box.dataset.record = row.id;
    box.append(el('summary', 'fw-bold', `有 ${row.unsure.length} 個筆記找不到原文，請確認位置`));
    box.append(el('div', 'mt-2', '新版找不到這些筆記原本的文字，可能已經改寫或刪除。筆記先放在推算的頁面，位置與舊版相同，現在標到的內容可能不對。'));
    const list = el('ul', 'mb-0 mt-1 ps-3 overflow-auto text-break');
    list.style.maxHeight = '240px';
    for (const note of row.unsure) {
        const kind = NOTE_KINDS[note.kind] || '筆記';
        list.append(el('li', '', `舊版第 ${note.page} 頁 → 新版第 ${note.new_page} 頁，${kind}${note.text ? `：「${note.text}」` : ''}`));
    }
    box.append(list);
    return box;
}

function sortRecords(records) {
    const text = (v) => String(v ?? '');
    if (sortKey === 'SourceFileName') return records.slice().sort((a, b) => text(a.name).localeCompare(text(b.name), 'zh-Hant'));
    if (sortKey === 'Version') return records.slice().sort((a, b) => text(a.old).localeCompare(text(b.old), 'zh-Hant'));
    return records.slice().sort((a, b) => text(b.time).localeCompare(text(a.time)));
}

function buildCard(row) {
    const state = resultState(row);
    const col = el('div', 'col-12');
    const card = el('div', 'card doc-card transition-all shadow-sm rounded-3');
    const body = el('div', 'card-body p-3 p-md-4 d-flex flex-column flex-md-row align-items-md-center gap-3');

    const check = el('div', 'form-check me-2');
    const box = el('input', 'form-check-input custom-gray-check doc-checkbox');
    box.type = 'checkbox';
    box.name = 'doc_ids';
    box.value = row.id;
    check.append(box);

    const iconBox = el('div', 'bg-secondary bg-opacity-10 rounded-3 p-2 d-flex align-items-center justify-content-center flex-shrink-0');
    iconBox.style.cssText = 'width: 50px; height: 50px;';
    iconBox.append(el('i', 'bi bi-journal-arrow-up fs-3 text-secondary'));

    const info = el('div', 'flex-grow-1 overflow-hidden ms-md-2');
    const titleRow = el('div', 'd-flex align-items-center mb-2 gap-2 flex-nowrap');
    const title = el('h6', 'fw-bold mb-0 text-dark text-truncate', row.name || '');
    title.title = row.name || '';
    titleRow.append(title);

    const details = el('div', 'd-flex flex-wrap align-items-center gap-4 small text-muted');
    // 以 base 版面的 refreshTaskElapsedTimes() 顯示處理耗時，格式與 Flask 相同。
    const elapsed = el('div', 'task-elapsed small');
    elapsed.id = `task-elapsed-${row.id}`;
    const ms = Number(row.elapsed_ms || 0);
    elapsed.dataset.taskStatus = state === 'DONE' ? '' : state;
    elapsed.dataset.startedAt = ms > 0 ? new Date(0).toISOString() : (row.started_at || '');
    elapsed.dataset.finishedAt = ms > 0 ? new Date(ms).toISOString() : (row.finished_at || (state === 'DONE' || state === 'ERROR' ? 'done' : ''));

    const statusHolder = el('div');
    statusHolder.id = `status-container-${row.id}`;
    if (state === 'QUEUED') {
        const badge = el('span', 'badge bg-warning bg-opacity-10 text-dark border border-warning border-opacity-25 fw-normal', 'queued');
        badge.id = `status-badge-${row.id}`;
        statusHolder.append(badge);
    } else if (state === 'PROCESSING') {
        statusHolder.innerHTML = `
                <span id="status-badge-${row.id}" class="badge bg-secondary bg-opacity-10 text-secondary border border-secondary border-opacity-10 fw-normal d-flex align-items-center gap-1 processing-badge" style="width: fit-content;">
                    <span class="spinner-border spinner-border-sm" role="status" aria-hidden="true" style="width: 0.7rem; height: 0.7rem;"></span>
                    processing...
                </span>`;
    } else if (state === 'ERROR') {
        statusHolder.append(el('span', 'badge bg-danger bg-opacity-10 text-danger border border-danger border-opacity-10 fw-normal', 'error'));
    } else {
        statusHolder.append(el('span', 'badge bg-success bg-opacity-10 text-success border border-success border-opacity-10 fw-normal', 'success'));
    }

    details.append(
        labelled('對應比對版本：', el('span', 'text-secondary fw-bold', `v${row.old ?? ''} → v${row.new ?? ''}`)),
        labelled('轉移時間：', el('span', 'text-dark fw-bold', row.time || '')),
        elapsed,
        statusHolder
    );
    info.append(titleRow, details);
    const unsure = state === 'DONE' && unsureNotes(row);
    if (unsure) info.append(unsure);

    const actions = el('div', 'd-flex gap-2 ms-md-auto flex-shrink-0 mt-3 mt-md-0 border-start-md ps-md-2');
    const download = el('a', 'btn btn-sm btn-outline-dark px-3' + (state === 'DONE' ? '' : ' disabled'), '下載');
    download.id = `download-btn-${row.id}`;
    download.href = '/api/transfers/' + encodeURIComponent(row.id);
    const remove = el('button', 'btn btn-sm btn-outline-danger px-3' + (state === 'QUEUED' || state === 'PROCESSING' ? ' disabled' : ''), '刪除');
    remove.id = `delete-btn-${row.id}`;
    remove.type = 'button';
    remove.addEventListener('click', () => deleteNote(row.id));
    actions.append(download, remove);

    body.append(check, iconBox, info, actions);
    card.append(body);
    col.append(card);
    return col;
}

function renderHistory(records) {
    const checked = new Set([...document.querySelectorAll('.doc-checkbox:checked')].map(box => box.value));
    const opened = new Set([...document.querySelectorAll('details[open][data-record]')].map(box => box.dataset.record));
    transferList.replaceChildren();
    if (!records.length) {
        const empty = el('div', 'col-12 text-center py-5');
        empty.append(el('i', 'bi bi-inbox fs-1 text-muted d-block mb-3'), el('span', 'text-muted small', '目前尚無任何轉移紀錄'));
        transferList.append(empty);
        return;
    }
    for (const row of sortRecords(records)) transferList.append(buildCard(row));
    for (const box of document.querySelectorAll('.doc-checkbox')) box.checked = checked.has(box.value);
    for (const box of document.querySelectorAll('details[data-record]')) box.open = opened.has(box.dataset.record);
    refreshTaskElapsedTimes();
}

async function loadPage() {
    try {
        const [mappingResponse, transferResponse] = await Promise.all([fetch('/api/mapping/history'), fetch('/api/transfers')]);
        const mappings = await readJson(mappingResponse);
        const transfers = await readJson(transferResponse);
        if (!transferResponse.ok) throw new Error('無法讀取筆記轉移紀錄');
        if (mappingResponse.ok) {
            const select = document.querySelector('#migrateForm select[name="mapping_id"]');
            for (const row of mappings.filter(m => m.published)) {
                const option = el('option', '', `v${row.old_version} → v${row.new_version} `);
                option.value = row.id;
                select.append(option);
            }
        }
        renderHistory(transfers.history || []);
    } catch (err) {
        Swal.fire({ icon: 'error', title: '系統錯誤', text: err.message });
    }
}

// base 版面在工作開始、完成時呼叫：只更新清單，保留上方已選好的檔案。
window.refreshTaskList = async function () {
    try {
        const response = await fetch('/api/transfers');
        if (response.ok) renderHistory((await readJson(response)).history || []);
    } catch (e) { console.error('Refresh Error:', e); }
};

async function runMigrate() {
    const form = document.getElementById('migrateForm');

    // 檢查必填
    if (!form.checkValidity()) {
        form.reportValidity();
        return;
    }

    const submitBtn = document.getElementById('migrateSubmitBtn');
    const originalText = submitBtn.textContent;
    submitBtn.disabled = true;
    submitBtn.textContent = '上傳中…';

    const fileInput = form.querySelector('input[name="old_pdf"]');
    const formData = new FormData();
    formData.append('mapping_id', form.querySelector('select[name="mapping_id"]').value);
    formData.append('pdf', fileInput.files[0]);

    // 上傳完成就加入排隊，不必等前一筆做完。
    try {
        const res = await fetch('/api/transfers/run', { method: 'POST', body: formData });
        const data = await readJson(res);
        if (res.ok && data.id) {
            fileInput.value = '';
            await trackTask('notes', data.id);
        } else {
            Swal.fire({ icon: 'error', title: '轉移失敗', text: data.message || `伺服器錯誤 (${res.status})` });
        }
    } catch (e) {
        Swal.fire({ icon: 'error', title: '系統錯誤', text: '請檢查伺服器連線' });
    } finally {
        submitBtn.disabled = false;
        submitBtn.textContent = originalText;
    }
}

async function deleteNote(transferId) {
    const result = await Swal.fire({
        title: '確定要刪除嗎？',
        text: "刪除後此 PDF 檔案將永久移除！",
        icon: 'warning',
        showCancelButton: true,
        confirmButtonColor: '#dc3545',
        cancelButtonColor: '#6c757d',
        confirmButtonText: '確定刪除',
        cancelButtonText: '取消'
    });

    if (result.isConfirmed) {
        try {
            const res = await fetch('/api/transfers/' + encodeURIComponent(transferId), { method: 'DELETE' });
            const data = await readJson(res);
            if (res.ok) {
                Swal.fire({
                    icon: 'success',
                    title: '已刪除',
                    timer: 1000,
                    showConfirmButton: false
                }).then(() => {
                    location.reload();
                });
            } else {
                Swal.fire('錯誤', data.message || '刪除失敗', 'error');
            }
        } catch (e) {
            Swal.fire('錯誤', '系統連線異常', 'error');
        }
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

    if (action === 'batch_delete') {
        Swal.fire({
            title: '確定要刪除選取的紀錄嗎？',
            text: '刪除後將無法復原。',
            icon: 'warning',
            showCancelButton: true,
            confirmButtonColor: '#d33',
            cancelButtonColor: '#6c757d',
            confirmButtonText: '確定刪除',
            cancelButtonText: '取消'
        }).then(async (result) => {
            if (!result.isConfirmed) return;
            let successCount = 0;
            for (const cb of checkboxes) {
                const res = await fetch('/api/transfers/' + encodeURIComponent(cb.value), { method: 'DELETE' });
                if (res.ok) successCount += 1;
            }
            flashAndReload('success', `成功刪除 ${successCount} 筆紀錄`);
        });
    } else if (action === 'batch_download') {
        const ids = [...checkboxes].map(cb => cb.value).filter(id => {
            const link = document.getElementById(`download-btn-${id}`);
            return link && !link.classList.contains('disabled');
        });
        if (ids.length === 0) {
            Swal.fire({ icon: 'warning', title: '選取的紀錄尚無可下載的檔案', showConfirmButton: false, timer: 2000 });
            return;
        }
        const form = el('form');
        form.method = 'post';
        form.action = '/api/transfers/batch_download';
        const input = el('input');
        input.type = 'hidden';
        input.name = 'ids';
        input.value = ids.join(',');
        form.append(input);
        document.body.append(form);
        form.submit();
        form.remove();
    }
}

sortSelect.value = sortKey;
sortSelect.addEventListener('change', () => {
    const url = new URL(location.href);
    url.searchParams.set('sort_by', sortSelect.value);
    location.href = url.toString();
});

showStoredFlash(1500);
loadPage();
