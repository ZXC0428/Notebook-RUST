// Rust 版首頁：畫面與 Notebook-Flask 的 index.html / index.js 相同，資料改由 /api/home 取得。
const dropZone = document.getElementById('dropZone');
const fileInput = document.getElementById('pdfInput');
const overlay = document.getElementById('loadingOverlay');
const loadingText = document.getElementById('loadingText');
const docItems = document.getElementById('doc-items');
const fileList = document.getElementById('file-list');

function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

function icon(className) {
    const node = el('i', className);
    node.setAttribute('aria-hidden', 'true');
    return node;
}

function renderDocuments(documents) {
    docItems.replaceChildren();
    if (!documents.length) {
        const empty = el('div', 'text-center py-5 text-muted bg-light rounded-3 h-100 d-flex flex-column justify-content-center align-items-center border border-dashed');
        empty.append(el('i', 'bi bi-folder2-open display-4 mb-3 text-secondary opacity-25'), el('p', 'mb-0 small', '目前尚無可編輯的文件'));
        docItems.append(empty);
        return;
    }
    for (const doc of documents) {
        const card = el('div', 'card shadow-sm doc-item transition-all');
        card.style.cssText = 'cursor: pointer; transition: transform 0.2s, box-shadow 0.2s;';
        card.addEventListener('mouseover', () => { card.classList.add('shadow'); card.style.transform = 'translateY(-2px)'; });
        card.addEventListener('mouseout', () => { card.classList.remove('shadow'); card.style.transform = 'translateY(0)'; });

        const body = el('div', 'card-body p-2 px-3 d-flex justify-content-between align-items-center');
        body.addEventListener('click', (event) => doc_tool('edit', doc, event));

        const left = el('div', 'd-flex align-items-center gap-3 overflow-hidden flex-grow-1');
        left.style.minWidth = '0';
        const pdfIcon = el('div', 'bg-danger bg-opacity-10 rounded p-1 text-danger flex-shrink-0');
        pdfIcon.append(el('i', 'bi bi-file-earmark-pdf fs-5'));
        const titleRow = el('div', 'd-flex align-items-center gap-2 overflow-hidden flex-grow-1');
        titleRow.style.minWidth = '0';
        const name = el('span', 'text-truncate fw-medium text-dark', doc.name);
        name.title = doc.name;
        name.style.fontSize = '0.9rem';
        const pages = el('span', 'badge bg-secondary bg-opacity-10 text-secondary border border-secondary fw-normal flex-shrink-0', `${doc.pages} 頁`);
        pages.style.fontSize = '0.75rem';
        titleRow.append(name, pages);
        left.append(pdfIcon, titleRow);

        const right = el('div', 'd-flex align-items-center flex-shrink-0 ms-3 gap-3');
        const time = el('span', 'text-muted text-nowrap');
        time.style.fontSize = '0.8rem';
        time.append(el('i', 'bi bi-clock me-1'), document.createTextNode(doc.time));
        const remove = el('button', 'btn btn-sm btn-outline-danger border-0 flex-shrink-0');
        remove.title = '刪除檔案';
        remove.append(el('i', 'bi bi-trash3'));
        remove.addEventListener('click', (event) => { event.stopPropagation(); doc_tool('delete', doc, event); });
        right.append(time, remove);

        body.append(left, right);
        card.append(body);
        docItems.append(card);
    }
}

function renderRecords(records) {
    fileList.replaceChildren();
    if (!records.length) {
        const empty = el('div', 'empty-records');
        empty.append(icon('bi bi-journal-x'), el('p', '', '目前尚無筆記轉移紀錄'));
        fileList.append(empty);
        return;
    }
    for (const record of records) {
        const article = el('article', 'record-card list-item');

        const documentPart = el('div', 'record-card__document');
        const recordIcon = el('div', 'record-card__icon bg-warning-subtle border-warning');
        recordIcon.append(icon('bi bi-journal-arrow-up text-dark'));
        const info = el('div');
        const title = el('h6', '', record.name);
        title.title = record.name;
        const versions = el('p');
        const versionText = el('span');
        versionText.append(document.createTextNode(`${record.old || '原始版本'} `), icon('bi bi-arrow-right'), document.createTextNode(` ${record.new || '目標版本'}`));
        versions.append(versionText);
        info.append(title, versions);
        documentPart.append(recordIcon, info);

        const action = el('div', 'record-card__action d-flex align-items-center gap-3 justify-content-between');
        const time = el('span', 'text-muted small text-nowrap');
        time.append(icon('bi bi-clock me-1'), document.createTextNode(record.time));
        const holder = el('div');
        const result = String(record.result || '');
        if (result === 'PROCESSING' || result === 'QUEUED') {
            holder.append(el('span', 'record-status record-status--processing', '處理中'));
        } else if (result === 'ERROR' || !result.toLowerCase().endsWith('.pdf')) {
            holder.append(el('span', 'record-status record-status--error', '轉移失敗'));
        } else {
            const link = el('a', 'btn btn-dark bg-dark text-white border-dark', '下載結果 ');
            link.href = '/api/transfers/' + encodeURIComponent(record.id);
            link.append(icon('bi bi-download ms-1'));
            holder.append(link);
        }
        action.append(time, holder);

        article.append(documentPart, action);
        fileList.append(article);
    }
}

