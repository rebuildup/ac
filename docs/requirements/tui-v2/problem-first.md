# 競技UX v2 — 問題中心の操作契約

対象: #466、release-0-5-0。上位要求 C-02/C-04/C-06/C-07/C-12、AC-01/02/05/06/18/19、ADR-0005/0012、性能契約§2を保存する。本書は CLI の公開操作・問題対象解決・準備の規範であり、[TUI仕様](spec.md)・[画面契約](screen-contract.md)・[初回利用契約](onboarding.md) にも適用する。既存のエンジン分類を主要操作に露出させない。内部 session/job/IPC は廃止せず自動管理する。

## 1. 利用者が行う最短経路

### 単独問題の練習

```sh
ac get https://atcoder.jp/contests/abc486/tasks/abc486_c
ac test abc486 c
ac submit abc486 c
```

get は単独問題の準備でありコンテスト参加ではない。既存ソースを使う場合はそのディレクトリで `ac get <problem> --here`。既存の対応情報があれば再取得も冪等。問題文を開くだけなら `ac show <problem>`、外部ブラウザは `ac show --browser`。利用者は session create、prepare、sample fetch、case generation、submit preview/send/status の手順を個別に実行しない。

### コンテスト

```sh
ac join abc486
ac test abc486 a
ac test abc486 b
ac submit abc486 b
```

作業場所に応じて `ac test`（問題dir）、`ac test b`（競技rootまたは競技context内）、`ac test abc486 b`（任意のcwd）、`ac test abc486_b` を同一対象解決で利用する。submit/run/show/status/analyze/casesも同様。競技ディレクトリへの移動は不要。編集は利用者のnvim等の既存環境に委ね、ac editを起動・復帰・保存検知の前提にしない。シェルのcwdを子プロセスで変更したと主張しない。get/join は作成先を明示し、TUIは成功時にその問題/競技を直接表示する。

## 2. CLI 操作契約

| コマンド | 意味・既定挙動 |
|---|---|
| `ac` | TTYではcwd/fileに対応する問題/競技へ直接入り、対象なしならHome。非TTYはhelp。 |
| `ac get <problem> [--workspace PATH\|--here]` | 公開問題情報・制限・ケース・ソース雛形を単独の作業単位へ準備。公式登録POSTなし。 |
| `ac join <contest> [--workspace PATH] [--participation practice\|virtual\|contest]` | 競技全問題を準備、既存workspace adopt。既定はpractice。official参加は明示指定時のみ、既存確認・規約を保持。 |
| `ac show [problem] [--browser]` | 対象問題文と制限・サンプル、または公式URLを開く。明示した公開問題はworkspaceなしでも閲覧可、登録/作成しない。 |
| `ac edit [problem]` | 任意の互換補助操作。通常フロー・主要help・受入の必須操作ではない。 |
| `ac test [problem] [--full\|--stress] [--case NAME] [--offline]` | Algorithmは§5のケース準備＋ビルド＋テスト。AHCは同じ対象解決から既存評価経路へ（§7）。 |
| `ac run [problem]` | 対応ソースの単発実行。明示stdin/file/caseオプションを保持。 |
| `ac submit [problem]` | §6の対象確認・固定preview・承認・送信・結果追跡。 |
| `ac status [problem]` | 当該問題の最新提出・追跡中ジョブ、未提出ならその状態。コンテストrootで問題省略なら問題別集約。 |
| `ac analyze [problem]` | 現行source解析の入口。必要specは自動準備。高度なspec/max/io/source操作は既存subcommandで保持。 |
| `ac cases [problem]` | ケース一覧・由来・取得状態・比較可否を表示。通常テストに不要。既存生成/取込/refreshは詳細操作。 |

