# Target Architecture — 正本

基本文書 §9・決定文書 §2・設計書 v0.2.1 §3 と ADR-0008 を統合した目標構成。
**未確定の技術判断は仮説として明示**し、確定は P0 スパイクと ADR で行う。
静的資源解析ラインの境界は ADR-0008・ADR-0009・ADR-0010 と §8 に記録する。

## 1. 全体構成(基本文書 §9 の mermaid を継承)

```text
CLI / TUI / Editor連携 / (任意の)ブラウザ連携
        │  認証済みローカルIPC + イベント購読
        ▼
┌─ 管理主体(単一。実装形態は §3 の仮説) ─────────────┐
│ 競技セッション・対象解決・ルールポリシー            │
│   ├─ Algorithm Engine   (正答検証・ケース・順位系) │
│   ├─ Heuristic Engine   (実験・評価・候補)          │
│   └─ 共通サービス                                  │
│      ├─ AtCoder通信・認証・キャッシュ               │
│      ├─ ジョブ・実行・環境管理                      │
│      ├─ 提出・出典・証跡                            │
│      ├─ 録画連携(既存エンジンへの操作)              │
│      └─ データ・イベント(SQLite+ファイル)          │
└───────────────────────────────────────────────────┘
        │                    │
   AtCoder公式/非公式源    子プロセス(コンパイラ・評価器・録画)
```

## 2. 責務と所有権(基本文書 §9.1 を正本化)

| 責務 | 所有するもの | 所有しないもの |
| --- | --- | --- |
| セッション管理 | コンテスト・部門・アカウント・ワークスペース・ルール・ジョブの関連付けとライフサイクル。単一のグローバル「現在の問題」に依存せず、長期AHCと別競技・練習が混在可能 | 個別評価ロジック |
| AtCoder通信 | HTTP、HTML/JSON解析、認証、取得要求集約、共有キャッシュ、制限・バックオフ、公式仕様変更の隔離。公式内部JSONを安定APIとみなさない | クライアント側表示 |
| Algorithm Engine | Task/Solution/Case/TestRun/Verdict/Submission/PracticeAttempt の状態遷移・統計 | HEC側の実験モデル |
| Heuristic Engine | EvaluationToolset/SeedSet/Candidate/Experiment/Trial/Score/Baseline/Comparison/Sweep/Visualization | A側の判定モデル |
| ジョブ管理 | 優先度・並列度・プロセス回収・キャンセル・進捗・ログ・制限。競技中の軽量操作と大量AHC評価・録画・アップロードの資源競合を制御 | 評価意味論 |
| 永続化 | 競技状態・提出意図/結果・評価履歴・証跡メタデータ・キャッシュ。編集可能ソースは通常ファイルが正本。大容量成果物をDBに無制限格納しない | 公式データの正本性(公式が正本) |
| クライアント | 表示・入力・エディタ/クリップボード連携。長時間処理はクライアント終了で消失しない | 通信・キャッシュ・セッションの重複実装 |

Algorithm と Heuristic は**直接依存させず共通サービスを利用**する。
共通の巨大 Verdict 型や万能 Experiment 型で両者を押し込めない
(基本文書 §9.1)。

### 2.1 ac 所有状態の配置(#480)

ac が所有する永続状態・実行資源は、利用者プロジェクトルート配下の
`.ac/` に閉じる。プロジェクトルートは `<root>/.ac/project.json` を
持つディレクトリのみが正本であり、Git root・cwd・`$HOME`・XDG からの
暗黙推定はしない。root 内の任意 cwd からは祖先方向に marker を探し、
root 外からは `--project PATH` の明示指定だけを受け付ける。
プロジェクト未確定の操作は永続状態・デーモンを生成しない。

