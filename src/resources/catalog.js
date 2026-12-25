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
        id: 'dropdown-tasks',
        title: '問題タブのドロップダウン',
        description:
            'コンテストページで問題タブにホバーすると全問題一覧を表示します（AtCoder Dropdown Tasks 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'all-open',
        title: '全ての問題を一括オープン',
        description:
            '問題一覧の横に「全ての問題」タブを追加し、クリックで最大20件の問題ページを開きます（atcoder_all_open 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'language-buttons',
        title: '言語選択ボタン',
        description:
            '提出フォームの言語セレクタ横に、よく使う言語のワンクリックボタンを追加します（AtCoderLanguageButtons 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'user-colorizer',
        title: '提出ユーザーのレート色付け',
        description:
            '提出一覧のユーザー名をレート帯とランキングに応じて色付けします（AtCoder Submission User Colorizer 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'performance-colorizer',
        title: '成績ページのパフォーマンス色付け',
        description:
            '/users/<name>/history のパフォーマンス・レート値をレート帯で色付けします（AtCoderPerformanceColorizer 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/users/'],
    },
    {
        id: 'difficulty-display',
        title: 'AtCoder Problems 難易度表示',
        description:
            '問題リンクに推定難易度円を表示し、問題ページに難易度と提出状況を追加します。kenkoooo.com の公開データを読み取ります（atcoder-difficulty-display 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/contests/', '/settings'],
    },
    {
        id: 'all-editorials',
        title: '解説ぜんぶ見る',
        description:
            'コンテストの解説一覧ページで、各問題の解説をその場に展開して一覧表示します（View All Editorials 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'ac-predictor',
        title: 'ac-predictor（レート予測）',
        description:
            '順位表・ユーザーページ・問題ページに推定パフォーマンス/レートを表示します。full は拡張順位表・バーチャル対応、minimal は順位表のみ（ac-predictor / ac-predictor-minimal 統合移植）',
        defaultEnabled: true,
        modes: [
            { id: 'full', label: 'フル（拡張順位表・バーチャル含む）' },
            { id: 'minimal', label: 'ミニマル（順位表のみ）' },
        ],
    },
    {
        id: 'result-notifier',
        title: '判定結果通知',
        description:
            '自分の提出の判定が確定したときページ上に通知を表示します（AtCoderResultNotifier 移植）',
        defaultEnabled: true,
    },
    {
        id: 'standings-analysis',
        title: '順位表分析',
        description:
            'コンテスト順位表の先頭に問題ごとの正解率・ペナルティ・内部レート分布を表示します（AtCoderStandingsAnalysis 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
        world: 'main',
    },
    {
        id: 'perf-graph',
        title: 'パフォーマンスグラフ',
        description:
            '/users/<name>?graph=rating のレーティンググラフにパフォーマンス推移を重ねて表示します（New AtCoder Perf Graph 移植）',
        defaultEnabled: true,
        urlPrefixes: ['/users/'],
        world: 'main',
    },
];
