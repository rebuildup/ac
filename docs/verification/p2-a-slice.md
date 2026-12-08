# P2-A Algorithm 基本フロー縦スライス検証記録

Issue #28 の受入検証記録。Algorithm の基本競技フロー
(コンテスト参加 → ワークスペース生成 → 問題取得 → 編集 →
ローカルテスト → 提出 → 結果追跡)を、実 `ac` バイナリで
E2E 確認した結果と、既存ツール(cargo-compete / ac-test)との
比較測定をまとめる。

## 1. 検証方法

- 実 `atcoder.jp` へのトラフィック・実提出は行わない。
- `AC_ATCODER_FIXTURE_DIR` 環境変数でデーモンのゲートウェイを
  スクリプト化 fixture(`FixtureTransport` + インメモリ認証情報)
  に切り替えるテスト専用フックを追加した
  (`crates/ac/src/fixture.rs`、`daemon.rs` の `build_gateways`)。
  本番実行では未設定のため影響しない。
- fixture は `scripts/scenarios/fixtures/manifest.json` のルート表で
  URL パス+クエリ部分一致(+任意で Cookie 部分一致)に応答を返し、
  全リクエストを `requests.log` に記録する。`/settings` は
  `REVEL_SESSION` cookie の有無で 200/302→`/login` を切り替え、
  未認証パスを実挙動どおりに再現する(#89)。
  `scripts/scenarios/run.sh` が POST `/submit` の応答を 302/200 に
  切り替えた 2 シナリオ(accepted / unknown)を実行し、各シナリオで
  `ac auth` の import/status/logout も検証する。unknown 側の
  manifest は実行時に fixtures を複製してパッチする。
- 提出詳細ページ・`submissions/me` 行は送信ソースのバイト数と
  ハッシュ検証に必要なため、スクリプトが動的に生成する
  (AtCoder 同様にソースを HTML エスケープして埋め込む)。

## 2. E2E 結果(2026-11-29 実施、74 項目全て PASS)

`scripts/scenarios/run.sh` が以下を実 `ac` CLI → IPC → デーモン →
ゲートウェイの経路で確認した。証跡は `.tmp/e2e/`(git 管理外)。

| フロー | confirmed シナリオ | unknown シナリオ |
| --- | --- | --- |
| `auth status` / `import` / `logout` | 未認証は anonymous、未認証 cookie は verify-before-store で拒否、正規 cookie で authenticated+account、logout 後は再び anonymous | 同左 |
| `contest list` / `contest show` | abc351 が registerable | 同左 |
| `contest join --workspace` | セッション `e2e28` + `.ac/workspace.json` + `a/` `b/` 雛形生成 | 同左 |
| `session status` / `prepare` | timing(remaining)と workspace を返す | 同左 |
| `problem list` / `get` / `copy` | 問題一覧・サンプル取得・URL クリップボード | 同左 |
| `algorithm cases` | 5 モード生成 + YAML import + 非対応問題は `unsupported` で保守的スキップ | 同左 |
| `algorithm test` / `run` | sample 2 + manual 2 + generated 5 の計 9 ケース実行、全 PASS | 同左 |
| `submit preview` | SHA-256・バイト長・問題・言語を確定 | 同左 |
| `submit send` | POST 1 回 → `accepted` | POST → `unknown`(未分類 200) |
| バイト固定 | POST body の `sourceCode` デコード結果が preview/file と SHA-256 一致 | 同左 |
| 重複送信 | 同一バイトの再 send は in-flight 重複として拒否 | 同左 |
| `submit status` | accepted → judging → final(AC) | unknown → reconciling → **matched(hash)** → judging → final(AC) |
| `submit list` | 履歴 + 前回差分を返す | 同左 |

### 提出安全性の確認ポイント(ADR-0005 / spike #8)

- **バイト固定**: preview・send・POST body・ファイルの 4 者で
  SHA-256 が一致することを requests.log から検証した。
- **重複 in-flight 拒否**: `IN_FLIGHT` 状態の同一
  (contest, problem, sha256) intent があると
  `DuplicateInFlight` で拒否されることを確認。
- **unknown の非自動再送**: 未分類応答で `unknown` になった
  レコードは resend されず、`submit status` が
  `submissions/me` 照合 → 詳細ページのソース SHA-256 で
  `matched(confidence=hash)` → status/json 追跡で `final` に
  到達することを確認。照合は
  `crates/ac-services/src/submit/reconcile.rs` の純粋関数
  + `pipeline.rs` のテスト(`unknown_never_resends_and_reconciles_by_hash` 等)
  で単体検証済み。
- **クラッシュ復旧**: `sending` 状態のレコードはデーモン起動時に
  `recover_sending` で `unknown` に退避され、自動再送されない
  (`daemon.rs` の `submit_gateway`)。

## 3. AC 対応

- **AC-05(ac-test 互換・期待出力なしの扱い)**: ✅
  - 生成ケースは `testcases/generated/*.in` に期待出力なしで
    配置され、`algorithm test` では `verdict=ExecutionPass`
    (終了コード・タイムアウト・メモリのみ)として扱われる。
    サンプル/手動ケースは `CasePass`(出力照合)と区別される。
  - `--import` で cargo-compete 形式 YAML(`cases:` +
    `name`/`in`/`out`)を `<name>.in`/`.out` に展開できる。
  - 解析不能な制約(実数・多次元・厳密不等号など)は
    `unsupported` 理由付きでスキップされ、誤生成しない。
- **AC-01(CLI 導入 → Algorithm 提出結果確認まで CLI 完結)**:
  ⚠️ 部分確認。fixture 環境では全ステップが CLI のみで完結する
  ことを確認したが、**実機(atcoder.jp 実ログイン・実提出)での
  確認は Issue #51 の人間検証に委譲**する。fixture は HTML 構造を
  模したものであり、実ページのマークアップ差異・レート制限・
  実際の審判時間は未検証。

## 4. 既存ツールとの比較

### 操作コマンド数(コアループ: 参加 → 初回テスト → 提出)

| 工程 | ac | cargo-compete + ac-test |
| --- | --- | --- |
| 初期セットアップ | なし(デーモン自動起動) | `cargo compete init` + `compete.toml` 記述(コンテストごと) |
| ログイン | ブラウザで `ac` 認証フロー(#7 系、別 Issue) | `cargo compete login`(cookie 保存) |
| 参加登録 | `ac contest join` 1 コマンド(登録+セッション+WS 生成) | `cargo compete participate` |
| 問題・ケース取得 | `problem get` / `algorithm cases`(生成+YAML import) | 問題ごとに `cargo compete new` + ac-test はブラウザ userscript で YAML 生成 |
| ローカルテスト | `ac algorithm test` | `cargo compete test` |
| 提出 | `submit preview` → `submit send` → `submit status` | `cargo compete submit`(`--no-test`/`--no-watch` 任意、test 内蔵) |
| 結果確認 | `submit status` / `submit list`(照合・追跡を CLI で完結) | `cargo compete watch` またはブラウザ |

ac は contest 全体のワークスペースを 1 回の `join` で生成するため、
問題ごとの `new` 相当工程が不要。逆に `submit` は preview/send/status
の 3 コマンドに分かれるが、バイト固定と照合の監査性を優先した設計
(ADR-0005)。ac-test のケース生成は #26 で Level-1 制約部分集合として
移植済みで、cargo-compete 互換 YAML の取込も可能。

### レイテンシ実測(macOS、fixture ゲートウェイ、debug ビルド)

| 操作 | 実測 | 備考 |
| --- | --- | --- |
| `problem get` 初回 | 0.78 s | デーモン spawn + fixture fetch 込み |
| `problem get` キャッシュ後 | 0.01–0.02 s | 共有キャッシュ配信、ネットワークなし |
| `session status` | ~0.01 s ×10 | CLI spawn + IPC 1 往復 |
| `algorithm test`(ビルド済み、9 ケース) | 0.30–0.45 s | 初回ビルド 776 ms、ケースあたり ~165–212 ms(プロセス起動+実行) |
| `algorithm run` | 0.13–0.21 s | `cargo run` 直接(0.11–0.23 s)と同等 |
| `submit preview` / `submit list` | ~0.01 s | fixture 経由でも体感差なし |

ローカル実行系は `cargo` 直接実行と同等のオーバーヘッドに収まる。
ネットワーク系は fixture では計測不能なため、実機レイテンシ・
レート制限挙動は #51 で確認する。

## 5. 実機検証が必要な残項目(#51 へ引き継ぎ)

- 実 atcoder.jp でのログイン・セッション維持・CSRF 取得。
- 実提出 POST の応答分類(302/エラー頁/タイムアウト)と実際の
  `submissions/me`・`status/json`・詳細ページのマークアップ適合。
- 実際の審判時間における `submit status` ポーリング間隔の妥当性。
- レート制限ポリシー(`ac-network` の DataKind 別)の実挙動。

## 6. 既知の制限

- `algorithm cases` の生成は Level-1 制約部分集合(整数スカラー +
  1 次元整数配列)のみ。対応外は `unsupported` で明示スキップ。
- 生成ケースは期待出力を持たず実行チェックのみ(AC-05 の設計通り)。
- `submit status` は 1 回の呼び出しで 1 ステップのみ進む。
  自動ポーリング/-watch は未実装(`submit list` で pending を
  列挙して追跡する運用)。
- 対象解決は `--session`/`--file`/cwd ヒント依存。曖昧時は
  終了コード 2 で候補を列挙する(`docs/cli.md`)。
- cargo-compete ワークスペースの adopt は `contest join
  --workspace <既存dir>` で行い、ソースは上書きしない
  (`docs/workspace-layout.md`)。`compete.toml` の testcase YAML
  運用との完全互換(システムテストケースの自動取込など)は
  今後の Issue で扱う。
