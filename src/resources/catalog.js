// atc extension module catalog.
//
// Single source of truth for page-assist module metadata: the
// content-script bootstrap (modules.js) and the options page
// (options.js) both read this list. An entry only appears here once
// its behavior file under modules/ ships — the Rust export test keeps
// the manifest, this catalog, and the files on disk consistent.
//
// Entry shape:
//   id               stable identifier, matches modules/<id>.js
//   title            options-page label (Japanese UI)
//   description      one-line explanation shown under the title
//   group            options-page section: 'contest' | 'analysis' |
//                    'review' — user-facing purpose, not the
//                    upstream script's name
//   defaultEnabled   initial state before the user chooses
//                    (permission-requiring modules stay OFF until
//                    explicit opt-in)
//   requiresPermission  informational flag; the options page notes
//                    that the feature asks for extra browser rights
//   urlPrefixes      pathname prefixes where the module may run;
//                    empty means every atcoder.jp page
//   modes            optional exclusive choices, e.g.
//                    [{ id: 'full', label: '…' }, { id: 'minimal', … }]
//   world            optional; 'main' marks modules that must run in
//                    the page MAIN world (they need page globals such
//                    as Vue instances or CreateJS). They ship under
//                    main/<id>.js, are injected by background.js via
//                    chrome.scripting.executeScript, and are not part
//                    of the content_scripts list.

'use strict';

globalThis.atcCatalog = [
    {
        id: 'problem-nav',
        title: '問題ナビゲーション',
        description:
            '問題タブにホバーすると全問題一覧を表示します。list-open モードでは一覧の末尾から明示操作で最大20件を一括オープンできます（旧 dropdown-tasks + all-open 統合）',
        group: 'contest',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
        modes: [
            { id: 'list-open', label: '一覧 + 一括オープン' },
            { id: 'list', label: '一覧のみ' },
        ],
    },
    {
        id: 'language-buttons',
        title: '言語選択ボタン',
        description:
            '提出フォームの言語セレクタ横に、よく使う言語のワンクリックボタンを追加します',
        group: 'contest',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'result-notifier',
        title: '判定結果通知',
        description:
            '自分の提出の判定が確定したときページ上に通知を表示します',
        group: 'contest',
        defaultEnabled: true,
        // Only contest pages can host the submissions/me status
        // feed the module polls; nothing to do elsewhere.
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'run-status',
        title: 'atc 実行状態表示',
        description:
            '問題ページ・問題一覧に、atc のサンプル実行と atc 記録の公式判定をコンパクトに表示します（ブリッジ接続時のみ）',
        group: 'contest',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'difficulty-display',
        title: 'AtCoder Problems 難易度表示',
        description:
            '問題リンクに推定難易度を表示します。kenkoooo.com の公開データを読み取る非公式の推定値です',
        group: 'analysis',
        defaultEnabled: true,
        urlPrefixes: ['/contests/', '/settings'],
    },
    {
        id: 'ac-predictor',
        title: 'ac-predictor（レート予測）',
        description:
            '順位表・ユーザーページ・問題ページに推定パフォーマンス/レートを表示します（非公式予測）。full は拡張順位表・バーチャル対応、minimal は順位表のみ',
        group: 'analysis',
        defaultEnabled: true,
        // Scoped to contest + user pages only: the estimator must
        // never appear on the contests index, login, settings, or
        // other unrelated atcoder.jp pages (audit #858).
        urlPrefixes: ['/contests/', '/users/'],
        modes: [
            { id: 'full', label: 'フル（拡張順位表・バーチャル含む）' },
            { id: 'minimal', label: 'ミニマル（順位表のみ）' },
        ],
    },
    {
        id: 'standings-analysis',
        title: '順位表分析',
        description:
            'コンテスト順位表の先頭に問題ごとの正解率・ペナルティ・内部レート分布を表示します',
        group: 'analysis',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
        world: 'main',
    },
    {
        id: 'perf-graph',
        title: 'パフォーマンスグラフ',
        description:
            '/users/<name>?graph=rating のレーティンググラフにパフォーマンス推移を重ねて表示します',
        group: 'analysis',
        defaultEnabled: true,
        urlPrefixes: ['/users/'],
        world: 'main',
    },
    {
        id: 'user-colorizer',
        title: '提出ユーザーのレート色付け',
        description:
            '提出一覧のユーザー名をレート帯とランキングに応じて色付けします',
        group: 'review',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'performance-colorizer',
        title: '成績ページのパフォーマンス色付け',
        description:
            '/users/<name>/history のパフォーマンス・レート値をレート帯で色付けします',
        group: 'review',
        defaultEnabled: true,
        urlPrefixes: ['/users/'],
    },
    {
        id: 'all-editorials',
        title: '解説ぜんぶ見る',
        description:
            'コンテストの解説一覧ページで、各問題の解説をその場に展開して一覧表示します',
        group: 'review',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
];
