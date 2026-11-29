# ADR-0011: crates.io 初回公開と継続配布体制

- Status: Accepted
- Date: 2026-11-29

## Context

Issue #174 は、crates.io 初回公開に向けたリリース系統・命名・
ライセンス・公開体制の正本化である。対象は `release-0-2-0`
(RA1 静的資源解析ラインを含む v0.2.0 系統)であり、RA1 完了
候補 `c2271b8` 以降の freeze 記録(#172)を含む。

調査で確定した外部事実:

- crates.io のクレート名 `ac` は第三者に取得済み(yanked 状態の
  `0.0.0` のみ公開)であり、本プロジェクトは使用できない。
  `atcoder-cli` は空きを確認済み(2026-11-29、crates.io API)。
- crates.io の Trusted Publishing(OIDC)は**既に公開済みの
  クレートにのみ**設定できる。初回公開には API トークンが
  必須であり、トークン自体は crates.io アカウント所有者が
  Web UI で一度だけ発行する(自動化不可の人間ゲート)。
- 本ワークスペースは 12 クレート構成であり、バイナリのみの
  公開では path 依存がレジストリ解決できないため、全クレート
  の公開が必要。

ユーザー確定事項(2026-11-29 確認):

- ライセンス: **MIT OR Apache-2.0 デュアル**
- パッケージ名: **`atcoder-cli`**(CLI バイナリ名 `ac` は維持)
- 公開範囲: **12 クレート全て**

## Decision

### D-1. リリース系統と承認境界

- v0.1.0 系統(`release-0-1-0`、release PR #4)は従来どおり
  明示承認境界を維持する。v0.2.0 公開の前提にしない。
- v0.2.0 系統(`release-0-2-0`)が crates.io 初回公開対象。
  release PR(`release-0-2-0 -> main`)の merge には従来どおり
  explicit user authorization を要求する(github-delivery
  release-class 境界)。
- RA2 以降は `release-0-2-0` から分岐する独立した開発系統
  (次の release train)として進める。公開済み v0.2.0 系への
  修正は保守リリースとして `release-0-2-x` 系または次版へ
  反映し、実利用で発見された問題を公開系統へ還流できる
  構造を維持する。

### D-2. 命名

- crates.io パッケージ名: バイナリクレートは **`atcoder-cli`**、
  ライブラリクレートは既存の `ac-*` 名を維持する。
- `crates/ac` の Cargo パッケージ名を `atcoder-cli` へ変更し、
  `[[bin]] name = "ac"` で CLI 名 `ac` を維持する。
  `cargo install atcoder-cli` で `ac` バイナリが入る。
- リポジトリ名・製品名は未確定のまま変更しない。

### D-3. ライセンスと第三者コード監査

- プロジェクトライセンスは **MIT OR Apache-2.0 デュアル**。
  `LICENSE-MIT` / `LICENSE-APACHE` をリポジトリルートに置き、
  全公開クレートの `license` フィールドへ同表記を設定する。
- 第三者コード監査結果(2026-11-29):
  - `crates/ac-iogen/templates/*.rs` と
    `crates/ac-iogen/tests/fixtures/atcoder-kit-27c79d7/`:
    `rebuildup/atcoder-kit` 固定コミット `27c79d7` 由来の
    vendored 資産。著者はリポジトリ所有者本人であり、
    atcoder-kit 側に標準ソフトウェアライセンスは未設定
    (スパイク #6 §3.2、ADR-0010 D-3)。所有者自身のコードの
    ため、プロジェクトライセンスでの再配布に権利上の障害は
    なく、pin SHA は既存コメントで provenance を保持する。
    第三者への帰属表示は不要と判断する。
  - `crates/ac/resources/dropbox-path-prefixes.json`:
    コンテスト slug → Dropbox パス接頭辞の対応表。
    cargo-compete / snowchains コミュニオン共有の慣行に基づく
    事実データ(表現物の著作物性は低い)であり、コード中の
    コメントが出典慣行を記録済み。ライセンス上の障害なし。
  - その他の同梱物(`include_str!`/`include_bytes!` で確認した
    範囲)に第三者コードはない。
- 監査範囲外の新規 vendored 資産を追加する場合は、本 ADR の
  監査を再実施してから公開物へ含める。

### D-4. パッケージ構成

- 公開対象はワークスペース全 12 クレート。全て
  `version = "0.2.0"`、`license = "MIT OR Apache-2.0"`、
  `description` / `repository` / `keywords` / `categories` /
  `readme` を整備する。
- 内部依存は `{ path = "../x", version = "0.2.0" }` 形式とし、
  crates.io 上でレジストリ解決されるようにする。dev-dependencies
  の path 参照も同様に version を付ける。
- `cargo package --list` で全クレートの同梱物を監査し、
  `.tmp/`・大容量 fixture・不要ファイルを `exclude` で除外する。

### D-5. 公開順序と部分失敗時の再開

- 公開順序は依存グラフの leaf → root:
  `ac-services` → `ac-analysis` → `ac-session` → `ac-network`
  → `ac-spec` → `ac-max` → `ac-iogen` → `ac-daemon`
  → `ac-ipc` → `ac-algorithm` → `ac-heuristic`
  → `atcoder-cli`。
  順序は `cargo metadata` の依存グラフから検証する。
- 公開ワークフローはタグ `v0.2.0` をトリガとし、各クレートの
  公開前に crates.io API で「同 version が既に公開済みか」を
  確認してスキップする。これにより部分失敗後の再実行は
  未公開分のみを publish する冪等な再開になる。
- `cargo publish --dry-run` を CI の PR チェックに追加し、
  マニフェスト劣化を merge 前に検出する。

### D-6. 認証と Trusted Publishing

- **初回公開**: crates.io API トークンによる `cargo publish`。
  トークンは crates.io アカウント所有者が一度だけ発行し、
  Infisical の `ac` プロジェクト(`/publish` path、`prod`
  環境)へ `CARGO_REGISTRY_TOKEN` として保管する。GitHub
  Secrets・リポジトリ・ログへ値を置かない。
- **初回公開後**: 各クレートの crates.io 設定へ Trusted
  Publisher(GitHub Actions、workflow 名・environment を固定)
  を登録し、以後のリリースは OIDC 経由の短期トークンで
  publish する。crates.io 側の trusted publisher 設定は
  API トークンで自動化できる範囲で workflow/runbook 化し、
  Web UI 手作業が必要な残件は runbook に明記する。
- GitHub Actions 側は `id-token: write` を持つ専用 job とし、
  untrusted PR コードへ credential を渡さない。publish は
  `main` のタグからのみ実行する。

### D-7. GitHub Releases と導入経路

- `v0.2.0` タグは release merge commit に打ち、公開ワークフロー
  が対応する GitHub Release を作成・同期する。既存 tag/Release
  が期待 SHA と異なる場合は上書きせず fail closed する。
- 主導入経路は `cargo install atcoder-cli`(crates.io)。
  `mise` 経路は `cargo:` backend 等で同等の導入を提供し、
  docs に手順を記す。署名付きバイナリ配布は本 ADR の範囲外
  (architecture.md §6 の「検討」事項を維持)。
- 公開後検証はレジストリからの再取得で行う:
  `cargo install atcoder-cli --version 0.2.0` →
  `ac --version` / `ac doctor` / RA1 基本操作の smoke を
  runbook 化する。

### D-8. 実利用からの継続改善

- 公開後の実利用(公式問題取得・ケース取得・テスト・TUI・
  RA1 操作)で発見した問題は Issue 化し、公開系統の保守
  リリースへ反映する。RA2 以降の機能開発は独立系統で進め、
  公開済み版の安定性を機能開発で損なわない。

## Consequences

- `cargo install ac` は他者の yanked クレートを指し得るため、
  ドキュメント・runbook は必ず `atcoder-cli` を使う。
- `-p ac` / `cargo run -p ac` 等の package 参照は
  `atcoder-cli` へ更新が必要(#175)。
- 初回公開のみ人間ゲート(crates.io API トークン発行)が残る。
  以後のリリースは Trusted Publishing で無人化する。
- 全クレート公開により `ac-*` 名が crates.io 上で占有される。
  意図しない名前衝突を防ぐため、`ac-` prefix のクレート名は
  今後もこのプロジェクト専用として扱う。