async function loadHome() {
    try {
        const response = await fetch('/api/home');
        if (response.status === 401) { location.href = '/login'; return; }
        if (!response.ok) throw new Error('讀取首頁資料失敗');
        const data = await response.json();
        renderDocuments(data.documents || []);
        renderRecords(data.history || []);
    } catch (err) {
        console.error(err);
        alert('錯誤：' + err.message);
    }
}

// 拖曳上傳
dropZone.addEventListener('click', () => fileInput.click());
dropZone.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); fileInput.click(); }
});
dropZone.addEventListener('dragover', (e) => {
    e.preventDefault();
    dropZone.classList.add('drag-over');
});
dropZone.addEventListener('dragleave', (e) => {
    e.preventDefault();
    dropZone.classList.remove('drag-over');
});
dropZone.addEventListener('drop', (e) => {
    e.preventDefault();
    dropZone.classList.remove('drag-over');
    if (e.dataTransfer.files.length > 0) {
        handleUpload(e.dataTransfer.files[0]);
    }
});
fileInput.addEventListener('change', (e) => {
    if (e.target.files.length > 0) {
        handleUpload(e.target.files[0]);
    }
});

function openEditor(doc, mods) {
    localStorage.setItem('currentPdfSession', JSON.stringify({
        doc_id: doc.id,
        pdf_name: doc.id + '.pdf',
        original_name: doc.name,
        total_pages: doc.pages,
        mods: mods || {}
    }));
    window.location.href = '/edit';
}

// 處理檔案上傳
async function handleUpload(file) {
    if (file.type !== 'application/pdf') {
        alert('上傳錯誤：請上傳 PDF 檔案！');
        return;
    }

    loadingText.textContent = '正在上傳PDF中...';
    overlay.style.display = 'flex';

    const fd = new FormData();
    fd.append('pdf', file);

    try {
        const response = await fetch('/api/documents', { method: 'POST', body: fd });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.message || '伺服器回應錯誤');
        // 與 Flask 相同：上傳後直接進入編輯模式
        openEditor({ id: data.id, name: data.name || file.name, pages: data.pages }, {});
    } catch (err) {
        console.error(err);
        alert('上傳失敗，請檢查網路或檔案大小。');
        overlay.style.display = 'none';
        fileInput.value = '';
    }
}

// 工具庫
async function doc_tool(actionType, doc, event) {
    if (event) {
        event.stopPropagation();
    }

    if (actionType === 'delete') {
        if (!confirm('確定要刪除這份文件嗎？')) {
            return;
        }
        loadingText.textContent = '正在刪除文件...';
    } else {
        loadingText.textContent = '正在讀取文件與標註紀錄...';
    }

    overlay.style.display = 'flex';

    try {
        if (actionType === 'delete') {
            const response = await fetch('/api/documents/' + encodeURIComponent(doc.id), { method: 'DELETE' });
            const result = await response.json().catch(() => ({}));
            if (!response.ok) throw new Error(result.message || `伺服器錯誤 (${response.status})`);
            alert('刪除成功！');
            window.location.reload();
        } else {
            const response = await fetch('/api/documents/' + encodeURIComponent(doc.id) + '/notes');
            if (!response.ok) throw new Error(`伺服器錯誤 (${response.status})`);
            openEditor(doc, await response.json());
        }
    } catch (err) {
        console.error(err);
        alert('錯誤：' + err.message);
        overlay.style.display = 'none';
    }
}

// --- 搜尋 ---
document.getElementById('searchInput').addEventListener('keyup', function (e) {
    const term = e.target.value.toLowerCase();
    document.querySelectorAll('.list-item').forEach(item => {
        const title = item.querySelector('h6').textContent.toLowerCase();
        item.style.display = title.includes(term) ? 'flex' : 'none';
    });
});

loadHome();
