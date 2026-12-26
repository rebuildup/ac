# release-3-2-0 実ブラウザ検証証跡

#857/#860 受入条件の実画面証拠。非認証バイナリ (`cargo build` debug,
freeze SHA `d1f89cf`) + 実 Chrome (headless=new, CDP
`Extensions.loadUnpacked`) + 実 AtCoder 公開ページで取得。
スクリーンショットは `d1f89cf` の組込みリソースで再取得済み
（ペアリング永続化・SW 再起動後の即時 `接続中` も同時に確認）。

## 環境

- workspace: `atc init` → `atc join abc350_a` → `atc test a`
  (WA 3/3 件の `.atc/results` + `.atc/activities` を生成)
- bridge: `atc` TUI 常駐プロセスが `ensure_state` で起動
  (`127.0.0.1:41000`, `bridge.json` の `state_token` で `/state` 認証)
- ペアリング: タスクページ URL フラグメント
  `#atc-state=<port>.<state_token>` を content.js が捕捉
  (login/submit が発行するのと同一形式)

## ファイル

| ファイル | 内容 |
|---|---|
| `before-taskpage.webp` | ペアリング前: チップなし (atc 記録を表示しない) |
| `before-popup.webp` | ペアリング前 popup: `未接続（ブリッジなし・未ペアリング）` |
| `after-taskpage.webp` | ペアリング後: 問題タイトル脇のインラインチップ `atc サンプル 0/3 通過` (公式 UI を覆わない) |
| `after-tasklist.webp` | 問題一覧の各タスク行マーカー (`atc-rs-list`) |
| `after-popup.webp` | popup: `接続中` + `abc350/abc350_a サンプル 0/3 atc 記録` |
| `narrow-taskpage.webp` | 幅 480px でのチップ表示 (折返し・はみ出しなし) |
| `zoom-taskpage.webp` | 150% zoom でのチップ表示 |

## 操作スクリプト

- `verify.mjs` — 拡張ロード、before/after ページ遷移、popup 検査
- `full-verify.mjs` — `atc-state-query` の project 到達性と
  run-status チップの isolated world 内確認。
  `ATC_STATE_FRAG='atc-state=<port>.<token>'` を**実行時引数**で
  渡す(固定 credential はコミットしない。bridge は loopback
  read-only の state token のみで、service token ではない)
- `retest.mjs` — タスク一覧マーカー + popup の再検証
- `state-trace.mjs` — 最終監査 item 4 + CodeRabbit 7 件対応の
  machine-judged live 証跡。`node state-trace.mjs <atc-bin>
  <cdp-port> [workdir] [--keep] [--no-tui-key]`(macOS 付属の
  `expect` で TUI に実 pty を与える。Python 等の追加 runtime は
  不要)。ブラウザは別途 `--headless=new --remote-debugging-port=
  <cdp-port> --load-extension=<export>` で起動する(headed は
  不可 — 前面操作を伴うため)。
  **実 CLI `atc test` と実 TUI `t` キー入力**が状態遷移を駆動する:
  実バイナリの TUI プロセスが bridge を所有し(`/state` は実
  projection コード経由)、実 `atc test` プロセスが CLI 由来の
  live job を生成、TUI の `t` が TUI 由来の live job を生成する。
  実 Chrome (unpacked extension, CDP) 上で以下を正負両方検証して
  **失敗時 nonzero exit**:
  - 2 project(TUI-owned bridge)同時ペアリング → 同一 problem の
    ambiguity で chip 非表示(誤帰属しない)
  - module OFF → ペア済み live ページでも chip なし、
    ON→OFF→ON で chip が復帰する(strict)
  - popup が両 project の account を列挙、明示選択で `接続中`、
    live job の `.prob.live`/`.jobs` が bridge+job 生存中に描画され
    切断後に消える
  - bridge 切断を popup が開いたまま `最終既知` へ遷移
    (4s live refresh、再オープン不要)
  - ambiguity 解消後に chip 出現、live job/サンプル/公式判定を
    分離表示、`submission_id` を判定と混同しない、
    `account <handle>` 帰属ラベルを表示
  - 実 `atc test` の完了で real result file が書かれ、
    `live:false` の活動記録は `実行中` を名乗らない
    (非 live negative)
  - bridge 切断で chip が DOM から除去される
  合成値は session handle(`fixture_user_a/b`)と `atc submit`
  judge record のみ — `atc submit` は AtCoder 接続が必要で
  offline では実行不能なため、提出判定 record は labeled
  fixture として実 result file に merge する。CLI `atc test` は
  `ensure_state` 経由で bridge election に参加するため、
  ペアリング確立**後**にのみ起動する(TUI bridge が安定した
  authority であることが前提)。
  実行後 workdir は自動削除される(`--keep` で保持)。
  実測: 28/28 PASS(2026-12-27, debug binary + Chrome for
  Testing)。live 主張を必須条件化した wait に修正(結果 chip が
  live activity より先に render されるため any-chip match では
  判定が早すぎた)。
