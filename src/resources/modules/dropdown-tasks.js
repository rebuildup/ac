// dropdown-tasks — port of Greasy Fork #529085 "AtCoder Dropdown
// Tasks" (magurofly, CC0-1.0, version 2026-07-04).
//
// On contest pages, hovering the 問題 nav tab reveals a dropdown list
// of every task, fetched once from the contest's tasks page. The
// current task is highlighted and scrolled into view on first hover.
//
// Port notes:
//  - upstream read `unsafeWindow.contestScreenName`; content scripts
//    cannot see page globals, so the contest id is taken from the URL
//    path segment instead (identical value on atcoder.jp).
//  - upstream used adoptedStyleSheets; kept as-is.
//  - destroy() removes every node/stylesheet this module added.

'use strict';

(function () {
    const ID = 'dropdown-tasks';
    let cleanup = null;
    let active = false;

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

    atcModules.register(ID, {
        init() {
            active = true;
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

            fetch(`/contests/${encodeURIComponent(contestId)}/tasks`, {
                credentials: 'same-origin',
            })
                .then((res) => {
                    if (!res.ok) throw new Error(`tasks fetch: ${res.status}`);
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
                    if (currentLink) {
                        tasksTab.addEventListener(
                            'mouseenter',
                            () => currentLink.scrollIntoView({ block: 'nearest' }),
                            { once: true }
                        );
                    }
                })
                .catch((error) =>
                    console.warn(`[atc-module:${ID}] tasks fetch failed`, error)
                );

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
            if (cleanup) {
                cleanup();
                cleanup = null;
            }
        },
    });
})();
