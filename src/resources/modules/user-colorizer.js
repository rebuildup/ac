// user-colorizer — port of Greasy Fork #397710 "AtCoder Submission
// User Colorizer" (morio_prog, CC0, version 1.3).
//
// On contest submission lists, colors each submitter's name by their
// current AtCoder rating band and prepends a crown for the top 100
// of the global ranking. Ranking and ratings are cached for 3 hours.
//
// Port notes:
//  - jQuery/lscache -> vanilla DOM + localStorage (same page origin,
//    same 3h TTL semantics as upstream).
//  - fetch() replaces $.ajax; requests stay same-origin on
//    atcoder.jp (/ranking HTML and /users/<name>/history/json).
//  - Request pacing (300 ms stagger) and the out-of-rank marker are
//    preserved so page load does not burst.
//  - destroy() removes every node/class this module added.

'use strict';

(function () {
    const ID = 'user-colorizer';
    const LAST_UPDATE_KEY = 'atc.user-colorizer-ranking-last-update';
    const RANKING_KEY = 'atc.user-colorizer-ranking';
    const OUT_OF_RANK = Number.MAX_VALUE;
    const TTL_MS = 3 * 60 * 60 * 1000;

    const undo = [];
    let active = false;

    function ratingColor(rating) {
        if (rating >= 2800) return '#FF0000';
        if (rating >= 2400) return '#FF8000';
        if (rating >= 2000) return '#C0C000';
        if (rating >= 1600) return '#0000FF';
        if (rating >= 1200) return '#00C0C0';
        if (rating >= 800) return '#008000';
        if (rating >= 400) return '#804000';
        if (rating > 0) return '#808080';
        return '#000000';
    }

    function ratingClass(rating) {
        if (rating >= 2800) return 'user-red';
        if (rating >= 2400) return 'user-orange';
        if (rating >= 2000) return 'user-yellow';
        if (rating >= 1600) return 'user-blue';
        if (rating >= 1200) return 'user-cyan';
        if (rating >= 800) return 'user-green';
        if (rating >= 400) return 'user-brown';
        if (rating > 0) return 'user-gray';
        return 'user-unrated';
    }

    function achievementRate(rating) {
        const base = Math.floor(rating / 400) * 400;
        return ((rating - base) / 400) * 100;
    }

    function trackClass(el, cls) {
        undo.push(() => el.classList.remove(cls));
    }

    function colorize(anchor, ranking, rating) {
        if (!active) return;
        if (ranking <= 1) {
            const img = document.createElement('img');
            img.style.verticalAlign = 'middle';
            img.src = '//img.atcoder.jp/assets/icon/crown_champion.png';
            anchor.before(img, document.createTextNode(' '));
            undo.push(() => img.remove());
        } else if (ranking <= 10) {
            const img = document.createElement('img');
            img.style.verticalAlign = 'middle';
            img.src = '//img.atcoder.jp/assets/icon/crown_gold.png';
            anchor.before(img, document.createTextNode(' '));
            undo.push(() => img.remove());
        } else if (ranking <= 30) {
            const img = document.createElement('img');
            img.style.verticalAlign = 'middle';
            img.src = '//img.atcoder.jp/assets/icon/crown_silver.png';
            anchor.before(img, document.createTextNode(' '));
            undo.push(() => img.remove());
        } else if (ranking <= 100) {
            const img = document.createElement('img');
            img.style.verticalAlign = 'middle';
            img.src = '//img.atcoder.jp/assets/icon/crown_bronze.png';
            anchor.before(img, document.createTextNode(' '));
            undo.push(() => img.remove());
        } else if (rating > 0) {
            const color = ratingColor(rating);
            const achRate = achievementRate(rating);
            const dot = document.createElement('span');
            dot.style.cssText =
                'display:inline-block;height:12px;width:12px;' +
                'vertical-align:center;border-radius:50%;' +
                `border:solid 1px ${color};` +
                `background:-webkit-linear-gradient(bottom,${color} 0%,` +
                `${color} ${achRate}%,rgba(255,255,255,0.0) ${achRate}%,` +
                'rgba(255,255,255,0.0) 100%);';
            anchor.before(dot);
            undo.push(() => dot.remove());
        }
        const cls = ratingClass(rating);
        if (!anchor.classList.contains(cls)) {
            anchor.classList.add(cls);
            trackClass(anchor, cls);
        }
    }

    function getRankingMap() {
        const now = Date.now();
        const last = Number(localStorage.getItem(LAST_UPDATE_KEY) || 0);
        const cached = localStorage.getItem(RANKING_KEY);
        if (last && now < last + TTL_MS && cached) {
            try {
                return Promise.resolve(JSON.parse(cached));
            } catch {
                /* fall through to refetch */
            }
        }
        return fetch('/ranking', { credentials: 'same-origin' })
            .then((res) => {
                if (!res.ok) throw new Error(`ranking fetch: ${res.status}`);
                return res.text();
            })
            .then((html) => {
                const ranking = {};
                const doc = new DOMParser().parseFromString(html, 'text/html');
                let idx = 0;
                for (const el of doc.querySelectorAll('.username > span')) {
                    idx += 1;
                    ranking[el.textContent.trim()] = idx;
                }
                localStorage.setItem(LAST_UPDATE_KEY, String(now));
                localStorage.setItem(RANKING_KEY, JSON.stringify(ranking));
                return ranking;
            });
    }

    function ratingFor(userName) {
        const key = 'rating-' + userName;
        const cached = localStorage.getItem(key);
        const expiresAt = Number(localStorage.getItem(key + '-at') || 0);
        if (cached !== null && expiresAt > Date.now()) {
            const n = Number(cached);
            if (Number.isFinite(n)) return Promise.resolve(n);
        }
        return fetch(`/users/${encodeURIComponent(userName)}/history/json`, {
            credentials: 'same-origin',
        })
            .then((res) => {
                if (!res.ok) throw new Error(`history fetch: ${res.status}`);
                return res.json();
            })
            .then((data) => {
                const rating =
                    data.length === 0 ? 0 : data[data.length - 1].NewRating;
                localStorage.setItem(key, String(rating));
                localStorage.setItem(
                    key + '-at',
                    String(Date.now() + TTL_MS)
                );
                return rating;
            });
    }

    atcModules.register(ID, {
        init() {
            active = true;
            const path = window.location.pathname || '';
            if (!/^\/contests\/[^/]+\/submissions/.test(path)) return;

            const anchors = [];
            for (const a of document.querySelectorAll('a[href*="/users/"]')) {
                // Skip "My Profile" style links that wrap a <span>.
                if (a.querySelector('span')) continue;
                const href = a.getAttribute('href') || '';
                const m = /\/users\/([A-Za-z0-9_-]+)/.exec(href);
                if (!m) continue;
                anchors.push({ a, user: m[1] });
            }
            if (anchors.length === 0) return;

            getRankingMap()
                .then((rankingMap) => {
                    if (!active) return;
                    anchors.forEach(({ a, user }, index) => {
                        const ranking = rankingMap[user] ?? OUT_OF_RANK;
                        // Pace requests like upstream (300 ms stagger).
                        setTimeout(() => {
                            ratingFor(user)
                                .then((rating) => colorize(a, ranking, rating))
                                .catch(() => {});
                        }, index * 300);
                    });
                })
                .catch((error) =>
                    console.warn(`[atc-module:${ID}] ranking fetch failed`, error)
                );
        },
        destroy() {
            active = false;
            for (const fn of undo.splice(0)) {
                try {
                    fn();
                } catch {
                    /* best effort */
                }
            }
        },
    });
})();
