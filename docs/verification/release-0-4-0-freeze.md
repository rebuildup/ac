# v0.4.0 リリース freeze 記録

v0.4.0 リリース候補の freeze 判定記録。正本は Issue #440
(公開準備)、#409(性能契約§2)、#392(release→main checklist)、
`docs/release.md`。機能・解析精度の候補検証は
`ra2-release-candidate-v040.md` を正本とし、本記録は freeze
時点の統合状態・性能・永続化・配布物の確証を集約する。

## freeze 対象

- 系統: `release-0-4-0`(RA2 収束線、`main` から分岐)
- freeze SHA: PR #440(`440` → `release-0-4-0`)merge 後の
  `release-0-4-0` head。Release PR 本文に確定 SHA を記録する
- 版数: workspace `0.4.0`(全 19 メンバーの Cargo.toml と
  Cargo.lock を更新。`ac-eval` は `publish = false` の内部
  クレート)

## 統合ツリー

- `release-0-3-0` の保守修正 4 件を系統間 merge で還流済み
  (PR #440、merge commit `33bfd79`):
  - #277 TUI daemon 呼出タイムアウト(`tui/mod.rs` は
    first_data 計測追加と競合したため両者を併存させて解消)
  - #292 タグ時プラットフォーム別バイナリ配布
    (`publish.yml` binaries job)
  - #306 daemon ping の build identity / state root 公開
  - #281 v0.3.0 publish 実行記録
- 還流後 `release-0-3-0` は `release-0-4-0` の祖先となり、
  `git merge-base --is-ancestor` で確認済み。
- `mise run check`(fmt + clippy `-D warnings` + workspace
  tests)は merge・版数更新を含む freeze 候補で全緑
  (ac crate 249 tests を含む)。

## 性能証拠(性能契約 §2)

`quality-acceptance.md` §2 の定量目標を、macOS(Apple Silicon)
と WSL2(8C/20GB、基準環境適合)の両方で実測受入した。
閾値の緩和・timeout/Unknown による見かけ上の高速化はない。

- 全行の測定値と条件は Issue #409 のコメントを正本とする。
- WSL2 で未達だった 3 行は PR #439 で解消:
  - ext cold 解析: 12 題フルセット最大 4411ms(abc483_e)、
    他 ≤2785ms → P95 ≤5s
  - テスト管理オーバーヘッド: 33–42ms → ≤50ms
  - TUI first_data: 95–98ms ×5 → ≤100ms
- AC-19 非退行: 性能変更前後で 40/40 タスクが canonical 同一、
  `gate_cd_ac19_pass: true`。
- 計測上の注意: 共有ホストで外部ワークロードが CPU を飽和
  させた状態では ext cold 末尾課題が 4.9–5.6s に達し得る。
  基準環境の計測は負荷のない状態を前提とする。

## 永続化保証

- 競技状態・セッション・ジョブ・実験/試行・キャッシュは
  SQLite WAL(`state.db`)と通常ファイルが正本
  (ADR-0003)。スキーマは `ac-services/src/data.rs`。
- daemon 再起動回復はユニットテストで担保:
  `runtime_restores_sessions_across_reopen`、
  ジョブ回収・再キュー(`recover_requeues_dead_jobs_*`)、
  実験 manifest の file store 復元
  (`restart_restores_manifest_from_file_store`)等。
- freeze 候補バイナリ(v0.4.0)での実測スモーク:
  隔離 `XDG_STATE_HOME` で daemon 起動 → `state.db` + WAL
  生成 → `daemon stop` → 再起動 → `daemon status` 正常・
  state.db 保持を確認。
- `ac-services` の SQLite 接続は WAL + `synchronous=NORMAL`
  (PR #439 でレイテンシ改善のため FULL から変更)。
  NORMAL はアプリケーション crash には耐えるが、OS クラッシュ
  / 電源断では最後の commit を失い得る。競技データの正本は
  AtCoder 公式と通常ファイルであり、DB は派生状態のため
  このトレードオフを許容する判断とした。

## 配布物

- `scripts/release/publish.sh plan` が 0.4.0 の未公開 18
  ユニット(`atcoder-cli` + 公開対象 `ac-*` 17 クレート)を
  依存順に列挙することを確認。`ac-eval` は `publish = false`。
- `publish.yml` はタグ push で OIDC(Trusted Publishing)による
  依存順 publish と、プラットフォーム別 `ac` バイナリの
  GitHub Release 添付(#292)を行う。trusted publisher は
  v0.3.0 公開時に全 18 ユニット分を登録済み
  (`release-0-3-0-publish.md` §3)のため、v0.4.0 での
  手動登録は不要。
- `x86_64-apple-darwin` の runner は `macos-15-intel`
  (Issue #446。`macos-13` は GitHub の廃止対象のため、
  Intel x86_64 の公式移行先へ変更)。unix package step
  (tar.gz + sha256 sidecar)はローカル macOS で実コマンドを
  再現し、生成物の展開・`ac --version` 起動まで確認済み。
- リリースノート `docs/release-notes/0.4.0.md` を作成済み。
- 公開は `release-0-4-0 → main` merge → `v0.4.0` タグの順。
  tag push が publish を起動するため、merge 承認までは
  タグを作成しない。

## release→main checklist(#392 引き継ぎ)

Release PR merge 前に以下を確認する(詳細は #392):

1. `git log origin/main --grep='^Revert "Merge pull request'`
   で revert 履歴を確認(revert-of-merge `3544fd2` が存在)。
2. `git diff origin/main...origin/release-0-4-0` で #384 関連
   ファイル(`crates/ac-binding/src/itersem.rs`、
   `interpret.rs` の Defer/span-disambiguation、`binding.rs`
   テスト、`docs/spikes/closure/382-*.md`)が main 側に無いことを確認。
3. merge 後に `git diff origin/release-0-4-0 origin/main` が
   空または release 側追加分のみであることを確認。
