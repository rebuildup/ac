// language-buttons — clean-room reimplementation of the behavior of
// Greasy Fork #421663 "AtCoderLanguageButtons" v0.3.0 (magurofly;
// license field verified empty via the Greasy Fork API on
// 2026-12-24). The upstream script declares no license on
// Greasy Fork and is all-rights-reserved, so this file was written independently
// against the documented behavior; no upstream source code is
// included.
//
// Adds one-click language buttons next to the submit form's language
// selector, plus a small config UI to choose which languages get
// buttons. Persists the chosen languages and last-used language in
// chrome.storage.local instead of GM_setValue.
//
// Port notes:
//  - jQuery -> vanilla DOM; select change is dispatched as a native
//    'change' event so AtCoder's own handler still runs.
//  - upstream drove a Bootstrap modal via bootstrap.js; this port
//    builds its own modal DOM and toggles it manually (no
//    bootstrap.js dependency).

'use strict';

(function () {
    const ID = 'language-buttons';
    const STORAGE_KEY = 'atc.module.language-buttons';

    let group = null;
    let cog = null;
    let modal = null;
    let choices = new Map(); // langId -> { checkbox, label }
    const state = { languages: [], choice: null };
    let loaded = false;
    let active = false;
    let langSelectEl = null;
    let selectChangeHandler = null;

    function loadState() {
        if (loaded) return Promise.resolve(state);
        loaded = true;
        return chrome.storage.local
            .get(STORAGE_KEY)
            .then((stored) => {
                const value = stored && stored[STORAGE_KEY];
                if (value && typeof value === 'object') {
                    if (Array.isArray(value.languages)) {
                        state.languages = value.languages.filter(
                            (x) => typeof x === 'string'
                        );
                    }
                    if (typeof value.choice === 'string') state.choice = value.choice;
                }
            })
            .catch(() => {});
    }

    function saveState() {
        chrome.storage.local.set({ [STORAGE_KEY]: state }).catch(() => {});
    }

    function langSelect() {
        return document.querySelector(
            "#select-lang select[name='data.LanguageId']"
        );
    }

    function updateButtons() {
        if (!group) return;
        group.textContent = '';
        const wanted = new Set(state.languages);
        for (const [langId, info] of choices) {
            if (!wanted.has(langId)) continue;
            const button = document.createElement('button');
            button.type = 'button';
            button.className = 'btn btn-default';
            button.dataset.languageId = langId;
            button.textContent = info.label;
            button.addEventListener('click', () => {
                const select = langSelect();
                if (!select) return;
                select.value = langId;
                select.dispatchEvent(new Event('change', { bubbles: true }));
            });
            group.appendChild(button);
        }
        highlightButtons();
    }

    function highlightButtons() {
        if (!group) return;
        const select = langSelect();
        const current = select ? select.value : null;
        for (const button of group.children) {
            button.classList.remove('btn-default', 'btn-success');
            button.classList.add(
                button.dataset.languageId === current ? 'btn-success' : 'btn-default'
            );
        }
    }

    function showModal() {
        for (const [langId, info] of choices) {
            info.checkbox.checked = state.languages.includes(langId);
        }
        modal.style.display = 'block';
        modal.classList.add('in');
        document.body.classList.add('modal-open');
    }

    function hideModal() {
        modal.style.display = 'none';
        modal.classList.remove('in');
        document.body.classList.remove('modal-open');
    }

    function buildModal() {
        modal = document.createElement('div');
        modal.className = 'modal fade';
        modal.setAttribute('role', 'dialog');
        modal.innerHTML =
            '<div class="modal-dialog">' +
            '<div class="modal-content">' +
            '<div class="modal-header">' +
            '<button type="button" class="close" aria-label="Close">' +
            '<span aria-hidden="true">&times;</span></button>' +
            '<h4 class="modal-title">AtCoderLanguageButtons</h4>' +
            '</div>' +
            '<div class="modal-body">' +
            '<p>ボタンを表示する言語を選択してください</p>' +
            '<div id="atc-lb-langs"></div>' +
            '</div>' +
            '</div>' +
            '</div>';
        modal.querySelector('.close').addEventListener('click', hideModal);
        modal.addEventListener('click', (event) => {
            if (event.target === modal) hideModal();
        });
        const langsBox = modal.querySelector('#atc-lb-langs');
        const select = document.querySelector('#select-lang select');
        if (select) {
            for (const option of select.querySelectorAll('option[value]')) {
                const checkbox = document.createElement('input');
                checkbox.type = 'checkbox';
                checkbox.value = option.value;
                checkbox.addEventListener('change', () => {
                    const set = new Set(state.languages);
                    if (checkbox.checked) set.add(checkbox.value);
                    else set.delete(checkbox.value);
                    state.languages = [...set];
                    saveState();
                    updateButtons();
                });
                choices.set(option.value, {
                    checkbox,
                    label: option.textContent.trim(),
                });
                const label = document.createElement('label');
                label.appendChild(checkbox);
                label.appendChild(document.createTextNode(' ' + option.textContent.trim()));
                const wrapper = document.createElement('div');
                wrapper.className = 'checkbox';
                wrapper.appendChild(label);
                langsBox.appendChild(wrapper);
            }
        }
        document.body.appendChild(modal);
    }

    atcModules.register(ID, {
        init() {
            active = true;
            const path = window.location.pathname || '';
            if (!/^\/contests\/[^/]+\/(tasks\/[^/]+|submit|custom_test)/.test(path)) {
                return;
            }
            const container = document.getElementById('select-lang');
            const select = langSelect();
            if (!container || !select) return;

            group = document.createElement('span');
            container.appendChild(group);

            cog = document.createElement('button');
            cog.type = 'button';
            cog.className = 'glyphicon glyphicon-cog';
            cog.style.cssText = 'background:none;border:none;cursor:pointer;';
            cog.addEventListener('click', showModal);
            container.appendChild(cog);

            buildModal();

            langSelectEl = select;
            selectChangeHandler = () => {
                state.choice = select.value;
                saveState();
                highlightButtons();
            };
            select.addEventListener('change', selectChangeHandler);

            loadState().then(() => {
                if (!active) return;
                if (state.choice && !select.value) {
                    select.value = state.choice;
                    select.dispatchEvent(new Event('change', { bubbles: true }));
                }
                updateButtons();
            });
        },
        destroy() {
            active = false;
            if (langSelectEl && selectChangeHandler) {
                langSelectEl.removeEventListener('change', selectChangeHandler);
            }
            langSelectEl = null;
            selectChangeHandler = null;
            if (group) group.remove();
            if (cog) cog.remove();
            if (modal) modal.remove();
            group = cog = modal = null;
            choices = new Map();
        },
    });
})();
