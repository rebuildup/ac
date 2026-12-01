# リリース・公開 runbook

crates.io / GitHub Releases への公開手順の正本。方針決定は
ADR-0011、Issue は #174(戦略)・#175(パッケージ整備)・#176(CI)。

## 対象と系統

| 系統 | release branch | 公開対象 |
| --- | --- | --- |
| v0.1.0 | `release-0-1-0` | crates.io 公開なし(PR #4 の承認境界を維持) |
| v0.2.x | `release-0-2-0` | crates.io 公開済み。実利用で見つかった問題の保守パッチをここへ入れる |
| v0.3.x | `release-0-3-0` | TUI 実用版(ADR-0013 案 A、v0.2.x から分岐)。RA2 の AC-19 収束は後続開発系統(#230 系)へ分離し、本系統の公開ゲートは AC-18 の実操作証拠とする |

公開名: パッケージ `atcoder-cli` + ライブラリ `ac-*` 12 クレート、
CLI バイナリ名 `ac`、ライセンス MIT OR Apache-2.0(ADR-0011)。

## 開発系統と修正の還流

- `main` は release PR 経由でのみ更新する保護ブランチ。
- 実利用で見つかった問題・保守修正は、影響する最も古い維持系統の
  release branch(v0.2.x なら `release-0-2-0`)へ先に入れる。
- 保守修正が後続系統にも必要な場合は、古い系統から新しい系統へ
  順に merge して還流する(例: `release-0-2-0` → `release-0-3-0`)。
  個別修正の cherry-pick ではなく系統間 merge を正本とし、
  コンフリクトは取り込み側で解消する。
- `release-*` → `main` の統合は系統ごとの release PR で行い、
  統合にはユーザーの明示承認が必要。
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
    infisical run --env=prod --path=/publish --projectId <ac-project-id> -- \
    cargo publish -p <crate> --locked
  ```

  (`infisical init` 済みの checkout では `--projectId` は省略可。)

## 公開順序(依存 leaf → root)

`ac-services` → `ac-analysis` → `ac-session` → `ac-network`
→ `ac-spec` → `ac-max` → `ac-iogen` → `ac-daemon`
→ `ac-ipc` → `ac-algorithm` → `ac-heuristic` → `atcoder-cli`

順序の正本は `cargo metadata` の依存グラフ。CI workflow はこの
順序で publish し、各クレートについて crates.io API で同 version
の公開済みを確認してスキップする(部分失敗時の再開=未公開分のみ)。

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

## 公開後検証(完了条件)

公開成功はワークフローの成功ではなく、レジストリからの再取得で
確認する:

```sh
cargo install atcoder-cli --version 0.2.0
ac --version    # ac 0.2.0
ac doctor       # 外部ツール・daemon・データ dir・認証ストア
```

続けて Mac / WSL で公式問題取得・ケース取得・テスト・TUI・
RA1 基本操作(`ac analyze spec build` 等)を実測する。
結果は `docs/verification/` へ記録する。

## 導入経路

- `cargo install atcoder-cli`(推奨・常に最新)
- `cargo install atcoder-cli --version <ver>`(版固定)
- mise: `mise use -g cargo:atcoder-cli` 等の cargo backend 経路
  (詳細は docs/development.md)

## 既知の人間ゲート

- crates.io API トークンの初回発行(アカウント所有者の Web UI 操作)
- release PR の explicit merge authorization
- trusted publisher の crates.io 側登録(初回のみ、以後は API で
  再現可能な範囲を確認する)
