# ADR-0003: 管理主体の実行形態(デーモン vs デーモンレス)

- Status: Accepted(2026-11-29、P0スパイク #10 の実測に基づき
  H-A を採用。証拠: `docs/spikes/platform/10-daemon-architecture-comparison.md`)
- Date: 2026-11-28

## Context

基本文書 §9 は「一つの Rust デーモンをバックエンドの管理主体」
とするが、決定文書 §2 は「単一の競技セッション・継続ジョブ・
状態管理主体を維持しつつ、OS起動時常駐は不要。必要時起動・
競技/ジョブ中維持・アイドル終了を第一候補とし、P0 で
デーモンレス CLI + SQLite との比較を行い ADR で確定する」
と変更した。実装形態は未確定である。

## Options considered

- **H-A(第一候補)**: オンデマンド型デーモン。必要時起動、
  競技・ジョブ中維持、アイドル終了。OS 起動時常駐はしない。
- **H-B**: デーモンレス CLI + SQLite。永続状態のみ共有し、
  実行中状態管理を持たない。

## Decision

**H-A(オンデマンド型デーモン)を採用する。**

スパイク実測(macOS arm64、使い捨てプロトタイプ)の要点:

- ワンショット操作の速度差は誤差範囲(H-A ~2.44ms vs H-B ~2.20ms)。
  IPC RTT は ~0.005ms で目標 5ms を大きく下回る。
- H-B(デーモンレス)ではクライアント終了後のジョブが
  進捗・キャンセル・結果回収の経路を失い、AC-06/AC-08 を満たせない。
  実行中状態管理は製品の中核要求であり、H-B はそれを
  分散デーモンの寄せ集めとして再発明することになる。
- SQLite WAL + `BEGIN IMMEDIATE` + busy retry で並行書き込みの
  整合は確保可能(16/16)。この discipline は H-A でも必要。

形態: 必要時起動・競技/ジョブ中維持・アイドル終了。
OS 起動時常駐はしない。永続状態は SQLite + 通常ファイル。
単一インスタンス保証・重複起動防止は spike #14 の設計
(固定エンドポイント+接続ハンドシェイク+lockfile)に従う。

### Ownership scope revision (2026-12-10, issue #480)

デーモン形態の決定(H-A)は変更しない。所有境界だけを、
ユーザー共通の XDG/home 配下から **利用者プロジェクトルート配下の
`.ac/`** へ改める。

- プロジェクトルートは `<root>/.ac/project.json` を持つディレクトリのみ。
  Git root・cwd・`$HOME` からの暗黙推定は行わない。root 内の任意 cwd からは
  祖先方向に marker を探し、root 外からは `--project PATH` の明示指定のみを
  受け付ける。プロジェクト未確定の操作は永続状態・デーモンを生成しない。
- `.ac/` は ac 所有領域であり、`state.db`(+WAL)、`files/`、`jobs/`、
  `workspaces/`、`cache/`、`tmp/`(一時作業領域)、`tokens/`、
  `analyze-reports/`、`tui-theme`、`ac.sock`、`ac.lock` をすべて内側に置く。
  単一インスタンス保証はプロジェクトごとの socket+lockfile で実現し、
  プロジェクト間の誤接続・再起動・submit を防ぐ。
- OS IPC 名前空間の制約として、Unix socket path は `sun_path` 長に制約される。
  canonical な `<project>/.ac/ac.sock` が収まらない場合は、ユーザー共通領域へ
  fallback せず endpoint 作成を失敗させる。Windows Named Pipe は ADR-0006 の
  Phase 2 境界に従う。
- 既存の `~/.local/state/ac` / `$XDG_*` 配下の状態は自動削除・移動・共有しない。
  移行は `ac project init` で新しいプロジェクト境界を明示的に作り、必要な
  workspace/session を再作成または明示的に adopt する非破壊契約とする。
  外部 credential store・browser・package manager cache は別所有領域であり、
  この境界の対象外とする。ただし ac が verify-then-store で確定する
  AtCoder session credential は ADR-0019 により `.ac/credentials/`
  の project-local store へ所有を移した。

## Consequences

- IPC・セッション・ジョブ管理はデーモン常駐を前提に設計する。
- 永続化スキーマは SQLite + ファイル正本で確定してよい。
- P1 で決める残件: アイドルタイムアウト値、デーモン再起動時の
  孤児ジョブの re-adopt/lost 契約、TUI 向けイベント購読の実装。
- 実測は macOS のみ。Windows Named Pipe / WSL は ADR-0006 の
  段階化に従い後続検証とする。
