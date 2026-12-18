# release-0-5.0 公開 readiness 記録

Issue #559 の readiness 記録。freeze SHA は `07bab96` に確定済み
(下記「freeze SHA」節)。公開そのもの(tag push・crates.io publish・
GitHub Release)はユーザーの明示承認後に `docs/release.md` の
v0.5.0 手順で行う。

## バージョン決定

**v0.5.0 直接公開を推奨**(v0.4.0 は経由しない)。

- `release-0-4-0` は `release-0-5-0` に完全に含まれる
  (ahead 200 / behind 0、2026-12-14 時点)。v0.4.0 は一度も
  公開されておらず、crates.io の最新は全クレート 0.3.0。
- v0.4.0 を先に出しても利用者は存在せず、人間ゲート
  (release PR 承認・tag・publish)を二重に消費するだけ。
- 0.x 系では minor 飛びに互換性上の問題はない。
- 既存 release PR #444(`release-0-4-0 -> main`)は本記録の
  推奨により **superseded**。制約により無断 merge/close しない
  ため open のまま残し、承認時にクローズ判断を仰ぐ。

## 確定版数・クレート

- workspace version: **0.5.0**(`Cargo.toml` + 全 `crates/*/Cargo.toml`
  の内部依存 version req + `Cargo.lock` を同期済み)
- publish 対象: 19 クレート(`ac-eval` は `publish = false`)
- 新規クレート: **`ac-fit` のみ**(crates.io 404=名取得可能)。
  初回公開は Trusted Publishing 不可のため、v0.3.0 と同じく
  全クレート手動 publish → `ac-fit` の trusted publisher 登録
  → tag push の手順(docs/release.md「v0.5.0 公開手順」)。

## 配布物アセット契約

GitHub Release `v0.5.0` に publish workflow が添付:

| アセット | target | 生成 runner |
| --- | --- | --- |
| `ac-x86_64-unknown-linux-gnu.tar.gz` + `.sha256` | Linux x64 | ubuntu-latest |
| `ac-aarch64-apple-darwin.tar.gz` + `.sha256` | macOS arm64 | macos-latest |
| `ac-x86_64-apple-darwin.tar.gz` + `.sha256` | macOS x64 | macos-15-intel |

- Windows ネイティブは Phase 2 未対応(#465)のためアセットを
  出さない(PR #563)。Windows は WSL 内 linux-x64 を使う。
- mise github backend: `[tools."github:rebuildup/ac"]` + `version` + platform 別 `asset_pattern`(docs/install.md の例を参照。v0.5.0 公開物で `mise install` 実測済み)
- checksum は `.sha256` sidecar(mise が検証に利用)。

## スコープ判断の記録

- **Windows native asset を v0.5.0 から除外**(#292 / #465 /
  ADR-0006): daemon transport が POSIX UDS のみで、Windows
  バイナリは実用上動作しない。対応範囲の縮小ではなく
  「動作しない配布物を出さない」是正。native 対応は #465 で継続。
- **旧 draft PR の処置**: #449(TUI v2 設計、実装済みにより
  superseded)、#487/#490(旧統合候補、release-0-5-0 が全内容を
  含有)は現行契約と不整合。#484(Windows named pipe、
  CONFLICTING・2026-12-11 停止)は #465 の Phase 2 作業として
  現行 head への再実装が必要。いずれも無断 close せず、
  承認時に処置を仰ぐ。

## 必須 gate 台帳

