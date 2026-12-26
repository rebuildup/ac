// problem-nav — merged problem navigation for contest pages
// (replaces the old dropdown-tasks + all-open modules, #859).
//
// Combines two upstream ports:
//  - dropdown part: Greasy Fork #529085 "AtCoder Dropdown Tasks"
//    (magurofly, CC0-1.0, version 2026-07-04).
//  - bulk-open part: clean-room reimplementation of Greasy Fork
//    #387471 "atcoder_all_open" v1.0.9 (hotman; license field
//    verified empty via the Greasy Fork API on 2026-12-24 —
//    all-rights-reserved, written independently, no upstream source
//    included).
//
// Hovering the 問題 nav tab reveals a dropdown of every task, fetched
// once from the official /contests/<id>/tasks page; the current task
// is highlighted. In `list-open` mode the menu also carries an
// explicit「すべて開く」item that opens up to 20 task pages via the
// service worker (chrome.tabs.create is not popup-limited). The
// native nav tab is untouched and multi-tab opening only ever
// happens on an explicit click; caps and partial failures stay
// visible in the item label, and a failed tasks fetch leaves a
// retry item in the menu.
//
// Port notes:
//  - contest id comes from the URL path (content scripts cannot see
//    page globals; upstream read unsafeWindow.contestScreenName).
//  - upstream all-open chained through an intermediate
//    `?all_open=yes` page; this port asks the service worker to
//    create the tabs instead, so the burst works from any contest
//    page.
//  - destroy() removes every node/stylesheet this module added and
//    invalidates any in-flight open.

'use strict';

