// Rust 版文件版本頁：畫面與 Notebook-Flask 的 docVersion.html / docVersion.js 相同，資料改由 /api/versions 取得。
const versionList = document.getElementById('versionList');
const sortSelect = document.getElementById('sort_by');
const sortKey = new URLSearchParams(location.search).get('sort_by') || 'UploadTime';
let versions = [];

function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

function sortVersions(list, key) {
    const text = (v) => String(v ?? '');
    const compare = {
        FileName: (a, b) => text(a.file_name).localeCompare(text(b.file_name), 'zh-Hant'),
        Version: (a, b) => text(a.version).localeCompare(text(b.version), 'zh-Hant'),
        Pages: (a, b) => a.pages - b.pages,
        Size: (a, b) => a.size - b.size,
        UploadTime: (a, b) => text(a.upload_time).localeCompare(text(b.upload_time)),
    }[key] || ((a, b) => text(a.upload_time).localeCompare(text(b.upload_time)));
    // /api/versions 依上傳時間由新到舊；先反轉，穩定排序下同分項目即與 Flask 的 ASC 排序相同。
    return list.slice().reverse().sort(compare);
}

function infoItem(label, value) {
    const item = el('div');
    const l = el('span', '', label);
    l.style.fontSize = '0.8rem';
    item.append(l, el('span', 'text-dark fw-bold', value));
    return item;
}

function render() {
    versionList.replaceChildren();
    if (!versions.length) {
        const empty = el('div', 'col-12 text-center py-5');
        empty.append(el('i', 'bi bi-inbox fs-1 text-muted d-block mb-3'), el('span', 'text-muted', '目前尚無任何文件資料'));
        versionList.append(empty);
        return;
    }
    for (const doc of sortVersions(versions, sortKey)) {
        const col = el('div', 'col-12');
        const card = el('div', 'card doc-card transition-all border shadow-sm rounded-3');
        const body = el('div', 'card-body p-3 p-md-4 d-flex flex-column flex-md-row align-items-md-center gap-3');

        const check = el('div', 'form-check');
        const box = el('input', 'form-check-input custom-gray-check doc-checkbox');
        box.type = 'checkbox';
        box.name = 'doc_ids';
        box.value = doc.id;
        check.append(box);

        const pdfIcon = el('div', 'bg-danger bg-opacity-10 rounded-3 p-2 d-flex align-items-center justify-content-center flex-shrink-0');
        pdfIcon.style.cssText = 'width: 50px; height: 50px;';
        pdfIcon.append(el('i', 'bi bi-file-earmark-pdf fs-3 text-danger'));

        const info = el('div', 'flex-grow-1 overflow-hidden ms-md-2');
        const first = el('div', 'd-flex align-items-center mb-2 gap-2 flex-wrap');
        const name = el('h6', 'fw-bold mb-0 text-dark text-truncate', doc.file_name);
        name.style.maxWidth = '100%';
        name.title = doc.file_name;
        first.append(
            name,
            el('span', 'badge bg-warning text-dark border fw-normal px-2 py-1', doc.version || ''),
            el('small', 'text-muted ms-2', `${doc.pages} 頁 • ${(Number(doc.size || 0) / 1024).toFixed(1)} KB`)
        );
        const second = el('div', 'd-flex flex-wrap gap-4 small text-muted');
        second.append(infoItem('作者：', doc.author || ''), infoItem('上傳者：', doc.uploader || ''), infoItem('發布日期：', doc.upload_time || ''));
        info.append(first, second);

        const actions = el('div', 'd-flex gap-2 ms-md-auto flex-shrink-0 mt-3 mt-md-0');
        const download = el('a', 'btn btn-sm btn-outline-success px-3', '下載');
        download.href = '/api/versions/' + encodeURIComponent(doc.id) + '?download=1';
        const preview = el('a', 'btn btn-sm btn-outline-dark px-3', '預覽');
        preview.href = '/api/versions/' + encodeURIComponent(doc.id);
        preview.target = '_blank';
        actions.append(download, preview);
        if (window.__isManager) {
            const edit = el('button', 'btn btn-sm btn-outline-primary px-3', '編輯');
            edit.type = 'button';
            edit.dataset.bsToggle = 'modal';
            edit.dataset.bsTarget = '#editModal';
            edit.dataset.id = doc.id;
            edit.dataset.filename = doc.file_name;
            edit.dataset.version = doc.version || '';
            edit.dataset.author = doc.author || '';
            const remove = el('button', 'btn btn-sm btn-outline-danger px-3', '刪除');
            remove.type = 'button';
            remove.addEventListener('click', () => confirmDelete(doc.id));
            actions.append(edit, remove);
        }

        body.append(check, pdfIcon, info, actions);
        card.append(body);
        col.append(card);
        versionList.append(col);
    }
}