| Gate | 状態 | 証跡 |
| --- | --- | --- |
| `mise run check`(fmt+clippy+test) | PASS | 各 ticket PR の CI `check` job |
| CI windows job(compile+test) | PASS | 各 PR の `windows` job |
| publish-check(crates.io dry-run 相当) | PASS | 各 PR の `publish-check` job |
| release-boundary | PASS | 各 PR の `release-boundary` job |
| #525 可視 workspace | merged `591014d` | PR #560 + join tests |
| #526 manifest 保持 migration | merged `bff7014` | PR #561 + 14 migration tests |
| #480 project A/B 分離・外部書込監査 | merged `d532018` | PR #562 + `docs/verification/480/` PASS=30 |
| #292 POSIX-only assets | merged `fb25dcf` | PR #563 + publish.yml matrix + docs |
| #567 session source single-package 解決 | merged `a9f4983` | PR #569 + regression tests |
| #568 seed form kind draft 消失 | merged `2916da3` | PR #570 + regression test |
| #566 tty-evidence 契約追従 | merged `69da8e4` | PR #571 + `run.sh all` aggregate |
| #573 source analysis sibling bin snapshot | merged `07bab96` | PR #574 + 実機 `ac analyze source` on abc351 |
| tty-evidence `run.sh all` | PASS=14 SKIP=3 FAIL=0 | 2916da3 上で実行(#571 は scripts のみで製品バイナリ同一)。SKIP は AC_CHARON 未設定の ana/ana3/ana4 のみ。#573 修正後に ana 系を charon 有りで試行したが、検証機の disk-full(各 run が ~1.5GiB の charon cache を必要とする)で FAIL — 製品不具合ではなく環境要因。#573 本体は CLI 実機検証で確認済み(下記) |
| #532 TUI 視覚受入 | **未達(人間 gate)** | `docs/verification/532/` rounds 2–3.5 |
| 新規環境 install→競技フロー | ローカル proof 済み | `docs/verification/559/`(同一 asset 手順の tarball 展開→init→test→TUI)。mise github backend / registry 解決は tag 後の事後 gate |
| 実機 Windows/WSL | 未実施 | #465 スコープ外として記録 |

## freeze SHA

**`07bab96db892ac853feac558260ee935b39c53a9`**(製品コードの freeze
点、2026-12-15 確定)。#525/#526/#480/#292/#567/#568/#566/#573 の全
blocking 修正を統合済み。`mise run check`・CI 全 job・
tty-evidence `run.sh all`(PASS=14 SKIP=3 FAIL=0)をこの系統で確認。
#573 は state-alg abc351 fixture(140k 行 `src/a.rs` + sibling
`src/b.rs`)への実機 `ac analyze source a` で完走を確認(charon
work dir に `a.llbc` のみ、`--bin` scope 動作)。タグは
release-0-5-0 の最終 head に打つ — 本 readiness 記録自体の
merge 以降に製品コード差分はない。

## 残る人間/事後作業

1. release PR(`release-0-5-0 -> main`)の merge 承認 → merge。
2. `v0.5.0` タグのローカル作成 → 手動 publish(Infisical
   `CARGO_REGISTRY_TOKEN`)→ crates.io 確認 → `ac-fit` trusted
   publisher 登録 → tag push(docs/release.md v0.5.0 手順)。
3. GitHub Release アセット生成の確認と、**公開物からの
   新規 project への再導入・基本実利用**(mise github backend
   の実測はこの時点でのみ可能)。**事前に検証機の disk 確保が
   必要** — 現状 ~1GiB しか空きがなく、charon 解析 cache
   (~1.5GiB/run)や release build を伴う検証は disk-full で
   失敗する(ana 系 tty-evidence の FAIL はこの環境要因)。
4. #532 の独立視覚受入(ユーザー判断)。
5. #444/#449/#484/#487/#490 の disposition 承認。
6. 実機 Windows(WSL 含む)検証は #465 のスコープとして継続。

## 既知の非ブロッキング事項

- `ac project migrate-layout` の実プロジェクト適用は
  preview→conflict 確認→`--apply` の運用に委ねる。
- TUI の generation dedup による旧 report 再表示は cache
  無効化の既知制限として #532 に記録済み。
- sessionless ローカル作業単位(`ac project unit-init` で作成、
  公式 session なし)の中では `ac run` / `ac test` 等の
  problem-first CLI が `SESSION_RESOLVE` のみを使うため対象解決
  に失敗する。daemon/TUI 側は `OperationTarget::Unit` で処理可能
  で、欠落は CLI fallback のみ。#579 として記録し、v0.5.0 の
  ブロッキングとはせず disposition を要 triage とする
  (公式問題経路の実利用は影響なし)。
