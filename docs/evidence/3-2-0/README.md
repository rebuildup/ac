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
- `state-trace.mjs` — 最終監査 item 4 の
  machine-judged live 証跡。`node state-trace.mjs <atc-bin>
  <cdp-port> [workdir]`(macOS 付属の `expect` で TUI に実 pty
  を与える。Python 等の追加 runtime は不要)。実バイナリの
  TUI プロセスが bridge を
  所有し(`/state` は実 projection コード経由)、実 Chrome
  (unpacked extension, CDP) 上で以下を正負両方検証して
  **失敗時 nonzero exit**:
  - 2 project(TUI-owned bridge)同時ペアリング → 同一 problem の
    ambiguity で chip 非表示(誤帰属しない)
  - module OFF → ペア済み live ページでも chip なし
  - popup が両 project の account を列挙、明示選択で `接続中`
  - bridge 切断を popup が開いたまま `最終既知` へ遷移
    (4s live refresh、再オープン不要)
  - ambiguity 解消後に chip 出現、live job/サンプル/公式判定を
    分離表示、`submission_id` を判定と混同しない
  - `active:false` の活動記録は `実行中` を名乗らない
    (非 live negative)
  - bridge 切断で chip が DOM から除去される
  fixture 入力(`.atc/activities`/`results`/`session.json`)は
  `fixture_user_a/b` 等の**合成値で実 credential ではない**。
  実行後 workdir は自動削除される(`--keep` で保持)。
  実測: 16/16 PASS(2026-12-26, debug binary + Chrome for
  Testing headed)。

## 契約テストの red/green

- `tests/extension/state.test.mjs` + `run-status.test.mjs` の
  scoped-query/stale/ambiguity/live 分離ケースは、監査対象 SHA
  (`2a07eda` 系) の `background.js`/`run-status.js` では
  **10 件 FAIL**、修正版では全 PASS(68 JS tests)を確認済み。

## 補足

- ブラウザは headless のため `visibilityState` が hidden になり、
  run-status のポーリングは `Target.activateTarget` で visible 化
  してから確認 (非表示タブで更新しない設計どおりの挙動)。
  非表示タブでは chip が出ないこと自体が契約の一部。
  state-trace は headed Chrome for Testing を使用。
- `/state` のトークンスコープは curl で実測:
  `state_token` → `/state` 200、`/auth/session/begin` → 401、
  service_token なし → 401。
- 資格情報 hygiene: `full-verify.mjs` の固定 pairing 値は
  `ATC_STATE_FRAG` 実行時入力へ変更済み。旧値は repo 追跡ファイル・
  package 内容に存在せず(git 履歴内の旧 commit のみ、該当 bridge
  は既に消滅し値は無効)、fixture workspace は検証後に破棄する。