problem は位置引数0〜2個で指定する。0個はcwd/file由来、1個は問題URL・公式screen name（abc486_c）・競技内の短いラベル（c）、2個は contest slug + task label（abc486 c）。2個形式はget/show/test/run/submit/status/analyze/casesで共通。短いラベルは競技が確定したときのみ使用。明示した競技+問題はcwdの異なる競技/問題より優先し、明示file/--sessionとの矛盾は拒否する。contest は公式slugまたはURL。外部URLはAtCoderの正規形式だけを受理し、任意URLをworkspace作成や認証付きfetchへ渡さない。主要コマンドの問題指定は位置引数、既存 `--problem` / `--file` / `--session` を互換維持。二重指定が異なる場合は使用法エラー。submit/analyze等で既存subcommand名（preview/send/status/list, spec/max/io/source）が競合する場合は旧subcommand優先、問題指定は `--problem` で回避できる。既存の明示的な階層コマンド、引数、JSON schema、exit codeを破壊しない。旧経路はadvanced helpへ移す。新しい入口は同じuse case/serviceを呼び、別のIPCやテストエンジンを作らない。

## 3. 問題単位の対象モデル

主識別子はローカル作業単位（問題と解答のbinding）である。公式 ProblemRef（official contest slug + task screen name）、contest、参加session、provider、URL、認証、提出先は任意の付加関係であり、存在しなくても作業単位は成立する（#496 D1、[local-first.md](../local-first.md) §2、ADR-0021）。session ID は内部の競技参加/永続化参照であって利用者の問題識別子ではない。公式接続がある場合、単独問題・コンテスト問題・adopt済み問題は同じ ProblemRef/target service を用いる。単独問題のために全コンテスト問題を生成・ダウンロードしない。公式接続がない完全ローカル問題、手動ケースだけの単位も同じ対象解決で扱う。

- `get` の既定作業先は cwd/<task-screen-name>、`join` は cwd/<contest-slug>。絶対/相対path指定を支持。--here はcwdそのもの、非空既存ディレクトリを勝手に初期化・上書きしない。対応済みなら再利用、未対応なら既存ソースを保持したadopt。複数候補sourceは明示選択。新規Rustでは既存テンプレートとCargo生成契約を利用する。
- 単独問題でもローカルmetadataで公式ProblemRefとsourceを特定できる。既存 .ac/workspace.json の対応情報を拡張する（format version migration、既存Cargo manifest/compete.tomlを破壊しない）。別のグローバルcurrent problemや競技データ正本は追加しない。daemon再起動・DB再接続後もローカルbindingから再開できる。登録情報の復元が必要なら既存正本と照合して自動adopt、重複sessionを作らない。
- 公式競技の終了は公式参加状態の終了であって問題へのアクセス終了ではない。終了済みworkspaceのshow/edit/test/run/analysisは可能。practiceの提出は公式受付可否と現行規約に従う。新たなofficial参加を暗黙発生させない。

## 4. 対象解決（CLI/TUI共通）

| 入力 | 結果 |
|---|---|
| cwdが単独問題root/配下、または競技内の問題root/配下 | その問題に束縛。src配下でも同じ。 |
| 競技root/問題dir/配下で短いラベルあり | 同じ競技の対応表から一意に解決。現在Aにいても `ac test b` はB。 |
| 任意cwdで contest + label あり | 公式対応表・ローカルbindingを用い当該問題を解決。cwdは選択の優先根拠にしない。複数binding時のみpath付き選択。 |
| 競技rootで問題省略、複数問題あり | TTYでは問題名・記号のpicker。非TTYは候補と実行可能な例を示すusage error。全問題の暗黙テスト/提出禁止。 |
| --file が既知の解答source/問題配下 | 当該問題。明示problem/cwdの問題と衝突する場合は明示的な選択またはエラー。 |
| cwd外で明示problemあり | ローカルbindingを検索し、一意なら利用。複数workspaceはpath付きpicker/エラー。なければgetの具体例。showのみ公式閲覧可。 |
| 未登録のディレクトリ | 一意な対応metadataがあれば復元。対応なしは `ac get <problem> --here` を案内。ディレクトリ名だけで公式問題と推測しない。 |
| 既存の複数session/同一問題の複数解答 | 競技・問題・path・modeで選択。内部UUID入力を通常経路にしない。 |
| --session/--problem/--file/cwdが矛盾 | 誤った対象に実行しない。明示的な問題選択によるcwd内の別問題への切替は許容、明示fileとの矛盾は拒否。submitは特にsourceと問題の一致必須。 |

問題対象の操作で無関係な単一sessionへfallbackしない。選択済み問題を毎回再入力させない。TUIの対象はrouteに保持。解決結果は contest/task/workspace/source/kind/participation/target validity を含む型付き内部契約。非破壊操作と送信の適格性は分離。既存submitの厳格なsource解決を弱めない。

