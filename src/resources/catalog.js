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
];
