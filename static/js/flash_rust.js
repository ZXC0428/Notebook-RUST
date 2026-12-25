// Flask 的 flash() 會在重新導向後以 SweetAlert 顯示訊息；Rust 版用 sessionStorage 達到相同效果。
function flashAndReload(category, message) {
    sessionStorage.setItem('rust_flash', JSON.stringify([category, message]));
    location.reload();
}

function showStoredFlash(timer) {
    const saved = sessionStorage.getItem('rust_flash');
    if (!saved) return;
    sessionStorage.removeItem('rust_flash');
    try {
        const [category, message] = JSON.parse(saved);
        Swal.fire({
            icon: category === 'success' ? 'success' : 'error',
            title: message,
            showConfirmButton: false,
            timer: timer || 1500
        });
    } catch (_) { /* 忽略格式錯誤的訊息 */ }
}

async function readJson(response) {
    try { return await response.json(); } catch (_) { return {}; }
}