## 5. 自動ケース準備とテスト

`get` は公式問題文と全公式sample pairを同時取得・永続化する。joinでは問題一覧・workspaceを先に準備し、全問題のsample取得を既存規約と通信制限に従ってbounded並行処理する。最初に選んだ問題を優先。sampleが未取得なら初回testがその問題を自動取得し、別コマンドを要求しない。公式データの取得失敗と解答不正を分離。取得済みの検証可能なcacheは再利用し、毎testで通信やspec再抽出を行わない。--offline は通信禁止。公式sample欠損時は取得状態を明記し、比較可能なケース0件を成功にしない。

ケースを次の意味で固定する。

| モード | 自動準備・実行 |
|---|---|
| 既定 test | 全公式sample、既存の期待出力付きmanual/importケース。選択問題のみ、compile once、結果を即表示。 |
| test --full | 既定ケース + 公開systemケース。未取得なら現行公式共有リンク解決と取得経路を自動実行。未公開・認証/Dropbox token欠落・制限・取得失敗は明示。fullの部分実行をfull成功にしない。取得済みはcache。 |
| test --stress | 既定ケース + 既存の決定論的入力生成器を必要時に自動起動。生成結果は§9に従って自動準備済みのcacheを使用し、未準備なら同じjobへ接続する。期待値がない場合は実行チェックのみ。生成不能/unsupportedを明示し、成功ケース数に加算しない。 |

既定の高速ループに巨大なsystem取得や無制限stressを混ぜない。通常準備時に取得可能な公開ケースの情報を保存し、full/stressは一操作で取得・生成・実行まで完了する。利用者に手動case生成を要求しない。既存の生成ケース・system・YAML・manual資産は消さず、詳細指定から従来どおり実行可能。--case は選択した名前に必要な取得範囲のみ、--fullと--stressは排他。既存比較器・制限・build/profileの設定は維持し、解決可能な競技設定を自動採用。公式サンプル・system・生成・manualのprovenanceと比較種別を明示。公式データの更新でユーザー作成ケースを上書きしない。

表示の先頭は対象＋build結果＋比較合格/失敗/未実施の数。失敗ケースは入力、期待値、実出力、差分、stderr、time/memoryを直接確認可能。出力のないケースは「execution check」とし正答PASS/ACと区別。ネットワーク取得・compile・execution・管理 overheadを別計測、既存§2のwarm管理≤50ms等を維持。testは§9の自動準備・解析を起動するが、その完了を待ってサンプルテストを遅らせない。提出は暗黙実行しない。

## 6. 提出の短縮と安全境界

TTYで `ac submit [problem]` → source/言語/公式問題・参加modeの厳格解決 → 必要な最新テスト結果の提示（同一ソースhashの結果だけ再利用、未検証ならその状態を明記） → 既存previewの送信bytes/hash固定 → 方針条件を満たす場合はそのまま送信、満たさない場合は一つの明示確認 → 既存intent永続化＋POST → 既存status tracking → terminal判定。確認では対象・言語・source path・byte count/hash・テスト状態を表示し、Cancelを既定。テスト失敗時も安全性を損なわない既存の明示提出ポリシーに従い、勝手に送信しない。preview後の変更は新previewと方針条件の再評価（満たさない場合は再確認）。認証切れは認証復旧後に同じ操作へ戻るが自動送信しない。曖昧な応答は履歴照合し再送禁止。Ctrl+Cは追跡を終了しても提出を取り消したと主張しない。statusは同じ問題の提出を対象とし、他問題の最新提出へfallbackしない。

事前に明示された提出方針（test only / 必要テスト全件成功で提出 / 明示override）の条件を現在の送信bytesが満たす場合、同じ意思の再確認は不要とする。保存だけで送信することはなく、テスト成功から送信意思を推測しない。条件を満たさない場合は不足条件だけを示して例外として確認する。方針の形態・intent状態機械・停止条件は [local-first.md](../local-first.md) §7 を正本とする。

