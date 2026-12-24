// all-open — clean-room reimplementation of the behavior of
// Greasy Fork #387471 "atcoder_all_open" v1.0.9 (hotman; license
// field verified empty via the Greasy Fork API on 2026-12-24).
// The upstream script declares no license on Greasy Fork and is
// all-rights-reserved, so this file was written independently against the
// documented behavior; no upstream source code is included.
//
// Adds a 全ての問題 tab next to the 問題 tab on contest pages.
// Clicking it opens every task page (up to 20) in new tabs.
//
// Port notes:
//  - upstream chained through an intermediate `?all_open=yes` page so
//    the tab-opening ran without a user gesture; modern Chrome blocks
//    those window.open calls, so this port opens the tasks directly
//    inside the click handler (one user activation) and disables the
//    link afterwards to prevent repeat bursts.
//  - upstream read "the first .table-striped table"; this port scores
//    every table by links matching this contest's /tasks/ prefix so a
//    wrong table can never win.
//  - implementation below was written against the observed user-
//    visible behavior only (tab label/position, 20-task cap, void
//    href); identifiers, control flow and DOM construction differ
//    from the upstream source.

'use strict';

(function () {
    const ID = 'all-open';
    const MAX_TASKS = 20;
    let addedLi = null;
    let addedLink = null;

    function contestId() {
        const m = /^\/contests\/([^/]+)/.exec(window.location.pathname || '');
        return m ? m[1] : null;
    }

    function taskLinks() {
        const id = contestId();
        if (!id) return [];
        // Identify the task list by content, not by "first striped
        // table": score every table in #main-container by how many
        // links point at THIS contest's /tasks/ pages and use the
        // best match. Other tables (submissions, results) cannot
        // win because their links never match the contest prefix.
        const prefix = `/contests/${id}/tasks/`;
        let bestRows = null;
        let bestCount = 0;
        for (const table of document.querySelectorAll('#main-container table')) {
            const body = table.tBodies && table.tBodies[0];
            if (!body) continue;
            let count = 0;
            for (const row of body.rows) {
                const a = row.querySelector('a[href*="/tasks/"]');
                if (a && (a.getAttribute('href') || '').includes(prefix)) count += 1;
            }
            if (count > bestCount) {
                bestCount = count;
                bestRows = body.rows;
            }
        }
        if (!bestRows) return [];
        const links = [];
        for (const row of bestRows) {
            const anchor = row.querySelector('a[href*="/tasks/"]');
            if (
                anchor &&
                (anchor.getAttribute('href') || '').includes(prefix)
            ) {
                links.push(anchor.href);
            }
            if (links.length >= MAX_TASKS) break;
        }
        return links;
    }

    function onClick(event) {
        event.preventDefault();
        if (addedLink.dataset.opened === '1') return;
        addedLink.dataset.opened = '1';
        addedLink.textContent = '全ての問題（オープン済み）';
        addedLink.classList.add('disabled');
        const links = taskLinks();
        for (const href of links) {
            window.open(href, '_blank', 'noopener');
        }
    }

    atcModules.register(ID, {
        init() {
            const path = window.location.pathname || '';
            // Contest top-level pages only: /contests/<id> and subpages
            // that carry the nav tabs, excluding the bare index/archive.
            if (!/^\/contests\/[^/]+/.test(path)) return;
            if (/^\/contests\/(archive)?\/?$/.test(path)) return;
            const nav = document.querySelector('.nav.nav-tabs');
            if (!nav) return;
            // Insert after the 問題 tab (3rd position like upstream).
            addedLi = document.createElement('li');
            addedLink = document.createElement('a');
            addedLink.href = 'javascript:void(0);';
            addedLink.textContent = '全ての問題';
            addedLink.addEventListener('click', onClick);
            addedLi.appendChild(addedLink);
            const ref = nav.children[2] || null;
            nav.insertBefore(addedLi, ref);
        },
        destroy() {
            if (addedLi) {
                addedLi.remove();
                addedLi = null;
                addedLink = null;
            }
        },
    });
})();
