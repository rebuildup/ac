// perf-graph — MAIN-world port of Greasy Fork #586685
// "New AtCoder Perf Graph" (kirameku, MIT, version 1.1.13).
//
// Overlays a performance graph on the official rating graph of
// /users/<name>?graph=rating pages, adds rating-colored particles,
// a performance on/off toggle and a PNG download button. AHC
// (contestType=heuristic) histories are supported via the same
// ?contestType=heuristic fetch parameter upstream used.
//
// This file is injected into the page MAIN world by background.js
// (catalog entry `world: 'main'`): it needs `window.rating_history`,
// `window.createjs` (easeljs shipped by AtCoder) and the page's own
// jQuery load hooks, none of which isolated content scripts can see.
// It registers window.__atcMainModules[id] and reacts to
// onConfig({enabled}) pushed by the service worker.
//
// Port notes:
//  - GM_getValue/GM_setValue -> localStorage (same page origin).
//  - unsafeWindow -> window (MAIN world IS the page world now).
//  - Upstream @match *://atcoder.jp/users* with excludes for
//    ?graph=rank / ?graph=dist / /history / /json is replicated in
//    shouldRun(); AtCoder's default profile page is now the rank
//    graph, so the module effectively activates on ?graph=rating.
//  - Upstream replaced the official canvases with clones and blocked
//    the official graph init so its combined graph could take over.
//    This port is non-destructive instead: the official init hooks
//    are NOT installed, the official #ratingGraph/#ratingStatus
//    canvases and their easeljs stage are never touched, and the
//    module draws on its own canvas pair inserted next to them.
//    Ticker listeners are removed by identity only — the shared
//    createjs.Ticker 'tick' list is never cleared — so other page
//    listeners keep running. destroy() removes only module-owned
//    nodes, listeners and globals; the official graph and any other
//    listeners keep working in the same document (OFF -> ON -> OFF
//    needs no reload).

'use strict';