非TTYのbare submitは確認不能を明示して終了、送信なし。既存の明示send契約とJSONは保持する。利用者がpreviewとsendの二段階コマンドを覚える必要はないが、確認・固定payload・重複防止は撤廃しない。公式規約の禁止操作、AI自律提出の禁止を維持。

## 7. AHCの短い経路

Algorithm/AHCを同格にし、対象のkindからtest/run/status/submitの実行先を決定する。AHCのtestは対象問題の既存toolsetと選択済み候補・seed設定による短い評価（公式ツール準備を必要時に自動化可能な範囲で行う）。初回にスコア方向等の確定不能な情報だけ入力を要求し保存。候補・seedが複数で選べない時だけ名前付きpicker。seed/実験IDを毎回入力させない。比較・holdout・promoteの再現性、評価値と公式結果の区別は既存契約を維持。AHCのsubmitは選択済み候補・manifestを確認して同じ一操作の確認境界へ接続。未選択を暗黙promoteしない。実験の詳細操作は既存heuristicコマンドを維持する。AHCの初回自動準備が成立しない場合は不足する公式メタデータを明示して一度の設定へ誘導し、勝手なスコア/seed仕様を捏造しない。

## 8. 実装分割と受入

#466 を親として、(P1) ProblemRef/binding/単独問題と終了済みworkspace、(P2) 公開CLIと共通対象解決、(P3) 自動ケース準備＋test、(P4) submit/status一体化、(P5) AHC・TUIへの同一use case接続、(P6) help/README/互換・受入。P1→P2/P3/P4、P5はP2〜P4、P6は全依存。TUI #448、初回 #464、Windows #465 と共有target/actionの所有境界を揃える。TUI画面側の独自取得/送信ロジックは禁止。既存正本との矛盾は実装着手前にdocs/cli.md、algorithm-flow.md、workspace-layout.md、use-cases.mdとADRを更新し、旧文書のままにしない。旧版を実際に使った事実と新仕様を区別し、公開中のmainのREADMEは未リリース機能を公開済みとして書かない。

| ID | 受入シナリオ |
|---|---|
| P01 | 新規stateで単独問題をget→任意のnvim等で解答保存→同じcwdからtest <contest> <label>、手動session/ケース設定・cd・ac edit 0回。匿名で実公式sampleを取得、オフラインで同じ比較結果。 |
| P02 | 同一競技のA/B/Cをroot・各問題dir・無関係cwdから0/1/2位置引数でtest/submit（fixture）、対象とcase/sourceが一致。異なる競技・複数workspace・曖昧fileの負例で誤実行0。 |
| P03 | 既存ソースを--hereでadopt、終了済み競技の過去問もtest可能。既存ファイルの非意図変更0。daemon再起動後に再開。 |
| P04 | 全sample pairが自動準備、欠損/ネット障害/未公開system/unsupported生成を区別。full/stressを一コマンドで準備・実行。比較値なしの正答PASS 0。 |
| P05 | 問題dirのsubmit一回でpreview→confirm→fixture送信→終端結果。confirm前POST 0、対象違い/ソース変更/認証失敗/曖昧応答/非TTYで誤送信0、重複POST 0。 |
| P06 | AHCの同じ短い入口と独立した競技フロー、既存評価/比較/promote契約の非退行。 |
| P07 | CLI/TUIから同じ対象・ケース・結果・保証。既存階層CLI/JSONの互換。Windows/macOS/WSL対応範囲はonboardingの配布物実測で確認。 |
| P08 | 初回利用者がhelpだけでP01/P02/P05（fixture送信）に到達。通常競技で必須の内部ID入力0、毎testの手動準備0、毎submitの別preview/status command0、対象確定後のtest/submit invocation各1回。旧版との操作数と時間を実経路で比較。既存性能§2・AC-18/19非退行。 |

通常ticketは関連契約テストと必要な局所計測。候補freeze後に実配布物・実TTY・全経路を統合検証する。受入値の緩和や機能省略で短縮を達成しない。最新正式aude-skillsを実行時に適用。v0.4.0 freeze/mainは変更しない。

## 9. 自動準備・自動解析（必須）

