# ADR-0006: 初期対象 OS の段階化

- Status: Proposed(WSL/Windows 実機検証待ち。`docs/spikes/platform/14-multi-os-boundary.md` 参照)
- Date: 2026-11-29

## Context

architecture.md §5 は Windows / macOS / Linux / WSL を設計対象と
しつつ、初期実機検証・リリース対象の段階化を許容している。
Issue #14 のスパイクで OS 別差異と WSL 境界の設計を整理した
結果、全 OS を初期リリースに含めると Windows 固有機能
(Credential Manager・Named Pipe・Job Object・録画権限)と
WSL↔Windows 境界の実機検証が未了のまま出荷することになる。

## Decision

- **Phase 1(初期リリース)**: macOS(arm64/x86_64)と
  Linux(x86_64/aarch64)。WSL は Linux 環境としてサポートし、
  Windows 側の録画・クリップボード連携はベストエフォートとする。
- **Phase 2**: Windows ネイティブ対応。Named Pipe または
  AF_UNIX、Job Object、Credential Manager を実機検証してから
  対象に加える。
- **Phase 3**: WSL の正式対応。WSL 側デーモン + Windows 側
  ヘルパ(録画・クリップボード委譲)の構成を実機検証して確定する。

## Rationale

- 対象ユーザー(Rust 競技プログラマー)の主要環境は macOS /
  Linux / WSL に集中しており、Windows ネイティブは少数。
- デーモンは「競技コードが実行される OS 環境」側に置く規則
  (スパイク §4.3)により、WSL 利用時も実行系は POSIX で完結
  できる。OS 固有機能は境界の向こうへ最小限に委譲できる。
- 段階化によって AC-12「対象 OS で同じ基本競技フローが動作」
  の検証範囲を、実機確認が取れた OS に限定できる。

## Consequences

- Phase 1 の IPC・資格情報・パス設計は POSIX 前提で確定して
  よいが、トランスポート抽象(UDS/Named Pipe)と OS 抽象化
  レイヤの境界は Phase 2 に備えて維持する。
- Windows/WSL の未検証事項(スパイク §7)が解消されるまで、
  本 ADR は Proposed のままとし、Phase 2/3 着手時に実機
  検証結果をもって Accepted へ更新する。