- `install-trace.mjs` — 通常導入経路の end-to-end 証跡。
  `node install-trace.mjs <atc-bin> <chrome-binary>
  [workdir] [--keep]`。実 `atc init` → `atc extension` export →
  headless Chrome へ load unpacked → 実 `atc login` が印字する
  pairing URL を実ページで開き pairing → 実 `atc test` で
  running→result を検証する。scenario A は TUI 常駐 bridge、
  scenario B は `atc login` 自身が bridge を所有する CLI-only
  経路。`atc login` の browser auto-open は PATH shadow の
  `open` stub で無効化(既定ブラウザを触らない)。拡張更新は
  `atc extension` 再実行 + 同一 profile でのブラウザ再起動で
  検証する(`chrome.runtime.reload()` は --load-extension 拡張を
  Chrome for Testing 上で完全 unload するため代替不可)。
  `waitBridgeServing` が `bridge.json` 出現ではなく認証付き
  `/health` で bridge 起動を確認する — `atc test` の
  `ensure_state` が起動途中の隙間に election を取ると、その
  短命 process の終了で `/state` が死ぬため。
  実測: 18/18 PASS(2026-12-27, debug binary + Chrome for
  Testing headless)。

  この trace が実不具合を 2 件炙り出した:
  1. MV3 service worker cold wake で `loadStateCache()` 解決前に
     `atc-state-query` が応答し、永続化 snapshot が一時的に
     invisible になっていた(page 30s poll vs SW ~30s idle kill で
     live chip が構造的に出ない)。`atc-state-query` が cache
     readiness を await するよう修正 + 回帰 test 追加。
  2. AtCoder は anonymous visitor にも `REVEL_SESSION` を発行する
     ため、拡張機能が anonymous cookie を `/auth/import` へ配送し、
     `atc login` が自身の credential 検証で失敗終了 → bridge ごと
     死んでいた。配送前に `/settings` で session を検証する
     `sessionCookieAuthenticated` gate を追加 + 正負契約 test 3 件。

## 契約テストの red/green

- `tests/extension/state.test.mjs` + `run-status.test.mjs` の
  scoped-query/stale/ambiguity/live 分離ケースは、監査対象 SHA
  (`2a07eda` 系) の `background.js`/`run-status.js` では
  **10 件 FAIL**、修正版では全 PASS(76 JS tests)を確認済み。
  cold-worker query race と anonymous session delivery gate の
  回帰 test も修正前コードで FAIL・修正後 PASS を確認済み。

## 補足

- ブラウザは headless のため `visibilityState` が hidden になり、
  run-status のポーリングは `Target.activateTarget` で visible 化
  してから確認 (非表示タブで更新しない設計どおりの挙動)。
  非表示タブでは chip が出ないこと自体が契約の一部。
  state-trace/install-trace は headless Chrome for Testing を使用
  (`--headless=new` + `/json/activate` で visible 化)。
- `/state` のトークンスコープは curl で実測:
  `state_token` → `/state` 200、`/auth/session/begin` → 401、
  service_token なし → 401。
- 資格情報 hygiene: `full-verify.mjs` の固定 pairing 値は
  `ATC_STATE_FRAG` 実行時入力へ変更済み。旧値は repo 追跡ファイル・
  package 内容に存在せず(git 履歴内の旧 commit のみ、該当 bridge
  は既に消滅し値は無効)、fixture workspace は検証後に破棄する。