`.ac/` には SQLite DB(+WAL)、file 正本、job/analysis workspace、
公式データ・解析 cache、owner-cleaned な一時作業領域、
submission/session 履歴、token、TUI theme、
および per-project daemon の `ac.sock`/`ac.lock` を置く。単一
インスタンス保証はプロジェクトごとの endpoint+lockfile で実現し、
プロジェクト間の誤接続・再起動・submit を防ぐ。Unix socket path の
`sun_path` 長制約は ADR-0003 に記録し、超過時はユーザー共通領域へ
fallback せず失敗させる。既存のユーザー共通状態は自動削除・移動・
共有せず、移行は `ac project init` と明示的 adopt の非破壊契約とする。
外部 credential store・browser・package manager cache は別所有領域である。
ただし ac が verify-then-store で確定する AtCoder session credential は
`.ac/credentials/` の project-local store に所有する(ADR-0019)。

## 3. 実行形態の仮説(P0スパイクで決定)

| 仮説 | 内容 | 検証Issue |
| --- | --- | --- |
| H-A: オンデマンド型デーモン(第一候補) | 必要時起動・競技/ジョブ中維持・アイドル終了。OS起動時常駐は不要(決定文書 §2) | デーモン構成比較スパイク |
| H-B: デーモンレスCLI+SQLite | 永続状態のみ共有し実行中状態管理を持たない代替案 | 同上 |

比較観点: 操作速度、並行性、認証・提出の安全性、復旧、実装負担。
「単なる永続状態共有」と「実行中の状態管理」を区別する(決定文書 §2)。
確定後 ADR-0003 を Accepted に更新する。

IPC は同一ユーザー権限・認証を前提。Unix Domain Socket /
Windows Named Pipe、認証・権限・版交渉を定義(基本文書 §9.3)。
Phase 1 の Unix socket endpoint は所有プロジェクトの `.ac/ac.sock`
に固定し、単一インスタンス保証はプロジェクトごとの lockfile で行う
(§2.1、ADR-0003)。ブラウザ連携は Native Messaging 等の制限された
方式を検討(§13)。

## 4. データフローとライフサイクル(基本文書 §9.2, §11, §15.1)

- ネットワーク断でも取得済み問題・ソース・テストは利用可能。
- 提出の通信結果が不明な場合、無条件再送せず公式履歴と照合。
- 録画・実験中の更新は安全な区切りまで延期。
- デーモン障害でコンパイル・録画・全ジョブが連鎖停止しないよう
  子プロセス隔離と復旧契約を設ける。

## 5. 多OS境界(基本文書 §9.2, 決定文書 §2)

Windows / macOS / Linux / WSL を設計対象。単一デーモンは
「ホストを超えた単一OSプロセス」を意味しない。WSL から Windows の
録画・クリップボードを操作する場合の所有者・IPC・パス変換・
重複起動防止は P0 スパイクで定義する。初期実機検証・リリース対象は
段階化してよい。異なるCPUの時間制限付き結果を無条件に比較しない。

## 6. 技術候補(採用決定ではない。基本文書 §9.3 + 決定文書 §2-3)

| 領域 | 候補/方針 |
| --- | --- |
| 言語 | ツール本体は Rust。競技利用言語は Rust 優先、言語プロファイルで拡張 |
| 非同期 | Tokio |
| CLI/TUI | clap / ratatui / crossterm |
| HTTP/HTML | reqwest / scraper / serde |
| 保存 | SQLite + 通常ファイル + OS資格情報ストア |
| 証跡 | SHA-256、必要に応じ BLAKE3。Ed25519 は現スコープ外 |
| 録画 | OBS 等既存エンジンへの委譲(独自基盤は作らない) |
| 配布 | crates.io(`atcoder-cli` + `ac-*` 12 クレート)と GitHub Releases。初回公開体制は ADR-0011。署名付き配布物は引き続き検討事項 |
| ジャッジ環境 | 版管理された Judge Profile。取得・生成・検証は CI 集約 |
| AHC評価 | pahcer / ahc_tools 等の利用・移植・独自実装を比較 |

モジュラーモノリスを有力候補とし、crate 分割は依存関係・変更頻度・
テスト境界の証拠に基づく。初期から独立 crate 群を先行作成しない
(決定文書 §3 P1)。

## 7. 依存方向(設計制約)

