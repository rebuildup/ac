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
  run-status チップの isolated world 内確認
- `retest.mjs` — タスク一覧マーカー + popup の再検証

## 補足

- ブラウザは headless のため `visibilityState` が hidden になり、
  run-status のポーリングは `Target.activateTarget` で visible 化
  してから確認 (非表示タブで更新しない設計どおりの挙動)。
  非表示タブでは chip が出ないこと自体が契約の一部。
- `/state` のトークンスコープは curl で実測:
  `state_token` → `/state` 200、`/auth/session/begin` → 401、
  service_token なし → 401。
