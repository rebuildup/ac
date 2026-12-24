// performance-colorizer — port of Greasy Fork #371693
// "AtCoderPerformanceColorizer" (satanic0258, MIT, version 1.0.5).
//
// On /users/<name>/history* pages, colorizes the Performance and
// Rating cells of the #history table by rating band (background
// colors plus metallic gradients for 3200+/3600+).
//
// Port notes:
//  - jQuery -> vanilla DOM; upstream hardcoded colorize mode 2
//    (background) for both columns, kept.
//  - destroy() restores each cell's original HTML.

'use strict';

(function () {
    const ID = 'performance-colorizer';
    const PERF_MODE = 2; // 0 none, 1 font, 2 background (upstream default)
    const RATE_MODE = 2;

    const restored = [];

    function colorizeCellFont(cell, value) {
        cell.textContent = '';
        if (value >= 3200) {
            const floorValue = Math.floor(value / 400) * 400;
            const img = document.createElement('img');
            img.src = `https://img.atcoder.jp/assets/icon/crown${floorValue}.gif`;
            img.alt = '';
            cell.append(img, document.createTextNode(' '));
        }
        const span = document.createElement('span');
        let cls = 'user-black';
        if (value < 400) cls = 'user-gray';
        else if (value < 800) cls = 'user-brown';
        else if (value < 1200) cls = 'user-green';
        else if (value < 1600) cls = 'user-cyan';
        else if (value < 2000) cls = 'user-blue';
        else if (value < 2400) cls = 'user-yellow';
        else if (value < 2800) cls = 'user-orange';
        else cls = 'user-red';
        span.className = cls;
        span.textContent = String(value);
        cell.appendChild(span);
    }

    function colorizeCellBackground(cell, value) {
        cell.textContent = String(value);
        let style = '';
        if (value < 3200) {
            let color = '#FFFFFF';
            if (value < 400) color = '#D9D9D9';
            else if (value < 800) color = '#D9C5B2';
            else if (value < 1200) color = '#B2D9B2';
            else if (value < 1600) color = '#B2ECEC';
            else if (value < 2000) color = '#B2B2FF';
            else if (value < 2400) color = '#ECECB2';
            else if (value < 2800) color = '#FFD9B2';
            else color = '#FFB2B2';
            style = `background-color:${color};`;
        } else if (value < 3600) {
            style =
                'background-image:linear-gradient(135deg,#E4E4E4,#EEEEEE,' +
                '#E4E4E4,#CCCCCC,#C4C4C4);';
        } else {
            style =
                'background-image:linear-gradient(135deg,#FFD325,#FDEBA6,' +
                '#FFE065,#FFCC00,#F0BE00);';
        }
        cell.style.cssText += style;
    }

    function colorizeCell(cell, mode) {
        const raw = cell.textContent.trim();
        const value = Number(raw);
        if (!Number.isFinite(value) || raw === '') return;
        if (mode === 1) colorizeCellFont(cell, value);
        else if (mode === 2) colorizeCellBackground(cell, value);
    }

    atcModules.register(ID, {
        init() {
            const path = window.location.pathname || '';
            if (!/^\/users\/[^/]+\/history/.test(path)) return;
            const table = document.getElementById('history');
            const body = table && table.tBodies[0];
            if (!body) return;
            for (const row of body.rows) {
                const cells = row.cells;
                if (cells.length < 6) continue;
                for (const [index, mode] of [
                    [4, PERF_MODE],
                    [5, RATE_MODE],
                ]) {
                    const cell = cells[index];
                    restored.push({
                        cell,
                        html: cell.innerHTML,
                        style: cell.getAttribute('style'),
                    });
                    colorizeCell(cell, mode);
                }
            }
        },
        destroy() {
            for (const { cell, html, style } of restored.splice(0)) {
                cell.innerHTML = html;
                if (style === null) cell.removeAttribute('style');
                else cell.setAttribute('style', style);
            }
        },
    });
})();
