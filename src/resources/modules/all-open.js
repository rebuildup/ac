// all-open — clean-room reimplementation of the behavior of
// Greasy Fork #387471 "atcoder_all_open" v1.0.9 (hotman; license
// field verified empty via the Greasy Fork API on 2026-12-24).
// The upstream script declares no license on Greasy Fork and is
// all-rights-reserved, so this file was written independently
// against the documented behavior; no upstream source code is
// included.
//
// Adds a 全ての問題 tab next to the 問題 tab on contest pages.
// Clicking it opens every task page (up to 20) in new tabs.
//
// Port notes:
//  - upstream chained through an intermediate `?all_open=yes` page so
//    the tab-opening ran without a user gesture; modern Chrome blocks
//    those window.open calls. This port fetches the official
//    /contests/<id>/tasks page for the authoritative task list and
//    asks the service worker to create the tabs (chrome.tabs.create
//    is not popup-limited), so the burst works from any contest
//    page — not only pages that happen to render a task table.
//  - upstream read "the first .table-striped table"; this port parses
//    the official tasks document and keeps only links whose path is
//    exactly /contests/<id>/tasks/<label>.
//  - Empty result, fetch failure and partial tab failure are shown
//    in the tab label and stay retryable; nothing is marked opened
//    before tabs actually exist.

'use strict';

(function () {
    const ID = 'all-open';
    const MAX_TASKS = 20;
    let addedLi = null;
    let addedLink = null;
    let opening = false;
    // Bumped on destroy; an in-flight open must not create tabs or
    // touch DOM that belongs to a later generation.
    let generation = 0;

    function contestId() {
        const m = /^\/contests\/([^/]+)/.exec(window.location.pathname || '');
        return m ? m[1] : null;
    }

    // Authoritative task list: the official tasks page for THIS
    // contest, parsed same-origin. Returns absolute URLs.
    async function officialTaskLinks() {
        const id = contestId();
        if (!id) return [];
        const res = await fetch(`/contests/${id}/tasks`, {
            credentials: 'same-origin',
        });
        if (!res.ok) throw new Error(`tasks fetch: ${res.status}`);
        // A login/redirect landing must never be parsed as a task list.
        // Both origin and path are checked: a same-path URL on another
        // origin is just as disqualifying as a redirect.
        const finalUrl = new URL(res.url);
        if (
            finalUrl.origin !== window.location.origin ||
            !finalUrl.pathname.startsWith(`/contests/${id}/tasks`)
        ) {
            throw new Error(`tasks fetch landed on ${finalUrl.href}`);
        }
        const doc = new DOMParser().parseFromString(
            await res.text(),
            'text/html'
        );
        const re = new RegExp(
            `^/contests/${id.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/tasks/[^/]+/?$`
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
            const href = u.href;
            if (seen.has(href)) continue;
            seen.add(href);
            links.push(href);
            if (links.length >= MAX_TASKS) break;
        }
        return links;
    }

    function paint(link, text) {
        if (addedLink === link) link.textContent = text;
    }

    async function onClick(event) {
        event.preventDefault();
        if (opening) return;
        opening = true;
        const link = addedLink;
        const gen = generation;
        const live = () => addedLink === link && gen === generation;
        link.classList.add('disabled');
        paint(link, '全ての問題（取得中…）');
        try {
            const links = await officialTaskLinks();
            // OFF (or a re-ON that rebuilt the tab) while the fetch was
            // in flight: do not open tabs or write to the new DOM.
            if (!live()) return;
            if (links.length === 0) {
                paint(link, '全ての問題（問題が見つかりません）');
                return;
            }
            const res = await chrome.runtime.sendMessage({
                type: 'atc-open-tabs',
                urls: links,
            });
            if (!live()) return;
            const opened = res && typeof res.opened === 'number' ? res.opened : 0;
            if (opened === 0) {
                paint(link, '全ての問題（オープン失敗・再試行）');
                return;
            }
            const failed = links.length - opened;
            paint(
                link,
                failed > 0
                    ? `全ての問題（${opened}/${links.length}件オープン）`
                    : `全ての問題（${opened}件オープン済み）`
            );
        } catch (error) {
            console.warn(`[atc-module:${ID}] open failed`, error);
            paint(link, '全ての問題（失敗・再試行）');
        } finally {
            if (live()) {
                opening = false;
                link.classList.remove('disabled');
            }
        }
    }

    atcModules.register(ID, {
        init() {
            const path = window.location.pathname || '';
            // Contest pages only: /contests/<id> and subpages that carry
            // the nav tabs, excluding the bare index/archive.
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
            generation += 1;
            if (addedLi) {
                addedLi.remove();
                addedLi = null;
                addedLink = null;
            }
            opening = false;
        },
    });
})();