(function () {
    const ID = 'perf-graph';
    const SHOW_PERF_KEY = 'atc.perf-graph.show-performance';

    const host = (window.__atcMainModules = window.__atcMainModules || {});
    if (host[ID] && host[ID].loaded) {
        return;
    }

    // Desired state pushed by the service worker before/after
    // injection; startApp reads it once its dependencies are ready.
    let wantEnabled = false;
    host[ID] = {
        loaded: true,
        onConfig(config) {
            wantEnabled = !!(config && config.enabled === true);
            if (typeof host[ID]._boot === 'function') {
                if (wantEnabled) host[ID]._boot();
                else if (typeof host[ID]._teardown === 'function') {
                    host[ID]._teardown();
                }
            }
        },
        destroy() {
            wantEnabled = false;
            if (typeof host[ID]._teardown === 'function') {
                host[ID]._teardown();
            }
        },
    };
    const initialConfig = (window.__atcMainConfig || {})[ID];
    if (initialConfig) {
        wantEnabled = initialConfig.enabled === true;
    }

    // Replicates the upstream @match/@exclude set.
    function shouldRun() {
        const path = window.location.pathname || '';
        if (!/^\/users\/[^/]+\/?$/.test(path)) return false;
        if (/^\/users\/[^/]+\/(history|json)/.test(path)) return false;
        const params = new URLSearchParams(window.location.search);
        const graph = params.get('graph');
        if (graph === 'rank' || graph === 'dist') return false;
        return true;
    }

    let active = false;
    let teardownFns = [];
    // Bumped on every boot; async work captures the generation it
    // started in and must not write state or register resources once
    // a teardown/boot cycle has moved on.
    let generation = 0;

    function track(fn) {
        teardownFns.push(fn);
    }

    function gmGet(key, fallback) {
        try {
            const raw = window.localStorage.getItem(key);
            return raw === null ? fallback : JSON.parse(raw);
        } catch {
            return fallback;
        }
    }

    function gmSet(key, value) {
        try {
            window.localStorage.setItem(key, JSON.stringify(value));
        } catch {}
    }

    // Page-embedded rating_history may not be parsed yet; poll for it.
    // Teardown resolves the wait (with an empty history) instead of
    // leaving the promise pending forever; callers re-check the
    // generation before touching any state.
    function waitOfRatingHistory() {
        return new Promise((resolve) => {
            let attempts = 0;
            let settled = false;
            const finish = (value) => {
                if (settled) return;
                settled = true;
                clearInterval(timer);
                resolve(value);
            };
            const timer = setInterval(() => {
                attempts++;
                const history = window.rating_history;
                if (
                    typeof history !== 'undefined' &&
                    Array.isArray(history) &&
                    history.length > 0
                ) {
                    finish(history);
                    return;
                }
                if (attempts > 400) {
                    finish(history || []);
                }
            }, 10);
            track(() => finish([]));
        });
    }

    async function startApp() {
        if (!shouldRun()) return;
        // Wait for easeljs (page ships it as createjs) and the graph
        // canvases before doing anything.
        let attempts = 0;
        while (
            (!window.createjs ||
                !document.getElementById('ratingStatus') ||
                !document.getElementById('ratingGraph')) &&
            attempts < 600
        ) {
            attempts++;
            await new Promise((resolve) => setTimeout(resolve, 50));
        }
        if (!window.createjs) return;

        const cj = window.createjs;

        // --- constants (official codebase) ------------------------------
        const MARGIN_VAL_X = 86400 * 30;
        const MARGIN_VAL_Y_LOW = 100;
        const MARGIN_VAL_Y_HIGH = 300;
        const OFFSET_X = 50;
        const OFFSET_Y = 5;

        const canvasStatus = document.getElementById('ratingStatus');
        const canvasGraph = document.getElementById('ratingGraph');
        if (!canvasStatus || !canvasGraph) {
            return;
        }

        const BASE_WIDTH_GRAPH =
            parseInt(canvasGraph.style.maxWidth, 10) || 640;
        const BASE_HEIGHT_GRAPH =
            parseInt(canvasGraph.style.maxHeight, 10) || 360;
        const BASE_WIDTH_STATUS =
            parseInt(canvasStatus.style.maxWidth, 10) || 640;
        const BASE_HEIGHT_STATUS =
            parseInt(canvasStatus.style.maxHeight, 10) || 80;

        const PANEL_WIDTH = BASE_WIDTH_GRAPH - OFFSET_X - 10;
        const PANEL_HEIGHT = BASE_HEIGHT_GRAPH - OFFSET_Y - 30;
        const STATUS_WIDTH = BASE_WIDTH_STATUS - OFFSET_X - 10;
        const STATUS_HEIGHT = BASE_HEIGHT_STATUS - OFFSET_Y - 5;

        const HIGHEST_WIDTH = 115;
        const HIGHEST_HEIGHT = 20;
        const DEFALT_HIGHEST_WIDTH = 80;

        const LABEL_FONT = '12px Lato';
        const START_YEAR = 2010;
        const MONTH_NAMES = [
            'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
            'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec',
        ];
        const YEAR_SEC = 86400 * 365;
        const STEP_SIZE = 400;

        const COLORS = [
            [0, '#808080', 0.15],
            [400, '#804000', 0.15],
            [800, '#008000', 0.15],
            [1200, '#00C0C0', 0.2],
            [1600, '#0000FF', 0.1],
            [2000, '#C0C000', 0.25],
            [2400, '#FF8000', 0.2],
            [2800, '#FF0000', 0.1],
        ];

        const STAR_MIN = 3200;
        const PARTICLE_MIN = 3;
        const PARTICLE_MAX = 20;
        const LIFE_MAX = 30;

        let stageGraph, stageStatus;
        // Module-owned canvas pair; the official #ratingGraph /
        // #ratingStatus elements are never modified.
        let canvasGraphEl = null;
        let canvasStatusEl = null;

        let panelShape, borderShape;
        let chartContainer, lineShape, vertexShapes, highestShape;
        let n, xMin, xMax, yMin, yMax;

        let perfLineShape, perfVertexShapes, perfHighestShape;
        let perfN, perfYMin, perfYMax;
        let perfRatingHistory = [];
        let rawJsonData = [];
        const htmlPerfMap = new Map();
        let selectedIndex = null;

        let borderStatusShape;
        let ratingText, placeText, diffText, dateText, contestNameText, perfText;
        let particles;
        let standingsUrl;
        const username =
            (document.getElementsByClassName('username')[0] || {}).textContent?.trim() || '';

        let showPerformance = gmGet(SHOW_PERF_KEY, true);
        const isExpanded = false;

        function getCurrentLanguage() {
            const elems = document.querySelectorAll('#navbar-collapse .dropdown > a');
            if (elems.length === 0) return 'JA';
            for (let i = 0; i < elems.length; i++) {
                const text = elems[i].textContent;
                if (text && text.includes('English')) return 'EN';
                if (text && text.includes('日本語')) return 'JA';
            }
            return 'EN';
        }

        const currentLang = getCurrentLanguage();
        const LOCALIZED_TEXT = {
            perf: 'perf: ',
            btnOn: currentLang === 'EN' ? 'Performance Graph: ON' : 'パフォーマンスグラフ: ON',
            btnOff: currentLang === 'EN' ? 'Performance Graph: OFF' : 'パフォーマンスグラフ: OFF',
            btnDownload: currentLang === 'EN' ? 'Download Image' : '画像をダウンロード',
        };

        // Lazily creates the module-owned canvas pair next to the
        // official canvases. The official elements stay untouched so
        // the page's own graph keeps rendering; our canvases are the
        // only nodes this module adds to the graph area.
        function ensureModuleCanvases() {
            const officialGraph = document.getElementById('ratingGraph');
            const officialStatus = document.getElementById('ratingStatus');
            if (
                !officialGraph ||
                !officialStatus ||
                !officialGraph.parentNode ||
                !officialStatus.parentNode
            ) {
                return false;
            }
            if (!canvasGraphEl || !canvasGraphEl.isConnected) {
                canvasGraphEl = document.createElement('canvas');
                canvasGraphEl.id = 'atcPerfGraphCanvas';
                officialGraph.parentNode.insertBefore(
                    canvasGraphEl,
                    officialGraph.nextSibling
                );
            }
            if (!canvasStatusEl || !canvasStatusEl.isConnected) {
                canvasStatusEl = document.createElement('canvas');
                canvasStatusEl.id = 'atcPerfStatusCanvas';
                officialStatus.parentNode.insertBefore(
                    canvasStatusEl,
                    officialStatus.nextSibling
                );
            }
            return true;
        }

        function initStage(stage, canvas, baseWidth, baseHeight) {
            const dpr = window.devicePixelRatio || 1;
            canvas.setAttribute('width', Math.round(baseWidth * dpr));
            canvas.setAttribute('height', Math.round(baseHeight * dpr));
            stage.scaleX = stage.scaleY = dpr;

            if (isExpanded) {
                canvas.style.maxWidth = '';
                canvas.style.maxHeight = '';
            } else {
                canvas.style.maxWidth = baseWidth + 'px';
                canvas.style.maxHeight = baseHeight + 'px';
            }
            canvas.style.width = '100%';
            canvas.style.height = '100%';
            stage.enableMouseOver();
        }

        function newShape(parent) {
            const s = new cj.Shape();
            parent.addChild(s);
            return s;
        }
        function newText(parent, x, y, font) {
            const t = new cj.Text('', font, '#000');
            t.x = x;
            t.y = y;
            t.textAlign = 'center';
            t.textBaseline = 'middle';
            parent.addChild(t);
            return t;
        }
        function getPer(x, l, r) {
            return (x - l) / (r - l);
        }
        function getColor(x) {
            for (let i = COLORS.length - 1; i >= 0; i--) {
                if (x >= COLORS[i][0]) return COLORS[i];
            }
            return [-1, '#000000', 0.1];
        }
        function getRatingPer(x) {
            let pre = COLORS[COLORS.length - 1][0] + STEP_SIZE;
            for (let i = COLORS.length - 1; i >= 0; i--) {
                if (x >= COLORS[i][0])
                    return (x - COLORS[i][0]) / (pre - COLORS[i][0]);
                pre = COLORS[i][0];
            }
            return 0;
        }
        function getOrdinal(x) {
            const s = ['th', 'st', 'nd', 'rd'],
                v = x % 100;
            return x + (s[(v - 20) % 10] || s[v] || s[0]);
        }
        function getDiff(x) {
            const sign = x === 0 ? '±' : x < 0 ? '-' : '+';
            return sign + Math.abs(x);
        }

        function setStatus(data, data2, particleFlag) {
            if (!data) return;
            const date = new Date(data.EndTime * 1000),
                rating = data.NewRating,
                oldRating = data.OldRating;
            const place = data.Place,
                contestName = data.ContestName,
                perf = data2 ? data2.Performance : 0;
            const tmp = getColor(rating),
                color = tmp[1],
                alpha = tmp[2];
            const perfTmp = getColor(perf),
                perfColor = perfTmp[1];

            if (borderStatusShape && borderStatusShape.graphics) {
                borderStatusShape.graphics
                    .c()
                    .s(color)
                    .ss(1)
                    .rr(OFFSET_X, OFFSET_Y, STATUS_WIDTH, STATUS_HEIGHT, 2);
            }
            if (ratingText) {
                ratingText.text = rating;
                ratingText.color = color;
            }
            if (placeText) placeText.text = getOrdinal(place);
            if (diffText) diffText.text = getDiff(rating - oldRating);
            if (dateText) dateText.text = date.toLocaleDateString();
            if (contestNameText) contestNameText.text = contestName;

            if (particleFlag && ratingText) {
                const particleNum = parseInt(
                    Math.pow(getRatingPer(rating), 2) * (PARTICLE_MAX - PARTICLE_MIN) +
                        PARTICLE_MIN
                );
                setParticles(particleNum, color, alpha, rating);
            }
            standingsUrl = data.StandingsUrl;

            if (perfText) {
                perfText.text =
                    showPerformance && data2 && perf > 0
                        ? LOCALIZED_TEXT.perf + perf
                        : '';
                perfText.color = perfColor;
            }
        }

        function setParticle(particle, x, y, color, alpha, starFlag) {
            particle.x = x;
            particle.y = y;
            const ang = Math.random() * Math.PI * 2;
            const speed = Math.random() * 4 + 4;
            particle.vx = Math.cos(ang) * speed;
            particle.vy = Math.sin(ang) * speed;
            particle.rot_speed = Math.random() * 20 + 10;
            particle.life = LIFE_MAX;
            particle.visible = true;
            particle.color = color;
            particle.text = starFlag ? '★' : '@';
            particle.alpha = alpha;
        }
        function setParticles(num, color, alpha, rating) {
            for (let i = 0; i < PARTICLE_MAX; i++) {
                if (i < num && ratingText) {
                    setParticle(
                        particles[i],
                        ratingText.x,
                        ratingText.y,
                        color,
                        alpha,
                        rating >= STAR_MIN
                    );
                } else {
                    particles[i].life = 0;
                    particles[i].visible = false;
                }
            }
        }
        function updateParticle(particle) {
            if (particle.life <= 0) {
                particle.visible = false;
                return;
            }
            particle.x += particle.vx;
            particle.vx *= 0.9;
            particle.y += particle.vy;
            particle.vy *= 0.9;
            particle.life--;
            particle.scaleX = particle.scaleY = particle.life / LIFE_MAX;
            particle.rotation += particle.rot_speed;
        }
        function updateParticles() {
            for (let i = 0; i < PARTICLE_MAX; i++) {
                if (particles[i].life > 0) {
                    updateParticle(particles[i]);
                }
            }
        }

        function remapPerformanceData(currentHistory) {
            if (
                !currentHistory ||
                !Array.isArray(currentHistory) ||
                rawJsonData.length === 0
            )
                return;

            const activeContests = new Set();
            for (let i = 0; i < currentHistory.length; i++) {
                if (currentHistory[i] && currentHistory[i].ContestName) {
                    activeContests.add(currentHistory[i].ContestName.trim());
                }
            }

            const validPerfMap = new Map();
            for (let i = 0; i < rawJsonData.length; i++) {
                if (rawJsonData[i].IsRated !== true) continue;

                const jsonContestName =
                    currentLang === 'EN' && rawJsonData[i].ContestNameEn
                        ? rawJsonData[i].ContestNameEn.trim()
                        : rawJsonData[i].ContestName &&
                          rawJsonData[i].ContestName.trim();

                if (jsonContestName && activeContests.has(jsonContestName)) {
                    const perfVal = htmlPerfMap.has(jsonContestName)
                        ? htmlPerfMap.get(jsonContestName)
                        : 0;
                    validPerfMap.set(jsonContestName, {
                        ...rawJsonData[i],
                        Performance: perfVal,
                    });
                }
            }

            perfRatingHistory = [];
            for (let i = 0; i < currentHistory.length; i++) {
                const cName = currentHistory[i].ContestName && currentHistory[i].ContestName.trim();
                if (cName && validPerfMap.has(cName)) {
                    perfRatingHistory.push(validPerfMap.get(cName));
                } else {
                    perfRatingHistory.push({ Performance: 0 });
                }
            }
        }

        function initBackground() {
            panelShape = newShape(stageGraph);
            panelShape.x = OFFSET_X;
            panelShape.y = OFFSET_Y;
            panelShape.alpha = 0.3;
            borderShape = newShape(stageGraph);
            borderShape.x = OFFSET_X;
            borderShape.y = OFFSET_Y;

            panelShape.graphics.clear();
            borderShape.graphics.clear();

            function newLabelY(s, y) {
                const t = new cj.Text(s, LABEL_FONT, '#000');
                t.x = OFFSET_X - 10;
                t.y = OFFSET_Y + y;
                t.textAlign = 'right';
                t.textBaseline = 'middle';
                stageGraph.addChild(t);
            }
            function newLabelX(s, x, y) {
                const t = new cj.Text(s, LABEL_FONT, '#000');
                t.x = OFFSET_X + x;
                t.y = OFFSET_Y + PANEL_HEIGHT + 2 + y;
                t.textAlign = 'center';
                t.textBaseline = 'top';
                stageGraph.addChild(t);
            }

            let y1 = 0;
            for (let i = COLORS.length - 1; i >= 0; i--) {
                const y2 = PANEL_HEIGHT - PANEL_HEIGHT * getPer(COLORS[i][0], yMin, yMax);
                if (y2 > 0 && y1 < PANEL_HEIGHT) {
                    y1 = Math.max(y1, 0);
                    panelShape.graphics
                        .f(COLORS[i][1])
                        .r(0, y1, PANEL_WIDTH, Math.min(y2, PANEL_HEIGHT) - y1);
                }
                y1 = y2;
            }
            for (let i = 0; i <= yMax; i += STEP_SIZE) {
                if (i >= yMin) {
                    const y = PANEL_HEIGHT - PANEL_HEIGHT * getPer(i, yMin, yMax);
                    newLabelY(String(i), y);
                    borderShape.graphics.s('#FFF').ss(0.5);
                    if (i === 2000) borderShape.graphics.s('#000');
                    borderShape.graphics.mt(0, y).lt(PANEL_WIDTH, y);
                }
            }

            let monthStep = 6;
            for (let i = 3; i >= 1; i--) {
                if (xMax - xMin <= YEAR_SEC * i + MARGIN_VAL_X * 2) monthStep = i;
            }
            let firstFlag = true;
            for (let i = START_YEAR; i < 3000; i++) {
                let breakFlag = false;
                for (let j = 0; j < 12; j += monthStep) {
                    const month = ('00' + (j + 1)).slice(-2);
                    const unix = Date.parse(String(i) + '-' + month + '-01T00:00:00') / 1000;
                    if (xMin < unix && unix < xMax) {
                        const x = PANEL_WIDTH * getPer(unix, xMin, xMax);
                        if (j === 0 || firstFlag) {
                            newLabelX(MONTH_NAMES[j], x, 0);
                            newLabelX(String(i), x, 13);
                            firstFlag = false;
                        } else {
                            newLabelX(MONTH_NAMES[j], x, 0);
                        }
                        borderShape.graphics.s('#FFF').ss(0.5);
                        borderShape.graphics.mt(x, 0).lt(x, PANEL_HEIGHT);
                    }
                    if (unix > xMax) {
                        breakFlag = true;
                        break;
                    }
                }
                if (breakFlag) break;
            }
            borderShape.graphics.s('#888').ss(1.5).rr(0, 0, PANEL_WIDTH, PANEL_HEIGHT, 2);
        }

        function initUnifiedChart(currentHistory) {
            const highestTooltipContainer = new cj.Container();
            stageGraph.addChild(highestTooltipContainer);

            chartContainer = new cj.Container();
            stageGraph.addChild(chartContainer);
            chartContainer.shadow = new cj.Shadow('rgba(0,0,0,0.3)', 1, 2, 3);

            lineShape = newShape(chartContainer);
            perfLineShape = newShape(chartContainer);
            vertexShapes = new Array();
            perfVertexShapes = new Array();

            function toggleVertexScale(index, isHover) {
                const v = vertexShapes[index];
                if (v) {
                    v.scaleX = v.scaleY = isHover ? 1.2 : 1.0;
                }
            }
            function togglePerfVertexScale(index, isHover) {
                if (perfVertexShapes && perfVertexShapes.length > 0) {
                    const pv = perfVertexShapes.find(
                        (shape) => shape && shape.i === index
                    );
                    if (pv) {
                        pv.scaleX = pv.scaleY = isHover ? 1.2 : 1.0;
                    }
                }
            }

            function mouseoverVertex(e) {
                const targetIdx = e.currentTarget.i;
                selectedIndex = targetIdx;
                if (e.currentTarget.is_vertex) {
                    e.currentTarget.scaleX = e.currentTarget.scaleY = 1.2;
                } else {
                    toggleVertexScale(targetIdx, true);
                }
                stageGraph.update();
                setStatus(
                    currentHistory[targetIdx],
                    perfRatingHistory[targetIdx],
                    true
                );
            }
            function mouseoutVertex(e) {
                const targetIdx = e.currentTarget.i;
                if (e.currentTarget.is_vertex) {
                    e.currentTarget.scaleX = e.currentTarget.scaleY = 1;
                } else {
                    toggleVertexScale(targetIdx, false);
                }
                stageGraph.update();
            }
            function mouseoverPerfVertex(e) {
                const targetIdx = e.currentTarget.i;
                selectedIndex = targetIdx;
                if (e.currentTarget.is_vertex) {
                    e.currentTarget.scaleX = e.currentTarget.scaleY = 1.2;
                } else {
                    togglePerfVertexScale(targetIdx, true);
                }
                stageGraph.update();
                setStatus(
                    currentHistory[targetIdx],
                    perfRatingHistory[targetIdx],
                    true
                );
            }
            function mouseoutPerfVertex(e) {
                const targetIdx = e.currentTarget.i;
                if (e.currentTarget.is_vertex) {
                    e.currentTarget.scaleX = e.currentTarget.scaleY = 1;
                } else {
                    togglePerfVertexScale(targetIdx, false);
                }
                stageGraph.update();
            }

            if (n > 0) {
                lineShape.graphics.s('#AAA').ss(2);
                lineShape.graphics.mt(
                    OFFSET_X + PANEL_WIDTH * getPer(currentHistory[0].EndTime, xMin, xMax),
                    OFFSET_Y +
                        (PANEL_HEIGHT -
                            PANEL_HEIGHT * getPer(currentHistory[0].NewRating, yMin, yMax))
                );
                for (let i = 0; i < n; i++) {
                    lineShape.graphics.lt(
                        OFFSET_X + PANEL_WIDTH * getPer(currentHistory[i].EndTime, xMin, xMax),
                        OFFSET_Y +
                            (PANEL_HEIGHT -
                                PANEL_HEIGHT * getPer(currentHistory[i].NewRating, yMin, yMax))
                    );
                }
            }

            if (showPerformance && perfN > 0) {
                perfLineShape.graphics.s('#AAA').ss(1.5);
                let firstDrawn = false;
                for (let i = 0; i < perfN; i++) {
                    if (!perfRatingHistory[i] || perfRatingHistory[i].Performance === 0)
                        continue;
                    const tx =
                        OFFSET_X +
                        PANEL_WIDTH * getPer(currentHistory[i].EndTime, xMin, xMax);
                    const ty =
                        OFFSET_Y +
                        (PANEL_HEIGHT -
                            PANEL_HEIGHT * getPer(perfRatingHistory[i].Performance, yMin, yMax));
                    if (!firstDrawn) {
                        perfLineShape.graphics.mt(tx, ty);
                        firstDrawn = true;
                    } else {
                        perfLineShape.graphics.lt(tx, ty);
                    }
                }
            }

            if (n > 0) {
                lineShape.graphics.s('#FFF').ss(0.5);
                lineShape.graphics.mt(
                    OFFSET_X + PANEL_WIDTH * getPer(currentHistory[0].EndTime, xMin, xMax),
                    OFFSET_Y +
                        (PANEL_HEIGHT -
                            PANEL_HEIGHT * getPer(currentHistory[0].NewRating, yMin, yMax))
                );
                for (let i = 0; i < n; i++) {
                    lineShape.graphics.lt(
                        OFFSET_X + PANEL_WIDTH * getPer(currentHistory[i].EndTime, xMin, xMax),
                        OFFSET_Y +
                            (PANEL_HEIGHT -
                                PANEL_HEIGHT * getPer(currentHistory[i].NewRating, yMin, yMax))
                    );
                }
            }

            if (showPerformance && perfN > 0) {
                perfLineShape.graphics.s('#FFF').ss(0.375);
                let firstDrawn = false;
                for (let i = 0; i < perfN; i++) {
                    if (!perfRatingHistory[i] || perfRatingHistory[i].Performance === 0)
                        continue;
                    const tx =
                        OFFSET_X +
                        PANEL_WIDTH * getPer(currentHistory[i].EndTime, xMin, xMax);
                    const ty =
                        OFFSET_Y +
                        (PANEL_HEIGHT -
                            PANEL_HEIGHT * getPer(perfRatingHistory[i].Performance, yMin, yMax));
                    if (!firstDrawn) {
                        perfLineShape.graphics.mt(tx, ty);
                        firstDrawn = true;
                    } else {
                        perfLineShape.graphics.lt(tx, ty);
                    }
                }
            }

            let highestI = 0;
            for (let i = 0; i < n; i++) {
                if (currentHistory[highestI].NewRating < currentHistory[i].NewRating)
                    highestI = i;
            }

            let highestIPerf = -1;
            if (showPerformance && perfN > 0) {
                for (let i = 0; i < perfN; i++) {
                    if (!perfRatingHistory[i] || perfRatingHistory[i].Performance === 0)
                        continue;
                    if (
                        highestIPerf === -1 ||
                        perfRatingHistory[highestIPerf].Performance <
                            perfRatingHistory[i].Performance
                    ) {
                        highestIPerf = i;
                    }
                }
            }

            if (n > 0) {
                const hx =
                    OFFSET_X +
                    PANEL_WIDTH * getPer(currentHistory[highestI].EndTime, xMin, xMax);
                const hy =
                    OFFSET_Y +
                    (PANEL_HEIGHT -
                        PANEL_HEIGHT * getPer(currentHistory[highestI].NewRating, yMin, yMax));
                highestShape = newShape(highestTooltipContainer);
                highestShape.shadow = new cj.Shadow('rgba(0,0,0,0.3)', 1, 2, 3);

                const dx = (xMin + xMax) / 2 < currentHistory[highestI].EndTime ? -80 : 80;
                const x = hx + dx,
                    y = hy - 16;
                highestShape.graphics.s('#FFF').mt(hx, hy).lt(x, y);
                if (!showPerformance) {
                    highestShape.graphics
                        .s('#888')
                        .f('#FFF')
                        .rr(x - DEFALT_HIGHEST_WIDTH / 2, y - HIGHEST_HEIGHT / 2, DEFALT_HIGHEST_WIDTH, HIGHEST_HEIGHT, 2);
                    highestShape.i = highestI;
                } else {
                    highestShape.graphics
                        .s('#888')
                        .f('#FFF')
                        .rr(x - HIGHEST_WIDTH / 2, y - HIGHEST_HEIGHT / 2, HIGHEST_WIDTH, HIGHEST_HEIGHT, 2);
                    highestShape.i = highestI;
                }
                highestShape.is_vertex = false;

                const highestText = newText(highestTooltipContainer, x, y, '12px Lato');
                highestText.text = showPerformance
                    ? 'Highest(Rate): ' + currentHistory[highestI].NewRating
                    : 'Highest: ' + currentHistory[highestI].NewRating;
                highestShape.addEventListener('mouseover', mouseoverVertex);
                highestShape.addEventListener('mouseout', mouseoutVertex);
            }

            if (
                showPerformance &&
                highestIPerf !== -1 &&
                currentHistory[highestIPerf] &&
                perfRatingHistory[highestIPerf] &&
                perfRatingHistory[highestIPerf].Performance > 0
            ) {
                const highestHistory = currentHistory[highestIPerf];
                const hxPerf =
                    OFFSET_X +
                    PANEL_WIDTH * getPer(highestHistory.EndTime, xMin, xMax);
                const hyPerf =
                    OFFSET_Y +
                    (PANEL_HEIGHT -
                        PANEL_HEIGHT *
                            getPer(perfRatingHistory[highestIPerf].Performance, yMin, yMax));

                if (!isNaN(hxPerf) && !isNaN(hyPerf)) {
                    perfHighestShape = newShape(highestTooltipContainer);
                    if (perfHighestShape && perfHighestShape.graphics) {
                        perfHighestShape.shadow = new cj.Shadow('rgba(0,0,0,0.3)', 1, 2, 3);
                        const dxPerf =
                            (xMin + xMax) / 2 < highestHistory.EndTime ? -80 : 80;
                        const xPerf = hxPerf + dxPerf,
                            yPerf = hyPerf - 16;
                        try {
                            perfHighestShape.graphics
                                .s('#FFF')
                                .mt(hxPerf, hyPerf)
                                .lt(xPerf, yPerf);
                            perfHighestShape.graphics
                                .s('#888')
                                .f('#FFF')
                                .rr(
                                    xPerf - HIGHEST_WIDTH / 2,
                                    yPerf - HIGHEST_HEIGHT / 2,
                                    HIGHEST_WIDTH,
                                    HIGHEST_HEIGHT,
                                    2
                                );
                            perfHighestShape.i = highestIPerf;
                            perfHighestShape.is_vertex = false;

                            const highestPerfText = newText(
                                highestTooltipContainer,
                                xPerf,
                                yPerf,
                                '12px Lato'
                            );
                            highestPerfText.text =
                                'Highest(Perf): ' + perfRatingHistory[highestIPerf].Performance;
                            perfHighestShape.addEventListener('mouseover', mouseoverPerfVertex);
                            perfHighestShape.addEventListener('mouseout', mouseoutPerfVertex);
                        } catch (graphicsError) {
                            console.warn('[atc-main:perf-graph] perfHighestShape graphics error:', graphicsError);
                        }
                    }
                }
            }

            for (let i = 0; i < n; i++) {
                vertexShapes.push(newShape(chartContainer));
                vertexShapes[i].graphics.s('#FFF');
                if (i === highestI) vertexShapes[i].graphics.s('#000');
                vertexShapes[i].graphics
                    .ss(0.5)
                    .f(getColor(currentHistory[i].NewRating)[1])
                    .dc(0, 0, 3.5);
                vertexShapes[i].x =
                    OFFSET_X + PANEL_WIDTH * getPer(currentHistory[i].EndTime, xMin, xMax);
                vertexShapes[i].y =
                    OFFSET_Y +
                    (PANEL_HEIGHT -
                        PANEL_HEIGHT * getPer(currentHistory[i].NewRating, yMin, yMax));
                vertexShapes[i].i = i;
                vertexShapes[i].is_vertex = true;

                const hitArea = new cj.Shape();
                hitArea.graphics.f('#000').dc(1.5, 1.5, 6);
                vertexShapes[i].hitArea = hitArea;
                vertexShapes[i].addEventListener('mouseover', mouseoverVertex);
                vertexShapes[i].addEventListener('mouseout', mouseoutVertex);
            }

            if (showPerformance && perfN > 0) {
                for (let i = 0; i < perfN; i++) {
                    if (!perfRatingHistory[i] || perfRatingHistory[i].Performance === 0)
                        continue;

                    const vShape = newShape(chartContainer);
                    if (!vShape || !vShape.graphics) continue;

                    perfVertexShapes.push(vShape);
                    vShape.graphics.s('#FFF');
                    if (i === highestIPerf) vShape.graphics.s('#000');

                    const size = i === highestIPerf ? 3.25 : 2.75;

                    vShape.graphics
                        .ss(0.5)
                        .f(getColor(perfRatingHistory[i].Performance)[1])
                        .dc(0, 0, size);

                    const targetHistory = currentHistory[i];
                    if (targetHistory) {
                        vShape.x =
                            OFFSET_X +
                            PANEL_WIDTH * getPer(targetHistory.EndTime, xMin, xMax);
                        vShape.y =
                            OFFSET_Y +
                            (PANEL_HEIGHT -
                                PANEL_HEIGHT *
                                    getPer(perfRatingHistory[i].Performance, yMin, yMax));
                        vShape.i = i;
                        vShape.is_vertex = true;

                        const hitAreaPerf = new cj.Shape();
                        if (hitAreaPerf && hitAreaPerf.graphics) {
                            hitAreaPerf.graphics.f('#000').dc(1.5, 1.5, 6);
                            vShape.hitArea = hitAreaPerf;
                        }

                        vShape.addEventListener('mouseover', mouseoverPerfVertex);
                        vShape.addEventListener('mouseout', mouseoutPerfVertex);
                    }
                }
            }
        }

        function initStatus(currentHistory) {
            borderStatusShape = newShape(stageStatus);
            ratingText = newText(stageStatus, OFFSET_X + 75, OFFSET_Y + STATUS_HEIGHT / 2, "48px 'Squada One'");
            perfText = newText(stageStatus, OFFSET_X + 75, OFFSET_Y + STATUS_HEIGHT / 2 + 25, "16px 'Squada One'");
            placeText = newText(stageStatus, OFFSET_X + 160, OFFSET_Y + STATUS_HEIGHT / 2.7, '16px Lato');
            diffText = newText(stageStatus, OFFSET_X + 160, OFFSET_Y + STATUS_HEIGHT / 1.5, '11px Lato');
            diffText.color = '#888';
            dateText = newText(stageStatus, OFFSET_X + 200, OFFSET_Y + STATUS_HEIGHT / 4, '14px Lato');
            contestNameText = newText(stageStatus, OFFSET_X + 200, OFFSET_Y + STATUS_HEIGHT / 1.6, '20px Lato');
            dateText.textAlign = contestNameText.textAlign = 'left';
            contestNameText.maxWidth = STATUS_WIDTH - 200 - 10;
            {
                const hitArea = new cj.Shape();
                hitArea.graphics.f('#000').r(0, -12, contestNameText.maxWidth, 24);
                contestNameText.hitArea = hitArea;
                contestNameText.cursor = 'pointer';
                contestNameText.addEventListener('click', function () {
                    location.href = standingsUrl;
                });
            }

            particles = new Array();
            for (let i = 0; i < PARTICLE_MAX; i++) {
                particles.push(newText(stageStatus, 0, 0, '64px Lato'));
                particles[i].visible = false;
            }
            if (currentHistory && currentHistory.length > 0) {
                const idx =
                    selectedIndex !== null &&
                    selectedIndex >= 0 &&
                    selectedIndex < currentHistory.length
                        ? selectedIndex
                        : currentHistory.length - 1;
                setStatus(currentHistory[idx], perfRatingHistory[idx], false);
            }
        }

        function myCustomInit() {
            if (!active) return;
            const currentHistory = window.rating_history || [];
            n = Array.isArray(currentHistory) ? currentHistory.length : 0;

            if (n === 0) {
                return;
            }

            // Draw on the module-owned canvas pair; the official
            // #ratingGraph/#ratingStatus elements are never cloned,
            // replaced or cleared.
            if (!ensureModuleCanvases()) return;
            const canvasGraph = canvasGraphEl;
            const canvasStatus = canvasStatusEl;

            const graphCtx = canvasGraph.getContext('2d');
            if (graphCtx) graphCtx.clearRect(0, 0, canvasGraph.width, canvasGraph.height);
            const statusCtx = canvasStatus.getContext('2d');
            if (statusCtx) statusCtx.clearRect(0, 0, canvasStatus.width, canvasStatus.height);

            remapPerformanceData(currentHistory);
            perfN = perfRatingHistory.length;

            // Detach the previous render before building a new stage.
            if (stageGraph) {
                try {
                    stageGraph.enableMouseOver(0);
                    stageGraph.removeAllChildren();
                    stageGraph.clear();
                } catch {}
                stageGraph = null;
            }
            if (stageStatus) {
                try {
                    stageStatus.enableMouseOver(0);
                    stageStatus.removeAllChildren();
                    stageStatus.clear();
                } catch {}
                stageStatus = null;
            }
            if (window.__atcPerfGraphTicker) {
                try {
                    cj.Ticker.removeEventListener('tick', window.__atcPerfGraphTicker);
                } catch {}
                window.__atcPerfGraphTicker = null;
            }

            stageGraph = new cj.Stage(canvasGraph);
            stageStatus = new cj.Stage(canvasStatus);
            window.__atcPerfStageGraph = stageGraph;
            window.__atcPerfStageStatus = stageStatus;

            initStage(stageGraph, canvasGraph, BASE_WIDTH_GRAPH, BASE_HEIGHT_GRAPH);
            initStage(stageStatus, canvasStatus, BASE_WIDTH_STATUS, BASE_HEIGHT_STATUS);

            xMin = 100000000000;
            xMax = 0;
            yMin = 10000;
            yMax = 0;
            for (let i = 0; i < n; i++) {
                if (!currentHistory[i] || isNaN(currentHistory[i].EndTime)) continue;
                xMin = Math.min(xMin, currentHistory[i].EndTime);
                xMax = Math.max(xMax, currentHistory[i].EndTime);
                yMin = Math.min(yMin, currentHistory[i].NewRating);
                yMax = Math.max(yMax, currentHistory[i].NewRating);
            }
            xMin -= MARGIN_VAL_X;
            xMax += MARGIN_VAL_X;
            yMin = Math.min(1500, Math.max(0, yMin - MARGIN_VAL_Y_LOW));
            yMax += MARGIN_VAL_Y_HIGH;

            perfYMin = 10000;
            perfYMax = 0;
            for (let i = 0; i < perfN; i++) {
                if (!perfRatingHistory[i] || isNaN(perfRatingHistory[i].Performance))
                    continue;
                perfYMin = Math.min(perfYMin, perfRatingHistory[i].Performance);
                perfYMax = Math.max(perfYMax, perfRatingHistory[i].Performance);
            }
            perfYMin = Math.min(1500, Math.max(0, perfYMin - MARGIN_VAL_Y_LOW));
            perfYMax += MARGIN_VAL_Y_HIGH;

            if (showPerformance && perfN > 0) {
                yMin = Math.min(yMin, perfYMin);
                yMax = Math.max(yMax, perfYMax);
            }

            initBackground();
            initUnifiedChart(currentHistory);
            stageGraph.update();
            initStatus(currentHistory);
            stageStatus.update();

            cj.Ticker.setFPS(60);
            // Never clear the shared ticker: only our own listener is
            // removed (above, by identity) so page/other-extension
            // listeners survive.
            function handleTick() {
                updateParticles();
                if (stageStatus) stageStatus.update();
            }
            window.__atcPerfGraphTicker = handleTick;
            cj.Ticker.addEventListener('tick', handleTick);
        }

        function injectOnoffButton() {
            function updateButtonState(button) {
                if (showPerformance) {
                    button.textContent = LOCALIZED_TEXT.btnOn;
                    button.className = 'btn btn-primary btn-sm';
                } else {
                    button.textContent = LOCALIZED_TEXT.btnOff;
                    button.className = 'btn btn-default btn-sm';
                }
            }

            const insertButton = document.getElementById('onoffButton');
            const downloadButton = document.getElementById('downloadGraphButton');

            const btnGroup = document.querySelector('.btn-group.btn-group-sm');
            if (btnGroup && btnGroup.parentNode) {
                const targetParent = btnGroup.parentNode;

                if (!insertButton) {
                    const newButton = document.createElement('button');
                    newButton.id = 'onoffButton';
                    newButton.style.marginLeft = '12px';
                    newButton.style.width = '180px';
                    newButton.style.textAlign = 'center';
                    newButton.style.paddingLeft = '0';
                    newButton.style.paddingRight = '0';

                    newButton.addEventListener('click', function () {
                        showPerformance = !showPerformance;
                        gmSet(SHOW_PERF_KEY, showPerformance);
                        updateButtonState(newButton);
                        newButton.blur();
                        myCustomInit();
                    });

                    updateButtonState(newButton);
                    targetParent.appendChild(newButton);
                } else {
                    updateButtonState(insertButton);
                }

                if (!downloadButton) {
                    const newDownloadBtn = document.createElement('button');
                    newDownloadBtn.id = 'downloadGraphButton';
                    newDownloadBtn.className = 'btn btn-default btn-sm';
                    newDownloadBtn.style.marginLeft = '6px';
                    newDownloadBtn.textContent = LOCALIZED_TEXT.btnDownload;

                    newDownloadBtn.addEventListener('click', function () {
                        const canvasStatus = canvasStatusEl;
                        const canvasGraph = canvasGraphEl;

                        if (canvasStatus && canvasGraph) {
                            const combinedCanvas = document.createElement('canvas');
                            const ctx = combinedCanvas.getContext('2d');

                            const w = Math.max(canvasStatus.width, canvasGraph.width);
                            const h1 = canvasStatus.height;
                            const h2 = canvasGraph.height;

                            combinedCanvas.width = w;
                            combinedCanvas.height = h1 + h2;

                            ctx.fillStyle = '#FFFFFF';
                            ctx.fillRect(0, 0, combinedCanvas.width, combinedCanvas.height);

                            ctx.drawImage(canvasStatus, 0, 0);
                            ctx.drawImage(canvasGraph, 0, h1);

                            const imageURI = combinedCanvas.toDataURL('image/png');

                            const triggerLink = document.createElement('a');
                            triggerLink.download = `${username}_atcoder_full_graph.png`;
                            triggerLink.href = imageURI;
                            document.body.appendChild(triggerLink);
                            triggerLink.click();
                            document.body.removeChild(triggerLink);
                        }
                        newDownloadBtn.blur();
                    });

                    targetParent.appendChild(newDownloadBtn);
                }
            }
        }

        async function fetchWithRetry(url, maxRetries = 4, baseDelay = 300) {
            for (let i = 0; i <= maxRetries; i++) {
                try {
                    const response = await fetch(url);
                    if (response.status === 429) {
                        if (i === maxRetries) {
                            throw new Error(`429: max retries reached (${url})`);
                        }
                        const delay = baseDelay * Math.pow(2, i);
                        await new Promise((resolve) => setTimeout(resolve, delay));
                        continue;
                    }
                    if (!response.ok) {
                        throw new Error(`HTTP Error: ${response.status}`);
                    }
                    return response;
                } catch (error) {
                    if (i === maxRetries) throw error;
                    await new Promise((resolve) => setTimeout(resolve, baseDelay));
                }
            }
        }

        async function main() {
            const gen = generation;
            const stale = () => !active || gen !== generation;
            if (!username) return;

            injectOnoffButton();
            await waitOfRatingHistory();
            if (stale()) return;

            try {
                const urlParams = new URLSearchParams(window.location.search);
                let fetchParam = '';
                if (urlParams.get('contestType') === 'heuristic') {
                    fetchParam = '?contestType=heuristic';
                }

                const parser = new DOMParser();

                const jsonResponse = await fetchWithRetry(
                    `https://atcoder.jp/users/${username}/history/json${fetchParam}`
                );
                const json = await jsonResponse.json();
                // OFF or a newer boot while the fetches were in
                // flight: bail before the next fetch or any shared
                // state (htmlPerfMap / rawJsonData) is touched.
                if (stale()) return;

                const textResponse = await fetchWithRetry(
                    `https://atcoder.jp/users/${username}/history${fetchParam}`
                );
                const text = await textResponse.text();
                // Same guard before the first mutation below; a stale
                // response must never overwrite the live generation's
                // data or trigger its render (including the
                // missing-history branch).
                if (stale()) return;

                const historyEl = parser.parseFromString(text, 'text/html').getElementById('history');
                if (!historyEl) {
                    myCustomInit();
                    return;
                }

                const rows = historyEl.querySelectorAll('tbody tr');
                htmlPerfMap.clear();

                rows.forEach((row) => {
                    const tds = row.querySelectorAll('td');
                    if (tds.length >= 5) {
                        const contestLinkEl = tds[1] && tds[1].querySelector('a');
                        const perfCell = tds[4];

                        if (contestLinkEl && perfCell) {
                            const contestName = contestLinkEl.innerText.trim();
                            const perfText = perfCell.innerText.trim();
                            if (perfText !== 'ー' && perfText !== '-' && perfText !== '') {
                                const perfNum = Number(perfText);
                                if (!isNaN(perfNum)) htmlPerfMap.set(contestName, perfNum);
                            }
                        }
                    }
                });

                rawJsonData = json;
            } catch (e) {
                console.warn('[atc-main:perf-graph] fetch error', e);
            }

            // OFF or a newer boot while the fetches were in flight:
            // bail before touching DOM, timers or listeners so no
            // stale-generation resource is ever created.
            if (stale()) return;

            myCustomInit();

            let lastLength = (window.rating_history || []).length;
            const watchTimer = setInterval(() => {
                const checkHistory = window.rating_history || [];
                if (checkHistory.length !== lastLength) {
                    lastLength = checkHistory.length;
                    myCustomInit();
                }
            }, 300);
            track(() => clearInterval(watchTimer));

            const onLoad = () => {
                setTimeout(() => {
                    // The listener is removed on teardown but an
                    // already-scheduled callback can still fire;
                    // never render for a stale generation.
                    if (!stale()) myCustomInit();
                }, 100);
            };
            window.addEventListener('load', onLoad);
            track(() => window.removeEventListener('load', onLoad));
        }

        function boot() {
            if (active || !shouldRun()) return;
            active = true;
            generation += 1;
            teardownFns = [];
            // Published only while the module is live; teardown drops it.
            window.__customInit = myCustomInit;
            main().catch((error) =>
                console.warn('[atc-main:perf-graph] init failed', error)
            );
        }

        function teardown() {
            active = false;
            for (const fn of teardownFns) {
                try {
                    fn();
                } catch {}
            }
            teardownFns = [];
            document.getElementById('onoffButton')?.remove();
            document.getElementById('downloadGraphButton')?.remove();
            if (window.__atcPerfGraphTicker && window.createjs) {
                try {
                    window.createjs.Ticker.removeEventListener(
                        'tick',
                        window.__atcPerfGraphTicker
                    );
                } catch {}
                window.__atcPerfGraphTicker = null;
            }
            // Drop our stages and canvas pair; the official
            // #ratingGraph/#ratingStatus elements were never modified,
            // so the page's own graph keeps rendering untouched.
            for (const key of ['__atcPerfStageGraph', '__atcPerfStageStatus']) {
                const stage = window[key];
                if (stage) {
                    try {
                        stage.enableMouseOver(0);
                        stage.removeAllChildren();
                        stage.clear();
                        stage.update();
                    } catch {}
                    window[key] = null;
                }
            }
            for (const el of [canvasGraphEl, canvasStatusEl]) {
                if (el) {
                    try {
                        el.remove();
                    } catch {}
                }
            }
            canvasGraphEl = null;
            canvasStatusEl = null;
            stageGraph = null;
            stageStatus = null;
            delete window.__customInit;
        }

        // Publish the lifecycle hooks so onConfig can drive boot /
        // teardown even while startApp was still polling.
        host[ID]._boot = boot;
        host[ID]._teardown = teardown;
        if (wantEnabled) {
            boot();
        }
    }

    // startApp polls for createjs/canvases itself, so it is safe to
    // run as soon as this file is injected (document_start-ish).
    startApp();
})();
