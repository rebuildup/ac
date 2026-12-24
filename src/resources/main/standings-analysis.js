// standings-analysis — MAIN-world port of Greasy Fork #398439
// "AtCoderStandingsAnalysis" (RTnF, CC0-1.0, version 0.2.1).
//
// Prepends a per-task statistics table to contest standings pages:
// score, submitter count, solve rate, average penalty, penalty rate,
// and a canvas histogram of inner ratings among max-score solvers.
//
// This file is injected into the page MAIN world by background.js
// (catalog entry `world: 'main'`): it must read the page's own Vue
// instance (`#vue-standings.__vue__`), which isolated content
// scripts cannot see. It registers window.__atcMainModules[id] and
// reacts to onConfig({enabled}) pushed by the service worker.
//
// Port notes:
//  - jQuery -> vanilla DOM; data source stays the page's Vue
//    instance, exactly like upstream — no extra network fetches.
//  - Upstream assumed `$(function(){…})` + the vueStandings global;
//    here init polls briefly for `#vue-standings` and its `__vue__`
//    handle, then attaches a deep watcher on `standings`.
//  - innerRating / countLower helpers are kept verbatim.
//  - destroy() removes the prepended table and unwatches.

'use strict';

(function () {
    const ID = 'standings-analysis';
    const POLL_MS = 500;
    const GIVE_UP_MS = 30 * 1000;

    const COLS = ['#808080', '#804000', '#008000', '#00C0C0', '#0000FF', '#C0C000', '#FF8000', '#FF0000'];
    const THRESHOLD = [-10000, 400, 800, 1200, 1600, 2000, 2400, 2800];
    const CANVAS_WIDTH = 250;
    const CANVAS_HEIGHT = 25;

    const host = (window.__atcMainModules = window.__atcMainModules || {});
    if (host[ID] && host[ID].loaded) {
        return;
    }

    let active = false;
    let pollTimer = null;
    let unwatch = null;
    let wrap = null;

    function countLower(arr, val) {
        let lo = -1;
        let hi = arr.length;
        while (hi - lo > 1) {
            const mid = Math.floor((hi + lo) / 2);
            if (arr[mid] < val) lo = mid;
            else hi = mid;
        }
        return hi;
    }

    // Rating -> innerRating conversion (verbatim from upstream).
    function innerRating(rate, comp) {
        let ret = rate;
        if (rate <= 0) {
            throw new Error('rate <= 0');
        }
        if (ret < 400) {
            ret = 400 * (1 - Math.log(400 / rate));
        }
        ret +=
            (1200 *
                (Math.sqrt(1 - Math.pow(0.81, comp)) /
                    (1 - Math.pow(0.9, comp)) -
                    1)) /
            (Math.sqrt(19) - 1);
        return ret;
    }

    function cell(text, width) {
        const td = document.createElement('td');
        td.textContent = text;
        td.style.padding = '4px';
        if (width) td.style.width = width;
        return td;
    }

    function refresh(vue, tbody) {
        const newVal = vue.standings;
        if (!newVal) return;
        const task = newVal.TaskInfo || [];
        const data = vue.filtered ? vue.filteredStandings : newVal.StandingsData;
        if (!data) return;

        tbody.textContent = '';
        const headRow = document.createElement('tr');
        headRow.style.fontWeight = 'bold';
        for (const label of ['問題', '得点', '人数', '正解率', '平均ペナ', 'ペナ率', '内部レート']) {
            const td = document.createElement('td');
            td.textContent = label;
            headRow.appendChild(td);
        }
        tbody.appendChild(headRow);

        for (let i = 0; i < task.length; i++) {
            const isTried = vue.tries[i] > 0;
            const row = document.createElement('tr');
            row.appendChild(cell(task[i].Assignment));
            row.appendChild(cell('-'));
            row.appendChild(cell(`${vue.ac[i]} / ${vue.tries[i]}`));
            row.appendChild(
                cell(isTried ? `${((vue.ac[i] / vue.tries[i]) * 100).toFixed(2)}%` : '-')
            );
            row.appendChild(cell('-'));
            row.appendChild(cell('-'));
            const rateTd = cell('', `${CANVAS_WIDTH}px`);
            const canvas = document.createElement('canvas');
            canvas.style.verticalAlign = 'middle';
            canvas.width = CANVAS_WIDTH;
            canvas.height = CANVAS_HEIGHT;
            rateTd.appendChild(canvas);
            row.appendChild(rateTd);
            tbody.appendChild(row);
            if (!isTried) continue;

            // Treat the top score as full marks.
            let maxScore = -1;
            let myScore = -1;
            let avePenalty = 0;
            let ratioPenalty = 0;
            const rates = [];
            for (const entry of data) {
                if (!entry.TaskResults || entry.UserIsDeleted) continue;
                const result = entry.TaskResults[task[i].TaskScreenName];
                if (!result) continue;
                if (entry.UserScreenName === vue.userScreenName) {
                    myScore = result.Score;
                }
                const penalty = result.Score === 0 ? result.Failure : result.Penalty;
                avePenalty += penalty;
                if (penalty > 0) ratioPenalty++;
                if (maxScore < result.Score) maxScore = result.Score;
            }
            if (maxScore > 0) {
                for (const entry of data) {
                    if (
                        entry.Competitions > 0 &&
                        entry.TaskResults &&
                        entry.TaskResults[task[i].TaskScreenName] &&
                        entry.TaskResults[task[i].TaskScreenName].Score === maxScore
                    ) {
                        rates.push(
                            innerRating(Math.max(entry.Rating, 1), entry.Competitions)
                        );
                    }
                }
                rates.sort((a, b) => a - b);
            }

            myScore /= 100;
            maxScore /= 100;
            avePenalty /= vue.tries[i];
            ratioPenalty /= vue.tries[i];
            ratioPenalty *= 100;

            row.children[1].textContent = myScore >= 0 ? myScore.toFixed() : '-';
            row.children[4].textContent = avePenalty.toFixed(2);
            row.children[5].textContent = `${ratioPenalty.toFixed(2)}%`;
            if (maxScore > 0 && rates.length > 0) {
                const context = canvas.getContext('2d');
                if (context) {
                    for (let k = 0; k < 8; k++) {
                        context.fillStyle = COLS[k];
                        const x = Math.round(
                            (countLower(rates, THRESHOLD[k]) / rates.length) * CANVAS_WIDTH
                        );
                        context.fillRect(x, 0, CANVAS_WIDTH - x, CANVAS_HEIGHT);
                    }
                }
            }
        }
    }

    function boot() {
        if (active) return;
        active = true;
        const deadline = Date.now() + GIVE_UP_MS;
        const tryAttach = () => {
            if (!active) return;
            const hostEl = document.querySelector('#vue-standings');
            const vue = hostEl && hostEl.__vue__;
            if (!vue) {
                if (Date.now() < deadline) {
                    pollTimer = setTimeout(tryAttach, POLL_MS);
                }
                return;
            }
            const holder = document.createElement('div');
            const table = document.createElement('table');
            table.id = 'acsa-table';
            table.className = 'table table-bordered table-hover th-center td-center td-middle';
            const thead = document.createElement('thead');
            thead.appendChild(document.createElement('tr'));
            const tbody = document.createElement('tbody');
            table.appendChild(thead);
            table.appendChild(tbody);
            holder.appendChild(table);
            hostEl.insertBefore(holder, hostEl.firstChild);
            wrap = holder;
            try {
                unwatch = vue.$watch(
                    'standings',
                    () => refresh(vue, tbody),
                    { deep: true, immediate: true }
                );
            } catch (error) {
                console.warn('[atc-main:standings-analysis] watch failed', error);
                refresh(vue, tbody);
            }
        };
        tryAttach();
    }

    function teardown() {
        active = false;
        if (pollTimer) {
            clearTimeout(pollTimer);
            pollTimer = null;
        }
        if (typeof unwatch === 'function') {
            try {
                unwatch();
            } catch {}
            unwatch = null;
        }
        if (wrap) {
            wrap.remove();
            wrap = null;
        }
    }

    host[ID] = {
        loaded: true,
        onConfig(config) {
            if (config && config.enabled === true) {
                boot();
            } else {
                teardown();
            }
        },
        destroy: teardown,
    };

    const initial = (window.__atcMainConfig || {})[ID];
    if (initial && initial.enabled === true) {
        boot();
    }
})();