async function loadVersions() {
    try {
        const response = await fetch('/api/versions');
        const data = await readJson(response);
        if (!response.ok) throw new Error(data.message || '讀取文件版本失敗');
        versions = data;
        render();
    } catch (err) {
        Swal.fire({ icon: 'error', title: err.message, showConfirmButton: false, timer: 2000 });
    }
}

async function deleteVersion(id) {
    const response = await fetch('/api/versions/' + encodeURIComponent(id), { method: 'DELETE' });
    const data = await readJson(response);
    if (!response.ok) throw new Error(data.message || '資料庫刪除失敗');
}

function confirmDelete(id) {
    Swal.fire({
        title: '確定要刪除這份文件嗎？',
        text: "刪除後此檔案將永久移除！",
        icon: 'warning',
        showCancelButton: true,
        confirmButtonText: '確定刪除',
        cancelButtonText: '取消'
    }).then(async (result) => {
        if (!result.isConfirmed) return;
        try {
            await deleteVersion(id);
            flashAndReload('success', '刪除成功！');
        } catch (err) {
            flashAndReload('error', err.message);
        }
    });
}

document.getElementById('editModal').addEventListener('show.bs.modal', function (event) {
    const button = event.relatedTarget;
    let filename = button.getAttribute('data-filename');
    if (filename.toLowerCase().endsWith('.pdf')) {
        filename = filename.slice(0, -4);
    }
    document.getElementById('modal_id').value = button.getAttribute('data-id');
    document.getElementById('modal_filename').value = filename; // 塞入沒有副檔名的檔名
    document.getElementById('modal_version').value = button.getAttribute('data-version');
    document.getElementById('modal_author').value = button.getAttribute('data-author');
});

document.getElementById('editForm').addEventListener('submit', async (event) => {
    event.preventDefault();
    const id = document.getElementById('modal_id').value;
    try {
        const response = await fetch('/api/versions/' + encodeURIComponent(id), {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                file_name: document.getElementById('modal_filename').value,
                version: document.getElementById('modal_version').value,
                author: document.getElementById('modal_author').value
            })
        });
        if (!response.ok) throw new Error();
        flashAndReload('success', '更新成功！');
    } catch (_) {
        flashAndReload('error', '更新失敗！');
    }
});

const uploadForm = document.getElementById('uploadForm');
if (uploadForm) {
    uploadForm.addEventListener('submit', async (event) => {
        event.preventDefault();
        const button = uploadForm.querySelector('button[type="submit"]');
        button.disabled = true;
        try {
            const response = await fetch('/api/versions', { method: 'POST', body: new FormData(uploadForm) });
            const data = await readJson(response);
            if (!response.ok) throw new Error(data.message);
            flashAndReload('success', '新增成功！');
        } catch (err) {
            flashAndReload('error', err.message || '新增失敗！');
        }
    });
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
            title: '未選取任何檔案',
            showConfirmButton: false,
            timer: 2000
        });
        return;
    }
    if (action !== 'batch_delete') return;
    Swal.fire({
        title: '確定要刪除選取的檔案嗎？',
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
            try { await deleteVersion(cb.value); successCount += 1; } catch (_) { /* 與 Flask 相同：只回報成功數量 */ }
        }
        flashAndReload('success', `成功刪除 ${successCount} 個檔案`);
    });
}

sortSelect.value = sortKey;
sortSelect.addEventListener('change', () => {
    const url = new URL(location.href);
    url.searchParams.set('sort_by', sortSelect.value);
    location.href = url.toString();
});

showStoredFlash(2000);
loadVersions();
