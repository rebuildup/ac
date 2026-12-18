# リリース・公開 runbook

crates.io / GitHub Releases への公開手順の正本。方針決定は
ADR-0011、Issue は #174(戦略)・#175(パッケージ整備)・#176(CI)。

## 対象と系統

| 系統 | release branch | 公開対象 |
| --- | --- | --- |
| v0.1.0 | `release-0-1-0` | crates.io 公開なし(PR #4 の承認境界を維持) |
| v0.2.x | `release-0-2-0` | crates.io 公開済み。実利用で見つかった問題の保守パッチをここへ入れる |
| v0.3.x | `release-0-3-0` | TUI 実用版(ADR-0013 案 A、v0.2.x から分岐)。RA2 の AC-19 収束は後続開発系統(#230 系)へ分離し、本系統の公開ゲートは AC-18 の実操作証拠とする。v0.3.0 公開済み。実利用で見つかった問題の保守パッチは本系統へ入れる |
| v0.4.x | `release-0-4-0` | RA2 収束線(ADR-0013 案 A の後続開発系統、#230/#287)。`main` から分岐。AC-19 の未達要求をここで収束させる。公開ゲート・版番号は収束時に確定する |

公開名: パッケージ `atcoder-cli` + ライブラリ `ac-*` 18 クレート、
CLI バイナリ名 `ac`、ライセンス MIT OR Apache-2.0(ADR-0011)。

## 開発系統と修正の還流

- `main` は release PR 経由でのみ更新する保護ブランチ。
- 実利用で見つかった問題・保守修正は、影響する最も古い維持系統の
  release branch(v0.2.x なら `release-0-2-0`)へ先に入れる。
- 保守修正が後続系統にも必要な場合は、古い系統から新しい系統へ
  順に merge して還流する(例: `release-0-2-0` → `release-0-3-0`、
  `release-0-3-0` → `release-0-4-0`)。
  個別修正の cherry-pick ではなく系統間 merge を正本とし、
  コンフリクトは取り込み側で解消する。
- `release-0-4-0` は RA2 収束線であり、v0.3.x の保守修正を
  `release-0-3-0` 経由で還流する。逆方向(RA2 系の変更を
  v0.3.x へ戻す)は行わない。
- `release-*` → `main` の統合は系統ごとの release PR で行い、
  統合にはユーザーの明示承認が必要。`main` を base とする PR の
  head は `release-*` に限る — ticket ブランチの PR は必ず
  担当する `release-*` を base に指定する(`gh pr create` は
  `--base` 省略時に default branch=`main` を選ぶため明示必須)。
  この境界は CI の `release-boundary` job が契約テストとして
  検査する(issue #389)。
- `release-*` → `main` の release PR を merge する前に、`main`
  上に `Revert "Merge pull request"` で始まるコミットが無いか
  `git log origin/main --grep='^Revert "Merge pull request'` で
  確認する。過去に release 内容を誤 merge → revert した履歴が
  ある場合(revert-of-merge)、git は当該内容を「merge 済み」と
  みなして復元しないため、release 側の内容が `main` へ欠落する。
  該当する revert を先に revert-the-revert するか、merge の
  conflict 解消で release 側内容を採用し、merge 後に
  `git diff origin/<release> origin/main` で欠落が無いことを
  確認する。v0.5.0 系統では dry-run merge で #384(`e1b6a8b`)の
  復元を検証済み(issue #392、2026-12-15): merge 結果 tree が
  `release-0-5-0` と完全一致し conflict も発生しない。
- crates.io の公開済みバージョンは再公開しない。タグは公開時の
  merge commit を指し続け、後から動かさない。

## 前提クレデンシャル

- crates.io API トークン: crates.io アカウント所有者が Web UI で
  一度だけ発行し、Infisical の `ac` プロジェクト `/publish` path・
  `prod` 環境へ `CARGO_REGISTRY_TOKEN` として保管する。
  値をリポジトリ・Issue・PR・ログへ書かない。
- ローカル実行は `infisical run` 経由で注入する:

  ```sh
  INFISICAL_API_URL=https://secrets.rebuildup.dev/api \
    infisical run --env=prod --path=/publish --projectId db429ea5-dfaf-41c4-9477-0330022ffbe0 -- \
    cargo publish -p <crate> --locked
  ```

  (`infisical init` 済みの checkout では `--projectId` は省略可。)

## 公開順序(依存 leaf → root)

正本は `./scripts/release/publish.sh order`(`cargo metadata` の
依存グラフから算出)。v0.3.0 時点の順序:

`ac-services` → `ac-analysis` → `ac-frontend` → `ac-spec` →
`ac-llbc` → `ac-heuristic` → `ac-iogen` → `ac-session` →
`ac-max` → `ac-network` → `ac-algorithm` → `ac-llbc-lowering` →
`ac-daemon` → `ac-llbc-extract` → `ac-resource` → `ac-binding` →
`ac-ipc` → `atcoder-cli`

CI workflow はこの順序で publish し、各クレートについて
crates.io API で同 version の公開済みを確認してスキップする
(部分失敗時の再開=未公開分のみ)。公開状態の判定は HTTP 200
(公開済み)/404(未公開)のみを根拠とし、403/429/5xx/通信障害は
未公開とみなさず中断する(`publish.sh` が exit 2 で停止する)。

## 初回公開(手動・人間ゲートあり)

1. `release-0-2-0 -> main` の release PR についてユーザーの
   明示承認を得て merge する。
2. merge commit に `v0.2.0` タグを打つ。
3. 上記順序で `cargo publish` を実行する(初回は API トークン)。
4. 全 12 クレートの公開を crates.io API で確認する。
5. 各クレートの Settings → Trusted Publishing に GitHub Actions
   (owner `rebuildup` / repo `ac` / workflow ファイル名 /
   environment)を登録する。可能な範囲で API/CLI から自動化し、
   Web UI 手作業が必要な残件はここへ記録する。
6. GitHub Release `v0.2.0` を作成し、リリースノートを添える。

## 2 回目以降のリリース

- タグ push で publish workflow が OIDC(Trusted Publishing)により
  依存順に publish する。`CARGO_REGISTRY_TOKEN` を GitHub
  Secrets に置かない。
- 失敗時は同じタグで workflow を再実行する。公開済みクレートは
  version 重複で失敗するため、workflow は事前に crates.io API で
  公開済み判定してスキップする。

## v0.3.0 公開手順(新規クレートを含むリリース)

v0.3.0 はワークスペースに新規クレートを 6 件追加する
(`ac-frontend` / `ac-llbc` / `ac-llbc-lowering` /
`ac-llbc-extract` / `ac-resource` / `ac-binding`)。crates.io は
**クレートの初回公開に Trusted Publishing を使えない**
(クレートが存在しないと trusted publisher を登録できない)ため、
これらは API トークンによる手動 bootstrap が必要になる。

さらに、新規クレートの一部は未公開の 0.3.0 版内部クレートへ
依存する(例: `ac-resource` → `ac-analysis`/`ac-frontend`/
`ac-llbc-lowering`)。`cargo publish` は依存を crates.io index
から解決するため、**依存先が先に 0.3.0 で公開されている必要が
ある**。結果として v0.3.0 では全 18 クレートを依存順に公開する
必要があり、既存 12 クレートも 0.3.0 として未公開である。

手順(全てユーザーの明示承認後):

1. `release-0-3-0 -> main` の release PR を merge する。
2. merge commit に `v0.3.0` タグを**ローカルで**作成するが、
   **まだ push しない**(push すると publish workflow が起動し、
   trusted publisher 未登録の新規クレートで失敗する)。
3. Infisical の `CARGO_REGISTRY_TOKEN` を注入して依存順に
   手動 publish する。`publish.sh publish` は公開済みを
   スキップするため、途中失敗時は同じコマンドの再実行で
   未公開分から再開できる:

   ```sh
   INFISICAL_API_URL=https://secrets.rebuildup.dev/api \
     infisical run --env=prod --path=/publish --projectId db429ea5-dfaf-41c4-9477-0330022ffbe0 -- \
     ./scripts/release/publish.sh publish
   ```

   `infisical run` が `CARGO_REGISTRY_TOKEN` を子プロセスの環境へ
   注入し、`cargo publish` がそれを読む。トークン値を
   コマンドライン・ログ・Issue に書かない。
4. 全 18 クレートの 0.3.0 公開を crates.io API で確認する
   (`./scripts/release/publish.sh plan` が空になること)。
5. 新規 6 クレートそれぞれの Settings → Trusted Publishing に
   GitHub Actions (owner `rebuildup` / repo `ac` / workflow
   `publish.yml` / environment `release`)を登録する。既存 12
   クレートは v0.2.0 で登録済みのはずだが、publish workflow が
   OIDC で通ることを tag push 後の初回実行で確認する。
6. `v0.3.0` タグを push する。publish workflow の `plan` は空に
   なり、GitHub Release の作成だけが行われる。
7. リリースノートは `docs/release-notes/0.3.0.md`(存在する場合)
   の内容を GitHub Release 本文へ転記する。

新規クレート名(2026-12-01 時点で crates.io 未登録=取得可能):
`ac-frontend`, `ac-llbc`, `ac-llbc-lowering`, `ac-llbc-extract`,
`ac-resource`, `ac-binding`。初回公開で `rebuildup` アカウントが
所有者となる。

## 公開後検証(完了条件)

公開成功はワークフローの成功ではなく、レジストリからの再取得で
確認する:

```sh
cargo install atcoder-cli --version 0.3.0
ac --version    # ac 0.3.0
ac doctor       # 外部ツール・daemon・データ dir・認証ストア
```

続けて Mac / WSL で公式問題取得・ケース取得・テスト・TUI・
RA1 基本操作(`ac analyze spec build` 等)を実測する。
結果は `docs/verification/` へ記録する。

## v0.5.0 公開手順(新規クレート ac-fit を含むリリース)

v0.5.0 はワークスペースに新規クレート `ac-fit` を 1 件追加する
(version 0.5.0、crates.io 未登録=取得可能)。v0.3.0 と同じ構造の
問題がある: `ac-fit` は初回公開のため Trusted Publishing を
使えず、かつその依存先(`ac-analysis`/`ac-frontend`/`ac-llbc` 系)
が 0.5.0 として未公開の間は `cargo publish` が依存解決に失敗する。
既存 18 クレートも 0.5.0 は未公開なので、**全 19 クレートを
依存順に手動 publish する**のが確実な経路である。

依存順(`./scripts/release/publish.sh order` の出力):

`ac-services` → `ac-analysis` → `ac-frontend` → `ac-spec` →
`ac-llbc` → `ac-fit` → `ac-heuristic` → `ac-iogen` →
`ac-session` → `ac-max` → `ac-network` → `ac-algorithm` →
`ac-llbc-lowering` → `ac-daemon` → `ac-llbc-extract` →
`ac-resource` → `ac-binding` → `ac-ipc` → `atcoder-cli`

手順(全てユーザーの明示承認後):

1. `release-0-5-0 -> main` の release PR を merge する。
2. merge commit に `v0.5.0` タグを**ローカルで**作成するが、
   **まだ push しない**。
3. Infisical の `CARGO_REGISTRY_TOKEN` を注入して依存順に
   手動 publish する(v0.3.0 と同じコマンド、公開済みは
   スキップされるため再開可能):

   ```sh
   INFISICAL_API_URL=https://secrets.rebuildup.dev/api \
     infisical run --env=prod --path=/publish --projectId db429ea5-dfaf-41c4-9477-0330022ffbe0 -- \
     ./scripts/release/publish.sh publish
   ```

4. 全 19 クレートの 0.5.0 公開を crates.io API で確認する
   (`./scripts/release/publish.sh plan` が空になること)。
5. `ac-fit` の Settings → Trusted Publishing に GitHub Actions
   (owner `rebuildup` / repo `ac` / workflow `publish.yml` /
   environment `release`)を登録する。既存 18 クレートは
   v0.3.0 で登録済み。
6. `v0.5.0` タグを push する。publish workflow の `plan` は空に
   なり、GitHub Release の作成と POSIX 3 target
   (`x86_64-unknown-linux-gnu` / `aarch64-apple-darwin` /
   `x86_64-apple-darwin`)のバイナリアセット + `.sha256`
   sidecar が添付される。

## 導入経路

- `cargo install atcoder-cli`(推奨・常に最新)
- `cargo install atcoder-cli --version <ver>`(版固定)
- mise: `mise use -g cargo:atcoder-cli` 等の cargo backend 経路
  (詳細は docs/development.md)
- ビルド済みバイナリ(#292): tag リリースの GitHub Release に
  `ac-<target>.tar.gz`(POSIX)/ `ac-<target>.zip`(Windows)と
  `.sha256` sidecar を同梱する。対象:
  `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`,
  `x86_64-apple-darwin`, `x86_64-pc-windows-msvc`。
  Windows ネイティブは named pipe transport(#465)実装済みで
  x64 アセットを出すが、実機未検証のため docs/platforms.md
  上は正式サポート対象外。windows-arm64 は CI 検証済み
  toolchain がないため対象外。検証済み環境が必要な場合は
  WSL 内に linux-x64 版を入れる(docs/platforms.md)。
  mise の github backend 例(platform ごとの `asset_pattern`
  は `platforms` で切り替える):

  ```toml
  [tools."github:rebuildup/ac"]
  version = "0.5.0"

  [tools."github:rebuildup/ac".platforms]
  macos-arm64 = { asset_pattern = "ac-aarch64-apple-darwin.tar.gz" }
  macos-x64 = { asset_pattern = "ac-x86_64-apple-darwin.tar.gz" }
  linux-x64 = { asset_pattern = "ac-x86_64-unknown-linux-gnu.tar.gz" }
  windows-x64 = { asset_pattern = "ac-x86_64-pc-windows-msvc.zip" }
  ```

## 既知の人間ゲート

- crates.io API トークンの初回発行(アカウント所有者の Web UI 操作)
- release PR の explicit merge authorization
- trusted publisher の crates.io 側登録(初回のみ、以後は API で
  再現可能な範囲を確認する)