ユーザーが solver を nvim 等で保存することだけを起点とし、ac 独自editor/IDE plugin/手動分析コマンドを必須にしない。daemon の既存 job / cache / rule policy を共通所有者にする。自動処理は非AIの決定論的な既存機能を使い、公式ルール（[ABC/ARC/AGC](https://info.atcoder.jp/entry/llm-rules-ja)、[長期AHC](https://info.atcoder.jp/entry/long-ahc-llm-rules-ja)、[短期AHC](https://info.atcoder.jp/entry/short-ahc-llm-rules-en) および個別競技規約）で許可された範囲に限る。禁止/不明な場合は policy_blocked と理由を表示し、練習で許可される場合まで一律に無効化しない。

| 発火条件 | 自動処理 |
|---|---|
| get/joinで問題文取得 | sampleの保存、Problem Spec抽出、制約に基づく生成ケース準備（対応範囲内）、公開systemケースの有無/取得条件の確認。 |
| 問題のsource binding成立、初回保存、内容変更 | source snapshot hashを照合して最新ソースの静的資源解析をenqueueし、単位方針が有効なら最新snapshotの自動テストも同じ経路でenqueue/coalesceする（[local-first.md](../local-first.md) §6）。source変更がない場合は再実行なし。 |
| ac test | 必要なsampleを優先し、未準備のspec/ケース生成/解析を同じjobへenqueueまたはcoalesce。速いsample比較の結果を先に返す。自動生成済みの有界な実行チェックは既定testの後段で実行、実行時間が長い集合は非同期で継続しstatusに表示。 |
| ac submit | 現在のソースに対応する解析/テスト状態を表示。古い結果を現版の保証にしない。通常の確認・送信を無関係な重い解析完了でブロックしない。 |
| ac起動/再接続 | 前回からのsource/hash/設定差分を照合、未処理の最新版のみ再開。 |

spec抽出・生成は問題文/制約hashと抽出器/生成器version、解析はsource snapshot、問題spec、toolchain/profile/依存hashと解析器versionをキーにする。watchは登録済みの活動中workspaceのsource/manifestに限定し、全ディスク監視・常時全問題再解析を禁止。native file eventを用いる場合も保存のburstをcoalesce（初期値200ms）、最後の内容をhashで確認し、最新世代のみを対象にする。既存のon-demand daemonとidle終了契約を維持し、daemon停止中に常駐watcherを別途要求しない。次回操作で停止中の保存を検出する。

自動jobは前景test/run/submitより低優先度、同時解析は既定1、既存資源予算・timeoutを適用。古い世代はcancel/coalesceし、最新世代の結果として公開しない。過負荷時は延期、sample testの管理時間・CLI/TUI応答・idle資源契約を守る。生成ケースは期待出力がない限り実行チェック、正答PASSではない。unsupported/unknown/failed/cancelled/policy_blocked/optional_tool_missingを区別する。生成・解析が可能なのに手動commandを求めるfallbackは不可。巨大なsystemケースの取得や無制限stressは既定で走らせず、full/stressは範囲拡張として保持。I/O雛形・ソースの自動上書き、AI解法、暗黙提出は非対象。

CLI testのsummary/status、TUI Tests/Analysisに generation/analysis の pending/running/current/stale/blocked/failed を表示し、詳しい保証・根拠は既存レポートで参照可能。コマンド `ac analyze` は結果閲覧/必要時の明示再実行に残すが、結果を得るための必須手順ではない。

### 追加受入

- P09: 任意cwdで `ac get abc486 c`、nvim等から保存、`ac test abc486 c`、`ac submit abc486 c`（fixture）。cd、ac edit、内部ID、明示case/spec/analyze command各0回。競技rootでは `ac test a` と `ac test b`、問題dirでは `ac test` を同じbindingで実証。
- P10: 公式問題取得だけでspec・生成jobが生じ、source保存後に解析が自動完了。testは分析待ちなしでsample結果を返す。同一hashで重複計算0、連続保存では最終hashのみcurrent。daemon停止中の編集・再開、禁止規約、tool欠損、timeout、cancel、資源競合を負例にする。生成・分析の手動起動0回、誤った最新表示0、AC-19と既存性能契約の非退行。
- P11: 通常のtest結果に自動準備/解析の状態が含まれる。解析未完了/未対応を正答判定と混ぜない。背景jobが前景テスト・CLI・TUIの性能契約を悪化させないことを基準環境で実測。
