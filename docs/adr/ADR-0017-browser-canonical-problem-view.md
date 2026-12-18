# ADR-0017: 問題文の正本はbrowser、CLIは機械向けtextを明示要求時だけ返す

- Status: Accepted
- Date: 2026-12-06

## Context

AtCoderの問題文には数式、表、画像、公式レイアウトが含まれ、CLIのplain text表現は情報を失う。競技中の問題閲覧は実際にはbrowserで行うことが多く、CLIが本文を既定表示すると、長い本文と不完全な描画がterminal操作を妨げる。

一方で、sample取得、spec構築、case生成、JSON出力、script連携にはstatement dataが必要であり、browserを開くだけでは機械処理を置き換えられない。

## Decision

`ac show` のhuman既定は、解決した公式task URLを既定browserで開き、開いたこととURLを表示する。本文のplain text表示は `--text` を明示した場合だけ行い、`--json` は従来どおりstatement dataを返してbrowserを開かない。canonical表記の `ac show --browser` は同じbrowser既定動作の明示flagとして受理し、`--text` とは併用できない(ADR-0018)。

`ac get` / `ac test` / `ac cases` / `ac analyze` などの自動準備経路は、表示方法にかかわらずstatement dataを取得・永続化する。browserで問題を読むことと、CLIがsample/spec/case生成に必要な構造化データを持つことは別の責務として維持する。

TUIのstatement画面は今回の変更対象にしない。TUIは一覧・監視・操作導線を担い、本文の完全な閲覧はbrowserへ委譲できる。必要になれば別途screen contractを更新する。

## Consequences

- 競技者は問題文を公式レイアウトのまま読める。
- scriptやTUIが本文を必要とする場合は `--text` / `--json` / IPCを使うため、機械可読性は失わない。
- `ac show` を既定で実行するとbrowser processが開く。browserを開けない環境や表示だけを確認したい場合は `--text` を使う。
