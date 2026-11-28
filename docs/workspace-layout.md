# ワークスペースレイアウト

`contest join` / `session prepare` が生成するコンテストワークスペースの
設計を定める(#23、C-04)。生成物は通常のファイルとして Git・エディタが
そのまま扱える Cargo ワークスペースであり、cargo-compete の既存
ワークスペースは adopt(取り込み)できる。

## レイアウト

```text
<workspace_root>/
├── Cargo.toml            # [workspace] members = 問題ディレクトリ
├── .gitignore            # /target
├── .ac/
│   └── workspace.json    # ac メタデータ(後述)
└── <task>/               # 問題ごとのディレクトリ(例: a/, b/, ex/)
    ├── Cargo.toml        # bin パッケージ
    ├── src/main.rs       # ピン留めテンプレート(上書きしない)
    └── testcases/        # 生成ケース用(#26 で利用)
```

- ワークスペースルート自体が Cargo ワークスペースで、各問題ディレクトリが
  `[[bin]]` パッケージになる。`cargo build --workspace` / `cargo test` が
  そのまま使える。
- 問題ディレクトリ名はタスク screen name の末尾ラベルから導出する
  (`abc351_a` → `a`、`abc351_ex` → `ex`)。`_` を持たない名前はサニタイズ
  した screen name を使い、衝突時は `-2` 以降を付ける。
- 既定のルートは `<data_dir>/workspaces/<slug>`。`--workspace PATH` で
  変更でき、既存ディレクトリが cargo-compete 互換レイアウト
  (`compete.toml` または問題パッケージ群)を持つ場合は adopt され、
  ソースは一切上書きしない。

## `.ac/workspace.json`

ac 側の正本メタデータ。`format_version` で互換性を管理し、コンテスト
slug・問題対応表・テンプレートピン(名前/版/SHA-256)を保持する。
cargo-compete の `compete.toml` はスキーマが外部管理のため生成しない。
代わりに `compete.toml` の存在を adopt 判定に使う。

## 生成規則

- 既存ファイルは上書きしない(ユーザ編集・adopt 済みソースを保護)。
  `.ac/workspace.json` のみ毎回更新される。
- 生成した `src/main.rs`・`Cargo.toml` は `file_refs` に
  `kind="template"` で登録され、テンプレートドリフトを検出できる。
- `git init` は未初期化のディレクトリに対してのみ best-effort で行う
  (git 不在・既存リポジトリ内では何もしない。コミットは作らない)。
- ルート `Cargo.toml` が既に存在する場合は上書きせず、`warnings` に
  記録する。

## 移行互換(cargo-compete)

- adopt: `compete.toml` または「`Cargo.toml` + `src/` を持つ問題
  ディレクトリ群」を検出し、`.ac/workspace.json` を書いてセッションに
  束縛する。問題ディレクトリ名は公式タスク対応が取れるまで dir 名を
  そのまま使う。
- 生成方向: ac が生成するツリーは cargo-compete と同じ「ルート Cargo
  ワークスペース + 問題別パッケージ」構造のため、`cargo` 系コマンドは
  双方向で動く。`compete.toml` 非生成・testcase YAML 形式は #26 の
  ac-test 移植時に確定する。

## 時間管理

- 公式時間窓はルール取得時のコンテスト一覧(開始時刻 + 所要時間、JST
  固定)から `ContestPeriod` として記録され、`session.timing()` /
  `session.status` が `upcoming|running|ended` と残時間を返す。
- デーモンは各リクエスト処理前に、窓を過ぎた `Active`/`Paused`
  セッションを `Finished` へ遷移させる。