```text
clients(CLI/TUI/editor/browser)
   → session(競技セッション・対象解決・ルール)
      → domain engines(algorithm | heuristic)  ※相互非依存
      → common services(network/jobs/submit/capture/data)
         → external(AtCoder, OS, child processes, SQLite, files)
```

- clients は domain を直接参照しない。session 経由で状態を得る。ただし対象解決の最上位はローカル作業単位のbindingとし、sessionは任意の付加関係である（#496 D1、ADR-0021、local-first.md §2.3）。公式接続のない単位は session を経由せず binding から解決する。
- domain engines は common services にのみ依存し、互いに依存しない。
- common services は domain 型を import しない(イベント/IDで疎結合)。
- 外部ツール(評価器・録画エンジン・コンパイラ)は子プロセスとして
  隔離し、認証情報・署名鍵を継承しない(基本文書 §13)。

## 8. 静的資源解析ラインの境界(ADR-0008、ADR-0009、ADR-0010)

状態: RA0-G(ADR-0009)で採用が確定し、プロダクトコードは
v0.1.0 リリース収束とは独立した release train `release-0-2-0`
で実装する。以下は採用済みの境界条件、設計書 v0.2.1 が提案する
責務分割、および ADR-0010 の設計修正である。

- 解析コアは OJ・CLI・TUI・DB・AIサービスに依存しない(R9)。
  Problem Spec、型付き CostExpr/Evidence、環境ID を共有契約とし、
  Maximizer・I/O generator・読み取り専用 Resource analyzer・独立
  CST Rewrite を単独利用・検証可能にする。Program IR は解析内部の
  契約であり、生成・編集へ共有を強制しない。
- 証拠付き上下界の結果契約は、保証種別・確率モデル・仮定・
  終了性・coverage を直交する独立属性として保持し、単一の
  区分値に潰さない(設計書 §2.2、ADR-0010 D-1)。経験的な
  浮動小数点マージン(f64+ε の外向き丸め)は独自の保証種別
  (経験的/未証明)として表示し、厳密・条件付きの健全な上界
  として報告しない(ADR-0010 D-2)。
- ac との統合はアダプター層に限定する。問題取得/キャッシュから
  Spec を生成し、ソース snapshot・環境・予算を解析へ渡し、結果を
  既存ジョブ/CLI/TUI/JSON 契約へ返す。TUI は同じ IPC 契約を使い、
  独自の解析器や状態正本を持たない。RA1 はこの統合をスコープに
  含み、CLI/IPC・永続化・ac-test GenSpec 接続(#157)、TUI 統合
  (#158)、実用候補 E2E ゲート(#159)を Work Unit とする
  (ADR-0010 D-5)。
- std-only I/O 骨格生成は atcoder-kit 等の外部テンプレートに
  依存せず独立に成立させる。pinned kit prefix は参照・互換性
  検証資産であり、byte 一致は回帰チェックであってプロダクト
  契約ではない。特定テンプレートへの依存で S0 を代替しない
  (ADR-0010 D-3)。
- 編集境界判定(W1/R7 系)は facts モデルを入力契約とし、
  解析 frontend の成功や Charon 依存を必須としない。facts の
  自動抽出は別経路の関心事であり、解析器の未導入・失敗時も
  判定器は成立する(ADR-0010 D-4、設計書 §10)。
- 解析用 nightly ツールチェーンと競技用 stable ジャッジ環境を分離し、
  基本 CLI の導入に解析器を必須としない。重い frontend/solver は
  既存ジョブ基盤の隔離ワーカーで実行し、別常駐デーモンや別DBを
  必須にしない。
- 既定では解答コードを実行しない。build.rs・proc macro・依存解決・
  runner など実行を伴う操作は静的処理と区別し、予算・キャンセル・
  優先度を既存ジョブ管理へ載せる。通常の test/submit を解析の停止や
  失敗に巻き込まない。
- RA0 の証拠文書は docs/spikes 等へ追加済みであり、プロダクト
  コードは v0.1.0 リリース収束とは独立した release train
  `release-0-2-0` で扱う(ADR-0008 D-2/D-3、ADR-0009 D-7)。
