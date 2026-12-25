(async function () {
    const links = document.querySelectorAll('#navbarNav a.nav-link');
    links.forEach(link => { if (location.pathname.startsWith(link.getAttribute('href'))) link.classList.add('active'); });
    const list = document.querySelector('#notifItems'), badge = document.querySelector('#notifBadge');
    function renderNotifications() {
        if (!list) return;
        let items = [];
        try { const saved = JSON.parse(localStorage.getItem('sys_notifications') || '[]'); if (Array.isArray(saved)) items = saved; } catch (_) {}
        const read = Number(localStorage.getItem('sys_notifs_read_count') || 0);
        if (badge) badge.classList.toggle('d-none', items.length <= read);
        list.replaceChildren();
        if (!items.length) { const row=document.createElement('li'); row.className='text-center text-muted small py-3'; row.textContent='目前沒有新通知'; list.append(row); }
        else for (const item of items.slice().reverse()) { const row=document.createElement('li');row.className='dropdown-item text-wrap border-bottom py-2 small';row.textContent=`${item.title || ''} ${item.time || ''}`;list.append(row); }
    }
    window.clearNotifs = () => { localStorage.removeItem('sys_notifications'); localStorage.setItem('sys_notifs_read_count','0'); renderNotifications(); };
    document.querySelector('#notifDropdown')?.addEventListener('show.bs.dropdown', () => { try { const items=JSON.parse(localStorage.getItem('sys_notifications') || '[]');localStorage.setItem('sys_notifs_read_count',String(items.length));renderNotifications(); } catch (_) {} });
    renderNotifications();
    try {
        const response = await fetch('/api/profile/summary');
        if (!response.ok) return;
        const user = await response.json();
        document.querySelector('#nav-name').textContent = user.name;
        document.querySelector('#nav-avatar').textContent = Array.from(user.name || 'U')[0];
        document.querySelector('#nav-id').textContent = user.user_id;
        document.querySelector('#nav-position').textContent = user.position;
        window.__isAdmin = user.position === 'Admin' || user.position === 'CTR';
        document.querySelectorAll('.admin-placeholder,.admin-control').forEach(item => item.classList.toggle('d-none', !window.__isAdmin));
        document.dispatchEvent(new CustomEvent('rust-user-ready', { detail: user }));
    } catch (_) {}
})();

