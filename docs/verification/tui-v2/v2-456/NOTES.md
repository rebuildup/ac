# TUI v2 初回導線の実操作記録

観察日: 2026-12-05。TUI v2 の標準起動を macOS の 120×36 PTY で操作した。AtCoder 通信は `scripts/e2e/fixtures` の fixture transport に限定し、実サイトへの通信・提出 POST は行っていない。

## 再現

```sh
scripts/tty-evidence/run.sh v2home v2alg
```

`run.sh` は実行ごとにfixtureを複製し、`state-v2home` / `state-v2alg` を分けて起動する。`v2home` は引数なしの `ac` 起動から空のHome・Help・Discover・Joinまで、`v2alg` はJoin後の再開・問題操作・テスト・提出拒否・編集までを操作する。

## 確認した操作

- 空のHomeにコンテスト検索、URL入力、認証状態、Helpが表示される。`?` のHelpはPractice開始からテストまでの短い手順と、その時点で利用可能なキーを示す。
- HelpからDiscoverへ進み、終了済みfixture contestをPracticeでJoinする。Practice/Createが初期選択で、Join確認は明示操作を要求する。
- Join後に問題文へ着地し、Homeへ戻った後も最近の競技から再開できる。
- 問題一覧、statement、fixture提供のサンプルケース保存、editor起動・復帰、Testsを操作する。Tests画面はworkspace build成功、サンプル2件PASS、ケース入力と期待値・実値を表示した。
- AnalysisのSource/Spec/Max/IO画面、Submissions画面、clipboard、problem切替、sidebar表示も確認する。
- 匿名状態の提出操作は `AtCoder authentication required` で止まる。`fixture-requests.log` はGETのみで、submit POSTはない。

## 記録ファイル

| ファイル | 記録内容 |
| --- | --- |
| `v2-home-empty.txt` / `v2-help-onboarding.txt` | 初回HomeとHelpの操作説明 |
| `v2-discover.txt` / `v2-join-review.txt` / `v2-join-confirm.txt` / `v2-join-done.txt` | 検索・Practice Join・明示確認・Join後の問題画面 |
| `v2alg-statement.txt` / `v2alg-tests.txt` | 問題表示と2件PASSの実行結果 |
| `v2alg-submit-preview.txt` | 認証要求で停止する提出境界 |
| `v2alg-copy-done.txt` / `clipboard-statement.txt` | statementのclipboard出力 |
| `v2alg-editor-returned.txt` / `editor.log` | editor呼出しと復帰 |
| `fixture-requests.log` | fixtureに送られたHTTP要求。POSTがないことを確認 |

## この証拠で扱わない条件

この記録は、初回のTUI導線がfixture上で実操作できることの証拠である。初見利用者によるヒントなしの評価、AtCoder実サービスでの匿名フロー、ブラウザログイン、任意cwdからの `ac test <contest> <problem>`、問題取得時の自動ケース生成・静的解析、ネイティブWindowsでの実行は確認していない。これらをU07/P09〜P11の受入済みとは扱わない。