(function () {
    const ID = 'problem-nav';
    const MAX_TASKS = 20;
    let cleanup = null;
    let active = false;
    // Bumped on destroy; an in-flight open must not create tabs or
    // touch DOM that belongs to a later generation.
    let generation = 0;

    function contestIdFromPath() {
        const match = /^\/contests\/([^/]+)/.exec(window.location.pathname || '');
        return match ? decodeURIComponent(match[1]) : null;
    }

    function currentTaskUrl() {
        const path = window.location.pathname || '';
        const match = /^\/contests\/[^/]+\/tasks\/[^/?]+/.exec(path);
        if (match) return window.location.origin + match[0];
        if (/^\/contests\/[^/]+\/submissions\/\d+/.test(path)) {
            const link = document.querySelector(
                '#main-container table:has(time) > tbody > tr:nth-child(2) > td > a'
            );
            if (link) return link.href;
            return null;
        }
        if (/^\/contests\/[^/]+\/editorial\/\d+/.test(path)) {
            const link = document.querySelector(
                '#main-container > div.row > div:nth-child(2) > h2 > a'
            );
            if (link) return link.href;
        }
        return null;
    }

    // Authoritative task links: same-origin anchors on the official
    // tasks document whose path is exactly
    // /contests/<id>/tasks/<label>, deduped and capped.
    function taskLinksFromDoc(doc, contestId, cap) {
        const re = new RegExp(
            `^/contests/${contestId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/tasks/[^/]+/?$`
        );
        const seen = new Set();
        const links = [];
        for (const a of doc.querySelectorAll('a[href]')) {
            let u;
            try {
                u = new URL(a.getAttribute('href'), window.location.origin);
            } catch {
                continue;
            }
            if (u.origin !== window.location.origin) continue;
            if (!re.test(u.pathname)) continue;
            if (seen.has(u.href)) continue;
            seen.add(u.href);
            links.push(u.href);
            if (links.length >= cap) break;
        }
        return links;
    }

    atcModules.register(ID, {
        init({ settings } = {}) {
            active = true;
            const mode = settings && settings.mode === 'list' ? 'list' : 'list-open';
            const contestId = contestIdFromPath();
            const navTabs = document.getElementById('contest-nav-tabs');
            if (!contestId || !navTabs) return;
            const tasksTab = navTabs.querySelector('ul > li:nth-child(2)');
            const tabLink = tasksTab && tasksTab.querySelector('a');
            if (!tasksTab || !tabLink) return;

            const created = [];
            const rect = navTabs.getBoundingClientRect();
            const sheet = new CSSStyleSheet();
            sheet.replaceSync(`
.atcoder-dropdown-tasks:hover .dropdown-menu {
  display: block;
  overflow: auto;
  max-height: calc(100vh - ${rect.top}px - ${rect.height}px - 2em);
}
.atcoder-dropdown-tasks li {
  font-family: monospace;
}
.atcoder-dropdown-tasks li.current-task {
  background-color: #eeeeee;
  font-weight: bold;
}
.atcoder-dropdown-tasks li.current-task.bg-success {
  background-color: #dee7db;
  font-weight: bold;
}
.atcoder-dropdown-tasks li.current-task.bg-warning {
  background-color: #f0e5dc;
  font-weight: bold;
}
.atcoder-dropdown-tasks li.current-task a {
  font-weight: bold;
  padding-left: calc(18px - 1em);
}
.atcoder-dropdown-tasks li.current-task a::before {
  content: "\\u25b6";
  padding-right: 2px;
}
.atcoder-dropdown-tasks li.atc-pn-openall {
  border-top: 1px solid #ddd;
  margin-top: 4px;
  padding-top: 4px;
}
.atcoder-dropdown-tasks li.atc-pn-openall a {
  font-family: sans-serif;
  font-weight: bold;
}
.atcoder-dropdown-tasks li.atc-pn-openall.disabled a {
  color: #999;
  pointer-events: none;
}
.atcoder-dropdown-tasks li.atc-pn-retry {
  border-top: 1px solid #ddd;
  margin-top: 4px;
  padding-top: 4px;
}
.atcoder-dropdown-tasks li.atc-pn-retry a {
  font-family: sans-serif;
  font-weight: bold;
  color: #c0392b;
}
`);
            document.adoptedStyleSheets.push(sheet);

            tasksTab.classList.add('atcoder-dropdown-tasks');
            const caret = document.createElement('span');
            caret.className = 'caret';
            tabLink.appendChild(caret);
            created.push(caret);

            const menu = document.createElement('ul');
            menu.className = 'dropdown-menu';
            tasksTab.appendChild(menu);
            created.push(menu);

            const wanted = currentTaskUrl();
            let currentLink = null;
            let openAllLi = null;
            let openAllLink = null;
            let opening = false;

            function paintOpenAll(text) {
                if (openAllLink) openAllLink.textContent = text;
            }

            async function onOpenAll(event) {
                event.preventDefault();
                if (opening || !taskLinks.length) return;
                opening = true;
                const gen = generation;
                const live = () =>
                    active && openAllLink && gen === generation;
                openAllLi.classList.add('disabled');
                paintOpenAll('すべて開く（取得中…）');
                try {
                    const res = await chrome.runtime.sendMessage({
                        type: 'atc-open-tabs',
                        urls: taskLinks,
                    });
                    if (!live()) return;
                    const opened =
                        res && typeof res.opened === 'number' ? res.opened : 0;
                    if (opened === 0) {
                        paintOpenAll('すべて開く（失敗・再試行）');
                        return;
                    }
                    const failed = taskLinks.length - opened;
                    paintOpenAll(
                        failed > 0
                            ? `すべて開く（${opened}/${taskLinks.length}件）`
                            : `すべて開く（${opened}件オープン済み）`
                    );
                } catch (error) {
                    console.warn(`[atc-module:${ID}] open failed`, error);
                    paintOpenAll('すべて開く（失敗・再試行）');
                } finally {
                    if (live()) {
                        opening = false;
                        openAllLi.classList.remove('disabled');
                    }
                }
            }

            let taskLinks = [];

            function loadTasks() {
                fetch(`/contests/${encodeURIComponent(contestId)}/tasks`, {
                    credentials: 'same-origin',
                })
                .then((res) => {
                    if (!res.ok) throw new Error(`tasks fetch: ${res.status}`);
                    // A login/redirect landing must never be parsed as a
                    // task list: check origin AND path.
                    const finalUrl = new URL(res.url);
                    if (
                        finalUrl.origin !== window.location.origin ||
                        !finalUrl.pathname.startsWith(
                            `/contests/${contestId}/tasks`
                        )
                    ) {
                        throw new Error(`tasks fetch landed on ${finalUrl.href}`);
                    }
                    return res.text();
                })
                .then((html) => {
                    if (!active || !menu.isConnected) return;
                    const doc = new DOMParser().parseFromString(html, 'text/html');
                    const rows = doc.querySelectorAll(
                        '#main-container > div.row > div:nth-child(2) > ' +
                            'div.panel.panel-default.table-responsive > table > tbody > tr'
                    );
                    for (const row of rows) {
                        const cells = row.cells;
                        if (cells.length < 2) continue;
                        const taskNum = cells[0].textContent.trim();
                        const taskName = cells[1].textContent.trim();
                        const anchor = cells[0].querySelector('a');
                        if (!anchor) continue;
                        const link = document.createElement('a');
                        link.href = anchor.href;
                        link.textContent = `${taskNum} - ${taskName}`;
                        const li = document.createElement('li');
                        li.appendChild(link);
                        if (wanted && anchor.href === wanted) {
                            li.classList.add('current-task');
                            currentLink = link;
                        }
                        menu.appendChild(li);
                    }
                    taskLinks = taskLinksFromDoc(doc, contestId, MAX_TASKS);
                    if (mode === 'list-open') {
                        openAllLi = document.createElement('li');
                        openAllLi.className = 'atc-pn-openall';
                        openAllLink = document.createElement('a');
                        openAllLink.href = 'javascript:void(0);';
                        openAllLink.textContent =
                            taskLinks.length > 0
                                ? `すべて開く（最大${MAX_TASKS}件）`
                                : 'すべて開く（問題が見つかりません）';
                        openAllLink.addEventListener('click', onOpenAll);
                        openAllLi.appendChild(openAllLink);
                        menu.appendChild(openAllLi);
                        created.push(openAllLi);
                    }
                    if (currentLink) {
                        tasksTab.addEventListener(
                            'mouseenter',
                            () => currentLink.scrollIntoView({ block: 'nearest' }),
                            { once: true }
                        );
                    }
                })
                .catch((error) => {
                    console.warn(`[atc-module:${ID}] tasks fetch failed`, error);
                    // Keep a visible retry path: the bulk-open contract
                    // requires failure -> retry, and an empty dropdown
                    // would hide that the fetch ever ran.
                    if (!active || !menu.isConnected) return;
                    const li = document.createElement('li');
                    li.className = 'atc-pn-retry';
                    const a = document.createElement('a');
                    a.href = 'javascript:void(0);';
                    a.textContent = '問題一覧の取得に失敗 — 再試行';
                    a.addEventListener('click', (event) => {
                        event.preventDefault();
                        li.remove();
                        loadTasks();
                    });
                    li.appendChild(a);
                    menu.appendChild(li);
                    created.push(li);
                });
            }
            loadTasks();

            cleanup = () => {
                for (const node of created) node.remove();
                tasksTab.classList.remove('atcoder-dropdown-tasks');
                const index = document.adoptedStyleSheets.indexOf(sheet);
                if (index >= 0) {
                    document.adoptedStyleSheets = document.adoptedStyleSheets.filter(
                        (_, i) => i !== index
                    );
                }
            };
        },
        destroy() {
            active = false;
            generation += 1;
            if (cleanup) {
                cleanup();
                cleanup = null;
            }
        },
    });
})();
