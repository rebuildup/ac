# TUI v2 — 実装計画

> 改訂注記（#496、2026-12-12）：本書の責務境界とaction registryの設計は維持するが、機能別tab（Statement/Tests/Analysis/Submissionsの排他切替、tab action、last viewed tab）と毎回preview→confirm前提は [local-first.md](../local-first.md) §7/§10 へ置き換えた。TUI実装のwork unitは #504、統合受入は #505 とする。

[Spec](spec.md) / [画面契約](screen-contract.md) / [受入](acceptance.md) / [tasks](tasks.md)

## 設計判断

既存画面の配色だけ変える案では、Screen 遷移による対象の喪失、幅のバイト数依存、分散した key hint、内部 ID 列挙が残る。Ratatui を捨てて OpenCode のレンダラを採用する案では、競技ドメイン・配布・性能の再検証が膨らむ。共通 shell + 対象を保持する route + action registry + 型付き view model の構成へ移行し、現行 IPC と daemon を維持する。既存機能を欠落させず、旧構造は移行後に撤去する。

## 開始条件

release-0-5-0 は既に別 workstream を含む。公開済み v0.4.0 系統の変更を release branch 間 merge で還流し、競合を解消して現行 TUI/AC-19/性能基準を引き継ぐ。cf6be88 の freeze と #444 は変更しない。実行時点の aude-skills / design-skills 最新正式版を確認し、project-local skills・lock・必要な mirror を同期する。設計側では OpenCode の Home・session・palette・sidebar・theme を同一端末寸法で実表示観察し、設計への対応を記録する。全画面のセルモックを生成・比較し、画面契約に不整合がある場合は先に正本を修正する。製品コードを仮実装してから画面設計を決めない。

## 責務境界

- `crates/ac/src/tui/mod.rs`: 起動・端末復元、イベントループ、既存 daemon client と editor/clipboard/browser の adapter。
- `tui/model.rs`: Route、WorkspaceContext、Focus、Overlay、LoadState、JobState、選択・scroll・draft・request generation。ドメイン ID は既存型を利用。
- `tui/action.rs`: ActionId、ActionSpec（title、aliases、key、availability、confirmation、dispatch）。palette、footer、key handler は同じ定義から生成。Context と action の適格性が reducer の入力、render 側で判定を再実装しない。
- `tui/view.rs`（必要なら domain別 submodule）: IPC documents → typed ViewModel。欠損/不明、official/local verdict、保証属性を型または enum で分ける。文字列の配列を画面モデルの正本としない。
- `tui/ui/`: theme、layout、primitives、shell、home/discover/algorithm/heuristic/status の feature views。Frame と model の投影だけ、I/O や状態の成功判定を持たない。
- `tui/interaction.rs`: reducer、effect dispatch、応答の対象/generation 照合、focus/overlay lifecycle。terminal input、effect completion、resize、poll を event として扱う。既存 IPC client を再利用。
- `tui/tests/` または既存 module tests: render buffer、state/action、fixture IPC、実 PTY。再利用可能な fixture は tests/fixtures/ 下の正規配置を使う。

上記は責務と module の契約。より小さい既存 module への分割は許容するが、依存方向・責務・画面契約を変えない。新規 generic UI framework、別 daemon、別永続競技 DB、network from render は禁止。

## Action と effect の接続

| ActionId 群 | 既存契約の接続先 |
|---|---|
| contest.find / open / join、session.resume | contest.list/show/join、session.list/get |
| problem.select / copy / edit / samples / open-browser | problem.list/get/copy、既存 editor launch / sample acquisition / 公式URL。Statement全文表示は廃止しブラウザへ委ねる |
| test.run / rerun / detail | algorithm.test、既存 job/status と report |
| analysis.spec.build / reload、analysis.source.run / status / cancel | spec.build/get、source.analyze の既存 job 契約 |
| analysis.max.solve、analysis.io.preview / write | max.solve、io.generate / write の既存安全契約 |
| submit.preview / policy-evaluate / send / status | submit.preview/send/status/list、同一 byte hash。方針条件を満たす場合は再確認なし、満たさない場合は例外確認だけを行う(local-first.md §7) |
| heuristic.toolset.prepare、seed.define、experiment.define、evaluate / holdout / compare / promote / cancel | 現行 heuristic IPC と eval job、manifest |
| heuristic.submit.preview / confirm / status | heuristic.submit、既存提出契約 |
| auth.login / status、daemon.status | onboarding §7のブラウザ認証、現行資格情報・ping・再接続（importは互換） |
| ui.palette / sidebar / focus / theme / help（tab action なし） | client-local のみ |

IPC 名は現行 ac-ipc の実在する methods と parameter types を使用する。表の表現は意味的対応であり新メソッドを創作する指示ではない。全 ActionId を一つの registry で定義し、キーバインドと palette の経路は同じ action dispatch へ収束。既存の submit confirmation、公式規約、cache freshness を reducer から迂回しない。

## データ寿命

daemon が唯一の永続競技データ所有者。UI 選択、theme、sidebar visibility、last viewed section/unit は client-local presentation state。session/problem の実在・アクセス許可を resume 時に検証。request key = 対象 ID + action/route + generation。tab change は active job を暗黙 cancel しない。重複 fetch を coalesce、画面を離れた polling は既存 job recovery と整合させて抑制。idle redraw と IPC はイベントがない時に発生させない。large report の表示は visible page に制限し、全値の clone や毎frame再整形を禁止。機密情報は view-model に含めない。

## 統合

T01 設計証拠・baseline → T02 共通 shell/action/state → T03 Home/Discover → T04 Algorithm と T05 Heuristic を依存解消後並列 → T06 Status/Help/旧構造撤去 → T07 候補受入。各 ticket は [tasks](tasks.md) の対応範囲を GitHub Issue に記録し、局所契約テストで自律統合。全 OS/全画面/配布検証は統合候補 freeze 後に集約。実機画像の独立視覚レビューで欠陥を除去し、ユーザーには最終候補と実質的な設計判断だけを提示。release→main は明示承認境界を維持。

## 自動jobと認証

問題中心契約§9のjob scheduling/hash/freshnessはdaemon側の責務。CLI/TUIは同じ対象解決・jobを利用し、watcher・解析を二重実装しない。onboarding §7 のブラウザ認証は共通auth use case、project-local credential store(ADR-0019)で分離する。実サービス成立性を先に検証し、秘密をUIモデルに渡さない。
