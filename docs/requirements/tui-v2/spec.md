# TUI v2 — 競技ワークスペース仕様

対象: release-0-5-0 の独立 TUI workstream（#448）。機能・安全性の上位契約は [製品要求](../product.md)、[ユースケース](../use-cases.md)、[品質受入](../quality-acceptance.md)、ADR-0012/0013。TUI v2 の表示・操作は本書、[画面契約](screen-contract.md)、[Surface 詳細契約](surface-contract.md) が正本。実装順と境界は [plan](plan.md)、受入は [acceptance](acceptance.md)。既存 RA3 の採否は変更しない。

## 1. 目的と非対象

競技中、対象問題・解答の状態・次に行う操作を画面遷移や内部 ID の解読なしで把握できること。CLI のコマンドを順に列挙するメニューを、対象を保持した一つの作業空間へ置き換える。Algorithm と Heuristic は独立した同格のモードであり、後者を前者の実験メニューにしない。

OpenCode の [TUI](https://opencode.ai/docs/cli/tui/)、[keybinds](https://opencode.ai/docs/cli/keybinds/)、[settings](https://opencode.ai/docs/cli/config) を参照する。採用する構造は、文脈を保つメイン領域・幅に応じたサイドバー、検索可能な全操作、状態に応じたキー表示、静かな背景面と局所的な強調。チャット、AI 補完、プロンプト入力、OpenCode のロゴやブランドの複製は非対象。Ratatui を維持し、別の端末レンダラや GUI を導入しない。

## 2. 利用者ストーリーと機能要求

| ID | ストーリー | 必須受入（Given / When / Then） |
|---|---|---|
| TV2-01 | 初回利用 | セッションが0件、匿名でも Home が検索/URL入力を一次操作として示す。公開問題の練習参加→workspace選択/生成→問題一覧まで TUI 内で完了。ログインを練習の前提にしない。 |
| TV2-02 | 続きから再開 | 保存済みセッションがあると Home に最終操作順で競技名、種別、進捗、作業ディレクトリの短名を表示。Enter で同じセッションの workspace に入り、確定済み問題があれば復元。内部 ID を入力させない。 |
| TV2-03 | Algorithm競技 | 問題選択後、対象・解析・テスト・提出を一つの縦方向観測面として同一対象のまま示す。機能別タブで排他切替しない。問題本文はブラウザで読み、TUIは制限・制約・IO・サンプル参照等の数値・構造情報だけを載せる（#496 D2、[local-first.md](../local-first.md) §10）。 |
| TV2-04 | 解答を編集・テスト | 利用者は任意の既存エディタで解答を保存する。ac editや画面復帰を必要としない。Test は結果/失敗原因を表示し、ケース選択で入力、期待出力、実出力、stderr、時間/メモリの詳細。再実行時に前結果を消さず更新中と示す。 |
| TV2-05 | 資源解析 | Spec/Source/Max/IO を Analysis 内で切替。main scope の資源量別結論を先頭、保証種別・仮定・領域・由来・終了性・coverage を詳細として閲覧。Unknown と未検証を成功色にしない。自動解析結果を表示し、再解析・取消・式編集・生成プレビューは詳細操作として保持。 |
| TV2-06 | 安全な提出 | Submit は preview による bytes 固定と対象/言語/送信ハッシュ照合を維持する。事前に明示された提出方針の条件を現在のbytesが満たす場合は再確認なしに送信し、満たさない場合は不足条件だけを示して例外として確認する。保存だけで送信しない。タイムアウト/不明時は既存履歴照合を優先し自動再送禁止（#496 D3、[local-first.md](../local-first.md) §7）。 |
| TV2-07 | AHC競技 | Home から AHC へ直接入り、独立 workspace で toolset、seed、experiment、eval、holdout、compare、promote、submit を完結。候補と評価対象 seed set、方向（max/min）、比較基準を明示。 |
| TV2-08 | 操作発見 | Ctrl+P で現在可能な全 action を名称/別名/キーから検索。Enter は選択 action の発火のみ。危険操作は確認画面へ。通常画面の footer は主要3〜5操作と palette だけ。 |
| TV2-09 | 障害・復帰 | daemon停止、通信切断、認証切れ、空データ、エラー、長時間処理を区別。現在の対象を失わず、再試行/認証/診断を選択。待機中も戻る/他問題閲覧が可能。 |
| TV2-10 | 表示適応 | 120×36 / 100×30 / 80×24 / 60×20 の文字セルで全必須経路。日本語、結合文字、全角、長い名前、長い数式を境界内で表示し、完全な値へアクセスできる。 |
| TV2-11 | 競技の安全 | 既存の規約・提出・資格情報・CLI/JSONの契約を保持。TUI は daemon/IPC の投影であり別の競技データ正本を持たない。 |
| TV2-12 | 軽量性 | quality-acceptance §2 を維持。TUI初回表示とは実データが揃い操作可能なフレーム。描画や palette 検索が IPC/ネットワーク/解析を起動しない。 |

## 3. 情報モデルと画面構造

- Home: 最近の競技（Algorithm/AHC を同じ階層で区別）、Find contest / Open URL / Status。開始に必要な操作を表示する。daemon/認証の詳細は Status、異常だけ Home に表示。
- Discover: contest 検索/URL、選択した競技の概要、参加/練習/virtual と workspace の設定フォーム。開催中・過去の公式データを混同しない。
- Algorithm workspace: 左側 Problems は任意（必須ではない）、主領域は対象・解析・テスト・提出の縦方向観測面、上部に対象・source pathと鮮度、下部に操作。問題本文は表示しない。提出は明示方針に従う。ケース生成・静的解析・保存時テストは問題中心契約§9と [local-first.md](../local-first.md) §6 の自動jobに従う。
- Heuristic workspace: 左側 toolsets/experiments、主領域 Overview / Seeds / Evaluation / Compare / Submissions。選択中の候補・実験・seed set を保つ。候補スコアと公式提出結果は別表示。
- Overlay: command palette、選択、確認、フォーム、認証、詳細。重なる modal は1枚。長い wizard は同一 overlay の step、戻るで draft 保持。背景コンテキストは破棄しない。
- Status/Help: daemon・認証・環境・利用可能な操作とキー。通常作業画面に raw JSON、内部ID、絶対パス、長い診断を常時列挙しない。詳細表示・コピーから取得できる。

## 4. データ・安全性

競技状態、テスト結果、解析結果、提出履歴、AHC実験は daemon の現行 IPC response が正本。AC は公式の終端判定がある時だけ表示し、local test pass と区別する。件数・メモリ・スコアが欠損なら — / unknown、0 としない。規約が不明なら安全側で既存制限を適用する。秘密は通常画面に表示せずログ/fixture/screenshot/clipboard に出さない。公式登録・送信・上書きは既存確認境界を弱めない。

## 5. 移行と対象外

[画面契約](screen-contract.md) の全 Screen 移行表を実装の機能台帳とする。新旧の UI を恒久併存させない。対象選択・action・focus のモデルを共通化するが、CLI や daemon の既存機能を再実装しない。未実装の RA3、AI解答、ランキング予測、録画機能を v2 の仮 UI として捏造しない。必要な新規 IPC は既存契約に対する最小追加とし、Spec/ADR で差分を確定してから実装。

## 6. 設計完了の条件

本書のセル契約・状態遷移・acceptance を実装判断の基準とし、実装担当者に画面構成や操作体系の再発明を委ねない。参照実画面の観察と全 surface のセルモックを証拠化し、仕様との一致をレビューしてから production 実装へ進む。画面モックは設計検証用であり仮製品ではない。仕様変更は理由と影響、更新した正本・テストを同じ PR に含める。

## 7. 利用開始の必須契約

[初回利用・導入・Windows対応契約](onboarding.md) を TV2-01/08/09/12 の具体化および利用環境拡張として適用する。#464/#465。初回起動・help・Windowsの実利用を視覚品質から独立した必須受入とする。

## 8. 問題中心の競技操作

[問題中心の操作契約](problem-first.md) を CLI/TUI の共通規範として適用する。単独問題、問題単位の対象解決、自動ケース準備、短い test/submit を必須とする。TV2-01〜07 の既存要求を削らず、初回導線に単独問題取得を追加する。#466。
