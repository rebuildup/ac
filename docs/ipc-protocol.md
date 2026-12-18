# ローカル IPC プロトコル

`ac` クライアントとオンデマンド・デーモン間のローカル IPC の
ワイヤプロトコル定義。実装は `crates/ac-ipc`(Issue #16、
ADR-0003 H-A)。セッション(#17)やジョブ実行(#20)のドメインロジックは
本書の範囲外で、`RequestHandler` シーム経由で後から載る。
メソッド名とパラメータ形状の正本は `crates/ac/src/proto.rs`、
CLI 側のコマンド対応は `docs/cli.md` を参照。

## トランスポート

- Phase 1(ADR-0006): POSIX の Unix Domain Socket のみ。
  Windows Named Pipe は Phase 2 で `EndpointStream` /
  `EndpointListener` シームの背後に追加する。
- エンドポイント位置は所有プロジェクトの `.ac` ディレクトリに固定
  する(`<project>/.ac/ac.sock` + `<project>/.ac/ac.lock`, #480)。
  プロジェクトルートは `<root>/.ac/project.json` を持つディレクトリ
  だけが正本で、ユーザー共通の XDG/home 領域は使わない。socket path
  が OS の `sun_path` 長を超える場合は fallback せず失敗する。
  ディレクトリは `0700`、ソケットファイルは `0600` で作る。

## 認証(同一ユーザー)

トークン等の共有秘密は使わない。カーネルが報告するピアの実効
UID を検証する(スパイク #10 §3):

- Linux/Android: `SO_PEERCRED`(`getsockopt PeerCredentials`)
- macOS/BSD: `LOCAL_PEERCRED`(`getsockopt LocalPeerCred`)

サーバーは受理した各接続で `peer_uid` を `ServerOptions::
expected_uid`(デーモン所有者の UID)と比較し、不一致なら
`unauthenticated` を返して切断する。クライアント側でも接続直後に
同じ確認を行い、別ユーザーのソケットへの接続を早期に拒否する。
`0700` のエンドポイントディレクトリが外周の防御であり、本検査は
接続ごとの確認である。Phase 1 の対象 OS 以外の unix では資格情報
取得が `Unsupported` を返し、認証なしで進むことはない(fail
closed)。

## フレーミング

全メッセージは 1 フレーム: **4 バイトのビッグエンディアン長 +
JSON ボディ**。長はペイロードのバイト数。上限は 16 MiB
(`MAX_FRAME_SIZE`)で、超過・切断・不正 JSON はすべて接続を閉じる
エラーとして扱う。メッセージは `serde` の internally tagged enum
(`"type"` フィールド)で表現する。

## ハンドシェイクとバージョン交渉

接続直後、クライアントは必ず `hello` を最初のフレームとして送る。
2 個目以降の `hello` は `invalid_request` で切断される。

```json
{"type":"hello","min_version":1,"max_version":1,
 "client_name":"ac","client_version":"0.1.0"}
```

サーバーはクライアントの提示範囲 `[min_version, max_version]` と
自分の対応範囲の共通部分から**最も高い**バージョンを選び、
`hello` で返す。共通部分がなければ `version_mismatch` を返して
切断する。`client_name`/`client_version`/`server_version`/
`server_pid` は診断用で、認証や分岐には使わない。

現行のプロトコルバージョンは **1**(`PROTOCOL_VERSION`)。
ワイヤ非互換の変更でのみインクリメントし、互換な追加は同一
バージョン内で行う。

## メッセージ一覧

### クライアント → デーモン (`ClientMessage`)

| type | フィールド | 説明 |
| --- | --- | --- |
| `hello` | `min_version`, `max_version`, `client_name`, `client_version` | 開始ハンドシェイク。必須・先頭のみ。 |
| `request` | `id`, `method`, `params` | 相関付き要求。`id` は接続内で一意。`params` は省略時 `null`。 |
| `subscribe` | `id` | イベント購読の開始。`id` は接続内の購読で一意。 |
| `unsubscribe` | `id` | 購読の終了。 |
| `goodbye` | — | 丁寧な切断。応答なしで接続を閉じる。 |

### デーモン → クライアント (`ServerMessage`)

| type | フィールド | 説明 |
| --- | --- | --- |
| `hello` | `protocol_version`, `server_version`, `server_pid` | ハンドシェイク応答。 |
| `response` | `id`, `result` | `request` への成功応答。 |
| `error` | `id`, `error` | 失敗応答。`id: null` は接続レベルのエラー(ハンドシェイク失敗・二重 `hello` など)で、この後切断される。 |
| `subscribed` | `id` | `subscribe` の受理確認。直後から `event` が届きうる。 |
| `unsubscribed` | `id` | `unsubscribe` の確認。 |
| `event` | `subscription`, `seq`, `topic`, `payload`, `timestamp_ms` | 購読への状態変化通知。 |

## エラー分類 (`ErrorKind`)

クライアントは `message` ではなく `kind` で分岐する。

| kind | 送信者 | 意味 |
| --- | --- | --- |
| `unauthenticated` | デーモン | ピア UID がデーモン所有者と不一致。接続は閉じる。 |
| `version_mismatch` | デーモン | 共通プロトコルバージョンなし。接続は閉じる。 |
| `not_found` | デーモン | 未知の `method` または購読 `id`。 |
| `invalid_request` | デーモン | パラメータ不正・二重 `hello`・購読 `id` 重複など。 |
| `internal` | デーモン | ハンドラの失敗。 |
| `unimplemented` | デーモン | API 面に存在するがバックエンド未実装のメソッド(CLI 骨格期のスタブ)。 |
| `unavailable` | クライアント側のみ | エンドポイントに到達できない。ワイヤには出ない。 |
| `closed` | クライアント側のみ | 接続断・ローカル切断。ワイヤには出ない。 |

## イベント購読

`subscribe` で開いた購読ごとに、デーモンは `event` を
サーバー→クライアント方向へ push する。イベント封筒:

- `subscription`: クライアントが選んだ購読 `id`
- `seq`: 購読ごとの連番(0 始まり、+1 ずつ)。欠番は低速購読者の
  切断を意味する
- `topic`: ドット区切りのトピック名(例 `session.state_changed`)。
  プロデューサは #17/#20 で実装
- `payload`: トピックごとの JSON
- `timestamp_ms`: デーモンが publish した Unix 時刻(ms)

デーモン側の送信キューは接続あたり有限で、溢れた購読は切断
される(低速コンシューマ対策。イベント自体は落とさず購読を畳む)。
クライアント側も同じ方針で、受信キュー溢れ時はイベントを捨てる。

## ライフサイクルとスポーン・オンデマンド

クライアントの `connect_or_spawn` はスパイク #14 §5.2 の流れに従う:

1. エンドポイントへ接続 + ハンドシェイクを試行
2. 失敗時、ロックファイルを読む(`holder_pid`): 生存 PID があれば
   デーモンは起動途中とみなし、二重スポーンせず接続をリトライ
3. ロックが無ければ spawn フックを 1 回だけ呼び、`spawn_timeout`
   まで接続をリトライ
4. スポーンされたデーモン自身が「プローブ → ロック → バインド」の
   単一インスタンス手順を踏むため、同時スポーンは安全

`SpawnPolicy::Never` ではスポーンせず、`doctor` のような観測系
コマンドがデーモンを起動しないようにする。認証・バージョン系の
ハンドシェイク拒否はリトライ不能として即座に返す。

## スレッドモデル(Phase 1)

同期 I/O + スレッド。サーバーは接続ごとに受理スレッドを立て、
ハンドシェイク後は読み取りスレッドと書き込みスレッドに分かれる。
クライアントは 1 本の読み取りスレッドが応答とイベントを復多重化
する。非同期ランタイムの導入はジョブエンジン(#20)の要件と
合わせて再検討する。
