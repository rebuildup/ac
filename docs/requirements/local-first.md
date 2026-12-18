# ローカルファースト再設計 — 作業単位・情報意味論・実行方針

対象: #496（設計決定 D1〜D4）、release-0-5-0。決定の根拠は ADR-0021。本書は、画面や既存機能の分類を設計の起点にせず、競技者の判断に必要な情報を先に確定し、その配置と状態契約を導く。Nvim等の既存外部editor、CLI、公式ブラウザとの並置を基本利用形態とする。

## 1. 活動と原則

競技者の主活動は、問題を読み考えること、既存editorで解答を書き、結果から直すことである。acを操作する作業を増やさない。

- 問題本文（文章・数式・画像）は公式ブラウザで読む。acは原文を取得・保持・解析できるが、TUIで全文を表示しない。CLIの既存閲覧契約は維持する。
- TUIは競技中に他のterminal・editor・ブラウザと並置する常時更新の状態面である。操作ウィザードでも、IDEでも、機能別ビュー巡回ツールでもない。
- 普段の準備（問題取得、sample / system case準備、保存検知、採用済み自動解析、結果の集約と更新）は自動化する。既定値で成立する処理に設定や確認を重ねない。自動化できない場合に限って、不足している具体的な介入だけを示す。
- 実行負荷の高い自動処理は既存契約と明示設定に従い、無制限に起動しない。公式参加・提出・上書きは明示確認を維持する。
- AIによる自律解答と自律提出は非対象のままである。D3の条件付き提出は、利用者が事前に明示した方針に対する決定論的な評価であり、AIの判断ではない。

## 2. ドメイン設計

### 2.1 作業単位

主識別子はローカル作業単位（WorkUnit）である。作業単位は「問題と解答のbinding」の束であり、project内に安定して存在する。

```text
Project（.ac/project.json をroot標識とする所有境界。#480 / AC-20）
└── WorkUnit × N
    ├── SourceBinding（解答sourceの実path、言語、build対象）
    ├── Spec（制約・IO形式・制限。出典つきで複数候補を持てる）
    ├── CaseSet（sample / system / generated / manual / interactive）
    ├── Limits（実行時間・メモリ制限。出典つき）
    ├── RunnerProfile（toolchain / build / run条件）
    ├── Checker（比較方式。batch比較、実行検査、interactor等）
    ├── TemplatePin（初回生成に適用したtemplateの元と版）
    ├── OfficialAttachment（任意：ProblemRef、contest、session、provider、URL、認証、提出先）
    ├── AnalysisResult（source snapshot＋specに対する静的解析の結論）
    ├── TestRun（source hash、ケース集合、profileに対する実行結果）
    ├── SubmitIntent / Submission（任意：送信方針、固定bytes、送信と公式判定の履歴）
    └── InteractiveSession / InteractiveCase（対話実行の記録と再生）
```

- AlgorithmとHeuristicは同格で独立したdomainであり続ける（ADR-0002）。作業単位の構造は共通でも、Heuristicの候補・seed・score・比較の意味論はAlgorithmのテスト判定や計算量推定で置き換えない。
- 公式ProblemRef（official contest slug＋task screen name）、contest、参加sessionは付加情報である。単独公式問題、公式contest、未接続・オフラインの大会、完全ローカルの問題、手元のファイルと手動ケースだけを同じ作業単位として扱う。偽のcontest / session / URLを生成しない。
- AtCoder専用の公式adapterは維持する。汎用オンラインjudgeのadapter実装は本件に要求しない。

### 2.2 部品の独立性

部品は互いの存在を前提にしない。各操作は、必要な部品だけを要求し、欠けた部品を理由に無関係な操作を止めない。

| 操作 | 必要な部品 | 欠けた場合の振る舞い |
|---|---|---|
| build | source、runner profile | profileがなければ解決可能な既定を探し、なければ不足を明示 |
| run（batch） | build済みsource | — |
| test（比較） | build済みsource、期待値つきケース1件以上 | 比較可能なケースが0件なら実行検査として扱い、正答PASSにしない |
| test（実行検査） | build済みsource | 期待値なしケースの実行結果は実行検査と明示 |
| 静的解析 | source | specがなければ可能な範囲に縮小し、未対応部分をunknownとして明示 |
| 入力生成 | spec | specがなければ生成せず、不足理由を表示 |
| 型候補の提示 | specの変数情報 | 情報がなければ提示しない（捏造しない） |
| 資源適合の評価 | limitsと、解析の上界または実測のどちらか | どちらもなければunknown |
| 対話実行（手動） | build済みsource | interactorなしで手動応答により成立 |
| 対話replay | 記録済み対話ケース | solver出力が記録と逸脱したら停止して報告 |
| 公式提出 | OfficialAttachment、認証、submit capability | 欠ければ「提出先なし」として静かに示し、他の操作を止めない |
| show | OfficialAttachmentのURL、または手動spec | どちらもなければ表示内容なし（エラーにしない場合がある） |

unknown / 未設定 / unsupported / offline / 取得失敗 / 規約禁止（policy_blocked）は互いに異なる状態として保持し、表示でも区別する。offlineでは外部通信を行わず、認証を要求しない。

### 2.3 対象解決

現行 `problem-first.md` §4 の解決表を拡張する。解決の優先順位は、明示指定（引数・--file）＞作業単位binding（cwdが単位配下）＞公式対応表・ローカルbinding検索、とする。ディレクトリ名だけで公式問題と推測しない原則は維持する。未登録ディレクトリには、公式取得の案内（`ac get <problem> --here`）に加えて、ローカル作業単位の作成（§3）を案内する。

解決結果は型付きの内部契約とし、作業単位、source binding、OfficialAttachmentの有無、kind（algorithm / heuristic）、各部品の存在状態を含む。非破壊的操作の適格性と送信の適格性は分離する。

## 3. ローカル問題・手動設定・テンプレートの仕様

### 3.1 配置

既存のproject所有境界（`<project>/.ac/`）と contest workspace 内部レイアウト（`docs/workspace-layout.md`）は維持する。作業単位固有のファイルは単位rootの `.ac/` に置く。

```text
<project>/
├── .ac/
│   ├── project.json          # root標識（既存）
│   ├── project.toml          # 任意：project既定設定（§3.3）
│   ├── state.db / files / jobs / workspaces / cache / ...（既存）
│   └── template/             # 任意：project template（§3.4）
└── <unit>/                   # 単独問題では cwd/<task-screen-name> 等。contest内では問題dir
    ├── Cargo.toml            # bin package（既存生成契約）
    ├── src/main.rs           # 解答source（利用者のeditorが正本）
    ├── problem.toml          # 任意：人間が編集する単位設定（§3.2）
    ├── spec.toml             # 任意：手動spec（§3.5）
    ├── testcases/
    │   ├── samples/          # 公式sample（.meta.jsonつき、既存）
    │   ├── system/           # 公開system case（.meta.jsonつき、既存）
    │   ├── generated/        # 生成ケース（実行検査、既存）
    │   ├── *.in / *.out      # 手動ケース（既存のmanual発見規則）
    │   └── interactive/      # 対話ケース（§9）
    ├── analysis/             # 静的解析の成果物（既存）
    └── .ac/
        └── unit.json         # binding記録（§3.6）
```

contest workspace内の問題dirも同じ単位ファイルを持つ。contest workspace rootの `.ac/workspace.json`（対応表・template pin既存契約）は、複数単位の管理情報として維持し、単位固有情報は各単位の `unit.json` に分離する。

Algorithm contest workspaceは #522 以降、問題ごとのCargo packageではなく**ワークスペース1つのCargo package**を使う(single-package layout)。単位が所有するファイルは次の場所に置く。

```text
<workspace>/                  # 1つのCargo package([package]+[workspace]+[[bin]]×N)
├── Cargo.toml                # 共有manifest。各単位は [[bin]] name=<unit>
├── src/<unit>.rs             # 単位の解答source(src/bin/<unit>.rs も可)
├── testcases/<unit>/         # 単位のcase root(samples/system/generated/manual/interactive)
└── .ac/
    ├── workspace.json        # 対応表・layout="single_package"(既存契約+layout欄)
    └── units/<unit>/         # 単位record dir
        ├── unit.json         # binding記録(§3.6)
        ├── problem.toml      # 単位設定(§3.2)
        ├── spec.toml         # 手動spec(§3.5)
        └── analysis/         # 静的解析の成果物
```

Heuristic contest workspaceと、#522以前に生成・adoptされた既存workspaceは従来のper-problem layout(問題dirごとのCargo package)のまま維持し、読み書きともに引き続きサポートする。以降の節で `<unit>` と書く場所は、single-packageでは `.ac/units/<unit>/`、per-problemでは問題dir自身を指す。`<unit>/testcases/` は single-packageでは `testcases/<unit>/` を指す。

### 3.2 `problem.toml`（単位設定）

人間が編集できる正本として次を置ける。すべて任意であり、部分的指定を許容する。

- 問題名・表示名（任意）
- 実行制限の上限値（time_ms、memory_bytes）。公式抽出値との出典とoverride関係は§3.5に従う
- 問題形式: `batch` または `interactive`
- runner指定（judge-profile/v1 の言語キーとprofile参照。`--profile` とプロジェクトの `judge-profile.json` の既存契約を単位側から選ぶための参照であり、新しいrunner形式は作らない）
- checker指定（既存のexact / token / 浮動小数許容に加え、特殊判定プログラムとinteractorを指定できる形にする。出典と対象hashを記録する）
- 実行方針: 自動テストの有効化範囲、必要テストセットの定義、提出方針（§6、§7）
- 資源見込み条件（条件付き提出に課す場合の適合カテゴリ。§8）

### 3.3 precedence

設定は次の順で解決し、表示では出典（解決元ファイルと節）を追跡できるようにする。

```text
組み込み既定 ＜ project.toml ＜ problem.toml ＜ CLI引数
```

公式抽出の事実（制限値、spec）は設定ではなく「出典つき事実」として扱う。利用者の明示overrideがある場合、 override値が実際の実行・評価に使われ、表示では公式値とoverride値を併記して区別する。再取得は利用者の定義を消さない。

### 3.4 テンプレート

- projectごとにtemplateを設定する。形式は `<project>/.ac/template/` 配下の雛形ファイル群（最低限 `src/main.rs` 相当）と、適用対象の宣言、`dependencies.toml`（既存契約の移植）で構成する。`template.toml` の `applies_to` は適用する作業単位の種別（`algorithm` / `heuristic`）を必須で宣言する。宣言された種別に一致しない生成では組み込みtemplateを使う。manifestを置かず `.ac/template/src/main.rs` だけを置く既存形式は両種別に適用する。組み込みtemplateは名前と版で参照する。
- templateは作業単位の初回生成時にだけ適用する。既にsourceが存在する単位へは自動適用しない。既存sourceの暗黙上書きは禁止する。
- 適用したら、適用元（組み込み名・版またはproject内path）、適用ファイルのSHA-256、適用日時を `unit.json` の TemplatePin に記録する。以後の生成・adoptでは記録を参照し、templateの変更が既存単位へ伝播したと主張しない。
- adopt（既存ディレクトリの取り込み）では、既存ファイルを保持し、欠けた部品だけを補う。dependenciesの注入は既存契約どおり新規生成単位に限る。

### 3.5 手動spec

- 手動specは `<unit>/spec.toml` とする。人間が編集できる範囲で、変数名、型の素情報（整数・実数・文字列・配列・多次元）、値域、長さ、次元、相関・総和制約、入出力形式、サンプル参照を書ける。内部の `ac-spec/1` AST への変換は読み込み時に行い、変換できない指定は自動補完せずunsupportedとして明示する。
- 公式原文からの抽出spec（既存の `analysis/spec.json` は読み取り専用投影であり、正本は `statement.html`）と手動specが併存する場合、実行と解析では手動specの明示指定を優先し、出典の差異を情報台帳の由来欄に示す。矛盾を検出できる項目については矛盾を知らせ、自動でどちらかを選んで黙らない。
- 制限値も同じ扱いである。公式制限と手動overrideを併記し、実行制限（runnerのtimeout等）にはoverride後の値を使う。

### 3.6 `unit.json`（binding記録）

作業単位の機械可読な記録である。含む情報:

- `unit_id`（project内で安定した識別子）
- `official`（任意：provider、contest slug、task screen name、URL、最終取得時刻と本文hash）
- `source`（project相対path、言語、編集editorの所在ではない実path）
- `template_pin`（§3.4、任意）
- `format_version`

daemon再起動・再接続後もこのbindingから再開できる。既存workspaceの `workspace.json` 対応表からの移行は§12に従う。

## 4. 情報台帳

各情報に、利用判断・出典・値と単位・保証・更新発火・世代キー・表示場所・欠損時挙動を対応付けた台帳である。「常時」は狭幅の観測面で常時参照できる表示、「詳細」は展開・詳細表示で参照できる表示を指す。

| ID | 情報 | 意味と利用判断 | 出典 | 値・単位・保証 | 更新発火と世代キー | 表示 | 欠損時 |
|---|---|---|---|---|---|---|---|
| I-01 | 作業単位名・識別子 | いま対象としている問題・解答の束を特定する | unit.json、公式情報 | 名前と安定ID | 作成・attach時 | 常時（見出し） | 名前なしはIDで示す |
| I-02 | 公式URL | 公式ブラウザで本文を読む導線 | OfficialAttachment | URL | attach・再取得時 | 常時（ある場合のみ） | 表示しない（偽URLを作らない） |
| I-03 | source実path | 編集・テスト・提出の対象ファイルの特定 | SourceBinding | project相対path（完全pathは詳細で確認・copy・open可） | binding成立時 | 常時 | bindingなしと明示 |
| I-04 | source hash / generation | 結果がどの版のsourceに対するものか | 保存検知・snapshot確定 | SHA-256、世代番号 | 保存時（coalesce後の最終内容） | 常時（鮮度表示と一体） | 不明なら「未確定」 |
| I-05 | 実行時間制限 | 制限への適合判断の基準 | 公式抽出 / 手動override | ms（出典つき） | 取得・編集時 | 常時（テスト節の制限行） | unknown（0と表示しない） |
| I-06 | メモリ制限 | 同上 | 公式抽出 / 手動override | bytes / MiB（出典つき） | 取得・編集時 | 常時（テスト節の制限行） | unknown |
| I-07 | 変数と値域 | 型候補・生成・解析の入力 | spec（抽出 / 手動） | 変数名、範囲式、符号、長さ・次元 | 取得・編集時；キー＝spec内容hash＋抽出器版 | 常時（要約）、詳細（全変数） | 未抽出はその旨を表示 |
| I-08 | 相関・総和制約 | 操作量の上界と生成の妥当性 | spec | 式 | 同上 | 常時（要約）、詳細（式） | なし＝制約なしと断定しない |
| I-09 | 入出力形式 | IO雛形生成・型候補の根拠 | spec | 形式名・読み書き順序 | 同上 | 常時、詳細（根拠） | unknown |
| I-10 | サンプル入出力 | 期待動作の繰り返し参照 | 公式sample永続化 | 入力・出力の実データ | 取得時（.meta.jsonの本文hash） | 常時（件数と参照）、詳細（全文） | 未取得と明示 |
| I-11 | ケース一覧と件数 | テストの母集団と網羅範囲 | testcases/ の発見規則 | 種別（sample/system/generated/manual/interactive）ごとの件数 | ケース追加・取得時 | 常時（種別別件数）、詳細（一覧） | 0件は0件と示し成功にしない |
| I-12 | ケース由来と比較可否 | 比較PASSとして数えられるか | 種別とsidecar | 比較可能 / 実行検査のみ | ケース確定時 | 常時（集計）、詳細（ケース別） | 由来不明は比較可能に数えない |
| I-13 | build結果 | 実行可能性と失敗理由 | runner | 成功 / 失敗理由（対象hashつき） | build時 | 常時 | 未実行 |
| I-14 | ケース別判定 | 正答比較の結果 | test実行 | PASS（比較）/ WA / RE / TLE / MLE / CE 等。実行検査は別ラベル | 実行時；キー＝source hash＋ケースhash＋profile hash | 常時（集計）、詳細（ケース別） | 未実施 |
| I-15 | ケース別 入力・期待値・実出力・差分 | 失敗の原因特定 | test実行の記録 | 実データ | 実行時 | 詳細 | 記録なしはその旨 |
| I-16 | 実測時間・メモリ | 制限との距離の実測 | runner計測（ケース別・最大値） | ms / bytes。計測条件（profile、環境）と欠損を添える | 実行時 | 常時（最大値。テスト節の要約行）、詳細（ケース別） | 計測不能は欠損と明示 |
| I-17 | 静的計算量・資源見積り | 実装し終える前の適合見込み | 静的解析 | 漸近式、上界、保証の軸（ADR-0010） | source/spec/toolchain変化時；世代キーは§5 | 常時（結論）、詳細（根拠・仮定・overflow等） | unknown / unsupported |
| I-18 | 型候補と選択根拠 | 入力値に合うRust型の候補 | specの値域・符号・役割 | 候補の型名と根拠（保証は候補提示まで） | spec確定時 | 常時（コンパクト）、詳細（根拠） | 候補なし |
| I-19 | 資源適合カテゴリ | 制限に収まる見込みの種類 | 解析の上界・実測・モデルの組合せ | fitカテゴリ＋超過verdict（§8.2。`ac-fit`の`ResourceFit`/`FitAssessment`契約、#501が消費） | 解析・実行・limits変化時 | 常時（テスト節の適合行）、詳細（根拠は解析節） | unknownを高確率扱いしない |
| I-20 | テスト進捗 | いま何が走っているか | daemon job | 実測可能な件数のみ進捗表示。不明総数は経過時間とphase | job状態変化時 | 常時（実行中のみ） | — |
| I-21 | 提出方針 | 送信が起きる条件の明示 | problem.toml / project.toml の方針 | test-only / 条件付き / override（§7） | 設定時 | 常時、詳細（適用範囲） | 既定はtest-only。ただし明示的な `ac submit` は必要テスト成功時送信の一回分の意思として扱う（§7.1） |
| I-22 | 提出適格性と阻害条件 | いま送信できるか、何が止めているか | 方針評価（§7） | 適格 / 阻害理由の列挙 | bytes・テスト・認証・規約変化時 | 常時 | 阻害理由を具体的に示す |
| I-23 | 最新intentと送信状態 | 送信意思とその帰結の追跡 | daemonの提出履歴 | intent、固定bytes hash、状態（§7） | intent作成・送信・照合時 | 常時（最新）、詳細（履歴） | 未送信 |
| I-24 | 公式判定 | 公式の評価結果 | 公式履歴 | AC / WA 等＋取得時刻 | tracking・照合時 | 常時（最新）、詳細（履歴） | ローカルPASSと混同しない |
| I-25 | 認証状態（3層） | 未導入 / 待機 / 公式認証済み / ac連携成功 を分ける | 認証基盤（#485の契約） | 各層の真偽を独立に保持 | 認証操作時 | 常時（異常時のみ強調）、詳細 | 層ごとに未導入を表示 |
| I-26 | 通信・同期状態 | 表示が最新かstaleか | daemon接続とevent seq | connected / stale（切断時刻） | 接続変化・seq欠落時 | 常時（stale時のみ強調） | last-knownを正常に見せない |
| I-27 | 対話transcript | 手動対話の送受信記録 | 対話実行 | 方向つきturn列、時刻、終了理由 | 対話実行時 | 詳細（実行中は経過） | 未記録 |
| I-28 | 対話の判定 | 手動終了・replay・interactorの結果の区別 | §9の分類 | `manual_completed` / `replay_matched` / `replay_deviated` / `interactor_accepted` / `interactor_rejected` | 終了・replay時 | 詳細、集計では区別して数える | PASSにしない |

## 5. 鮮度（freshness）の代数

各部品の結果は、対象の内容hashと版の組で識別する。世代キーは部品ごとに次の形とする。

- spec: spec内容hash＋抽出器・生成器の版
- 生成ケース: specのキー＋生成器の版
- 解析: source snapshot hash＋specのキー＋toolchain / profile / 依存hash＋解析器の版
- テスト結果: source hash＋ケース集合hash＋profile hash
- 提出適格性: 送信予定bytesのhash＋必要テストセットhash＋方針評価スナップショット

表示状態は `pending / running / current / stale / blocked / failed` を基本とし（problem-first.md §9 を継承）、旧世代の結果を現世代の結果として表示しない。失敗しても前回値をstaleとして保持する。同期断中はlast-knownをstaleと示す。

## 6. 保存時テストの状態契約

既存 `problem-first.md` §9 の自動準備・自動解析の枠組みを、自動テストへ拡張する。

- 発火: 外部editor等で対象sourceが保存されたら、daemonが最新snapshotを確定する。native file eventを使う場合はburstをcoalesceし（初期値200ms）、最後の内容をhashで確認してからsnapshotとする。daemon停止中の保存は次回操作で検出し、最新版だけを対象にする。
- 自動テストは利用者が選択できる方針である。対象範囲（単位ごと / project全体）、ケースセット（既定test相当を基本とし、full / stressは自動テストの既定に含めない）、有効化の要否を `problem.toml` / `project.toml` で設定する。既定は「自動テストあり、提出はtest-only（§7の形態a）」とし、単位・projectで無効化できる。既定で自動テストを有効にしても、保存だけで送信することはない。
- 明示CLI testも同じ経路を通り、同一条件（source hash＋ケース集合＋profile）の重複runを抑制する。自動jobは前景のtest / run / submitより低優先度とし、同時自動実行数は既定1、既存の資源予算とtimeoutを適用する。
- 古い世代の結果は新しい世代の結果として公開しない。superseded なrunはcancel / coalesceし、終端状態を区別して記録する（完了したのに古い結果として破棄されたものと、取消を混同しない）。
- 保存しただけで提出することはない。自動テストの結果が条件付き提出（§7）の評価材料になることは、沿って明示された方針がある場合に限る。
- 自動テストが解析の完了を待つことはない。解析とテストは並行でき、解析未完了でもテスト可能である。

状態遷移（単位×source generation単位）:

```text
detected → snapshot_fixed → queued → running → current（最新世代として公開）
                                      ↘ superseded（より新しい保存で置換）
                                      ↘ failed / blocked（理由つき）
```

## 7. 条件付き提出の状態契約

### 7.1 方針の形態

少なくとも次の三形態を扱う。方針は単位またはprojectに設定でき、適用範囲（対象単位、言語、必要テストセット）を明示する。

- (a) test only: 送信しない。自動テストの結果表示だけを行う。
- (b) 条件付き提出: 指定した必要テストが現在の送信bytesで全件成功したら提出する。設定した資源見込み条件（§8の適合カテゴリ）がある場合はそれも満たす。
- (c) 明示override: テスト失敗・未実施・資源懸念があっても提出する。overrideで外せるのは必要テストと資源条件だけであり、規約、誤対象、認証、重複防止は外せない。

既定の解釈を次に固定する。継続方針の既定はtest-only（形態a）である。通常の `ac submit` のような明示提出意思は、その一回に限って形態bとして扱う。必要テストが現在のbytesで全件成功していれば再確認dialogなしで送信し、成功していない場合は不足条件を示して例外確認をする。形態bを保存時自動テストへ常時接続する継続的自動提出（対象・期間・送信上限つきでarmする形態）は既定で無効とし、明示設定した単位に限る。

明示提出意思が成立し、方針条件を満たす場合、同じ意思を再確認するdialogは不要とする。条件を満たさない通常の明示提出は、満たさない条件だけを示して、その条件への例外として確認する。

設定面は `submit.policy`（`test_only` / `conditional` / `override`、既定 `test_only`）、`submit.required_cases`（`comparable` / `all`）、`submit.fit.time` / `submit.fit.memory`（`any` / `bound` / `measured` / `estimated`。未設定は制約なしで§8の資源条件と共有する）、および `submit.arm.*`（§7.3）とする。`ac submit evaluate` は送信せずに方針評価と阻害理由を表示し、`ac submit send --confirm-override` は例外確認済みの一回分の送信を表す。

### 7.2 必要テストと「全件」

- 必要テストセットは単位ごとに定義する（既定testの全比較可能ケースを基本とし、systemケースを含むかは方針で選ぶ）。
- 全件成功とは、セット内の比較可能な全ケースが現在の送信bytesでPASSした状態をいう。比較可能な必要ケースの欠損・未実施、compile失敗、timeoutは成功ではない。期待値なしの実行検査は正答比較に数えない。
- 対話型単位では、必要テストに含める対話検証の能力を明示する。手動対話の終了だけでは全件成功にしない（§9）。

### 7.3 intentと送信の状態

```text
draft（方針と対象を固定）
  → evaluating（bytes・hash・対象・認証・規約・テスト結果を照合）
  → eligible（条件を満たす。b方針ではこの時点で送信へ進んでよい）
  → blocked（阻害理由つきで停止）
  → sending（単一POSTを実行中）
  → ack（公式が受け付けた）
  → unknown（応答不明）→ reconciling（公式履歴と照合）→ terminal（公式判定または不受理）
  → rejected（tokenなし、規約、対象不一致等。POSTしていない）
```

- bytesは送信前に固定し、テスト・プレビュー・コピー・送信は同じ固定bytesを使う。送信予定bytes、言語、問題、アカウント、参加条件と、テスト・解析の対象hashを照合する。source変更、対象不一致、条件不成立、期限・規約不明または禁止、認証失効、送信結果不明の場合は自動送信を停止する。
- 認証後の自動送信は行わない。認証失効で停止したintentは、認証の復旧だけでは再送信可能に戻さない。再開には新たな明示的な提出意思（`ac submit` 等の一回分の形態b）を要求し、その意思がarmの認証ラッチを解除する。通常の条件成立時に同じ意思を再確認するdialogは不要のままとする（§7.1）。
- 同一intentの重複POSTを禁止する。送信結果不明の場合は無条件再送せず、公式履歴と照合する。重複の可能性は通知するが、意図した再提出は妨げない（ADR-0005 不変条件4の前段を維持）。
- 継続的な自動提出（複数回の送信を事前に許可する形態）は、対象・期間・停止条件・送信上限・再armの要否・重複禁止を方針に含める。一回の条件付き提出と区別して表示する。設定面は `submit.arm.enabled` / `submit.arm.duration_secs` / `submit.arm.max_sends` / `submit.arm.allow_override` / `submit.arm.rearm`（`problem.toml` / `project.toml` の `[submit.arm]`）とし、既定は無効・送信上限1・期間の明示必須とする。armの実行状態（期間・送信数・最新intent・認証ラッチ）は `.ac/automation.json` に保持し、設定の取消は次の評価から即時に効く。
- 方針は送信前に取り消せる。取り消し後の自動送信は行わない。

### 7.4 公式ACとローカルPASSの独立性

ローカルPASSは公式ACを意味しない。公式判定（I-24）は公式履歴からのみ得る。送信の成否と公式の正答判定は別の状態として保持する。

## 8. 型候補と資源適合の意味論

### 8.1 Rust型候補

- specの変数情報（値域、符号、長さ・次元、添字か通常値かの手掛かり）から、入力値を表現できるRust型の候補と選択根拠を提示する。例: 負値が範囲にあれば符号付き、値域がi64を超えればi128、長さ・添字ならusizeも候補になる（対象architectureで幅が変わる旨を添える）。
- 候補の提示は保証ではない。演算中間値・総和・積のoverflowは別途検討事項であり、入力値の範囲だけで解答全体の安全を保証しない。不明・複数候補・未対応を許容する。
- 候補の導出には、すべての入力で無条件に成立する制約（連言の項、全称命題の述語、明示domain）のみを使う。`Or`の各枝や条件付き制約の片側だけが成り立つ境界は根拠にしない。値域の片側しか分からない場合は検証済みの狭い型を出さず、広い既定候補と未検証側の明記に留める。
- 既存コードは自動で書き換えない。候補からIO雛形生成（確認済みスキーマへの接続）へ進む場合は利用者の明示を経る。型推論の採用範囲そのものは本件とは分離し、必要なら新規Issueで採否と検証を行う。

### 8.2 資源適合

適合の評価は根拠の種類ごとに次のカテゴリで示す。数値を確率（%）として表示しない。

- `fits_bound`: 静的解析の上界（保証の軸つき）が制限以下であることが示せる場合。
- `fits_measured`: 実測（対象ケース、source hash、profile、環境の記録つき）が制限以下だった場合。実測した範囲を超えた一般化を主張しない。
- `estimated`: 測定モデルと仮定を明示した推定で制限以下が見込まれる場合。モデル名と前提を表示し、断定として扱わない。
- `unknown`: 上記のいずれも成立しない場合。unknownを高確率として扱わない。

超過方向も同じ証拠基盤で第一級に評価し、fitカテゴリに丸め込まない。

- `guaranteed_exceeds`: 健全な（証明つきの）下界が制限を超えることが示せる場合。上界が制限を超えても実際の超過は断定せず、不確定として扱う。
- `measured_exceeds`: 記録したケース集合の実測（またはrunnerが制限失敗と分類したケース）が制限を超えた場合。
- `estimated_concern`: 明示した推定モデルが制限超過・懸念を示す場合。証明として扱わない。
- `insufficient_evidence`: 上記のいずれの証拠も使えない場合。制限未宣言・単位不一致の証拠は比較せず不確定に留める。

fit方向と非fit方向の証拠は併記し、証拠基盤の順位（健全なbound > 実測 > 推定モデル）で矛盾を解決する。条件付き提出の資源条件は、方針で要求するカテゴリまたは「いずれかのfitカテゴリ」（`ac-fit` の `FitRequirement::AnyFit` / `Category`）で表現し、`ResourceFit` / `FitAssessment` の証拠一覧に対して評価する。カテゴリ要件は、要求基盤のwithin-limit証拠が存在し、同等以上の順位のexceed証拠に矛盾されない場合にのみ満たされる。実測・推定がない場合の提出方針は明示設定に従う。既存のAC-19（有用な上界の厳密な数え方）と ADR-0010 の直交モデルは緩和しない。新しい予測モデルの成立性と採否は別の設計判断とし、見せかけの精度を作らない。

## 9. 対話型問題の仕様

### 9.1 手動対話実行

- solverのstdin / stdoutを逐次接続し、利用者は応答を任意のタイミングで入力できる。CLIの別terminalから対話でき、TUIは同じrunの状態と、方向つきtranscript、stderr、終了理由、実行時間・メモリを観測する。TUIから入力する経路は、外部terminal・editorとの並置を壊さない範囲で標準controlにより提供する（入力・送信・EOF・取消・終了を明示する）。
- 入力待ち / 出力待ち / 実行中は、観測可能な範囲で区別する。観測できない内部状態を断定しない。手動入力待ちの時間は利用者の応答待ちとして区別し、公式TLEと断定しない。
- flush / pipe buffering、入力待ちtimeout、全体timeout、EOF、異常終了、出力制限、cancel、子プロセス回収を扱う。入力・出力・診断（stderr）を混同しない。
- 自動保存時の自動テストは手動対話入力を要求しない。明示的な対話runと、自動実行可能なreplay / interactorを区別する。
- 対話runの状態・方向付きtranscript・終端・手動入力待ちは、batch runと同じdaemon event/snapshot契約（§10.1）で観測面へ配信する。対話の手動操作は自動テストをblockしない。

### 9.2 対話ケースとreplay

- 対話ケースは単位のcase root配下の `interactive/<name>/` に置く(single-packageでは `testcases/<unit>/interactive/`、per-problemでは `<unit>/testcases/interactive/`)。turn列（方向、本文、記録時の順序）、由来（手動実行の記録であること）、使用したsolverのhashを記録する。batch型の `.in` / `.out` とは別形式とし、混ぜない。
- replayは記録した利用者応答を、solver出力が記録したturn順序と照合しながら与える。solver出力が記録から逸脱したら停止し、逸脱したturnを報告する。replayの一致は「記録した手動実行を再現できた」ことを意味し、正しいinteractorによる判定や公式ACを意味しない。
- 利用者指定のinteractor、または公式提供interactorを接続できる境界を設ける（実行予算、出典、対象規約をchecker指定として記録する）。公式interactorがなくても手動対話は利用できる。

### 9.3 対話の判定分類

I-28の分類を用いる。未検証の手動対話をPASSにしない。自動テスト・条件付き提出では、対話検証の能力（replay可能か、interactorがあるか）と必要ケースを明示し、手動対話の終了だけで自動提出条件を満たしたと扱わない。

## 10. 狭幅の常時観測TUI設計

### 10.1 役割と同期

- TUIは、対象・source path、解析、テスト、提出の縦方向の観測面である。公式問題本文は表示しない（§1）。
- 同一projectのdaemonを唯一の実行状態正本とする。TUIはCLI / TUI / 外部editorの起点を問わず、同一単位とsource bindingに対応する取得・spec・ケース・snapshot・解析・build/test・submit trackingの状態を購読・同期する。render・画面入場・キー操作を実行発火条件にしない。
- 別terminalから `ac test` / `ac analyze` / `ac submit`（fixture検証時）を行ったら、起動済みTUIに受付・実行中・部分結果・終端が対象選択以外の操作なしで反映される。反映にはdaemonのevent購読を用い、欠落（seq gap）や再接続時はsnapshot再取得で回復する。常時高頻度pollingは追加しない。
- 最後のテスト結果はdaemonに永続化し、再取得可能にする（現行の同期呼び出しの戻り値だけに依存しない）。
- 選択単位を非同期完了で勝手に変更しない。別単位の進捗は競技概要への反映に限る。TUIを閉じてもjobは継続し、再起動・再接続で最新snapshotを復元する。通信断中はlast-knownをstaleと示す。
- 静的な問題条件（制限、制約、IO、sample参照）は、外部test / analysisの実行中でも再参照できる。完了通知がfocus・scroll位置を奪わない。

### 10.2 構成

上から「対象・実source path」「解析」「テスト」「提出」の順を基本とする。機能別タブで排他切替しない。横並び3カラムは強制しない。

- 対象行: 単位名、公式URL（ある場合）、sourceのproject相対path、鮮度（source generationとstale表示）、同期状態（stale時のみ強調）。
- 解析節: 制約とIOの要約（I-07〜I-09）、sample件数（I-10 / I-11）、型候補（I-18）、静的な計算量・資源見積りとその根拠（I-17）。制限値（I-05 / I-06）と実測はここに置かず、テスト節の制限・実測対比へ集約する（#496 D2）。詳細は対象を保持したまま展開する。
- テスト節: 制限（I-05 / I-06）、build結果（I-13）、比較合格 / 失敗 / 未実施の集計（I-14）、ケース行（種別、名前、判定）、失敗ケースの詳細（I-15）への入口、実測時間・メモリの最大値（I-16）と制限に対する距離・超過・適合カテゴリ（I-19）。I-16は狭幅でも確認できる要約として常時表示し、ケース別の内訳は詳細へ置く。静的な資源超過の見込みは解析節の根拠（I-17）へ接続する。
- 提出節: 方針（I-21）、適格性と阻害条件（I-22）、最新intentと公式判定（I-23 / I-24）、履歴への入口。
- 進捗ゲージは実測可能な件数に限る。不明総数はspinnerに頼らず、経過時間とphaseで示す。固定の工程順や完了率を捏造せず、解析未完了でもテスト可能であること、テストと解析の並行、過去提出と最新sourceの独立性を表現する。

### 10.3 寸法と密度

- 既存の60x20 / 80x24 / 100x30 / 120x36を維持する。120x36全画面を基本形にしない。横幅拡大での多欄化は任意であり必須ではない。
- 60x20未満については、editorと並置する実用下限を実測して決める。設計上の候補段階は次のとおりとし、数値は実装Issueの実測で確定する。
  - 標準（60超）: 縦1カラム。節ごとに要約行と展開行を持ち、focus中の節を優先して行を配分する。
  - 狭幅（40〜60を想定）: chromeを最小化し（marginなし、header1行）、対象行と各節の要約だけを常時表示、詳細は全幅overlayで開く。
  - 極小（上限未満）: 対象行、同期状態、各節の1〜2行要約に縮退する。縮退しても、対象・鮮度・失敗理由は失わない。
- 各段階で、折返し / scroll、overflow時のfocus保持、resize時のfocus・scroll維持を共通契約とする。画面を開閉したり別機能へ遷移したりせずに主要情報を再確認できることを受入条件とする。

### 10.4 control

- 通常フローは、キー暗記・Help / Palette検索・vimキー・数字タブに頼らず、画面上の意味の分かるfocus可能controlと標準キーで完遂できる。矢印で選択、左右でtab / radio等の適切な操作（問題選択や節内の選択肢がある場合）、Tab / Shift+Tabで節間移動、Enter / Spaceで展開・決定、Escで戻る、をcontrol種別とfocusに応じて一貫して定義する。
- 節（解析 / テスト / 提出）はTab / Shift+Tabの移動対象とし、節内の要素は矢印で移動する。非同期完了はfocus、scroll、選択を奪わない（現行のテスト完了時の自動再選択とsubmit previewの自動overlay表示はこの原則に従って見直す）。
- shortcutは同一actionへの任意の短縮経路であり、主導線を代替しない。mouseは必須操作の唯一の経路にしない。
- text入力は文字・カーソル操作を保護する。focus / selection / disabled / activeを区別し、色だけに依存しない。

## 11. AHC（Heuristic）への適用

AHCは独立domainを維持する。常時観測の原則（対象・候補、評価、比較、提出適格性の同一面での観測、daemon同期、鮮度の分離）は適用するが、Algorithmの「全sample比較PASS」や資源適合の推定を一律に適用しない。問題条件・評価/比較・提出の常時観測として、候補・seed・score・holdout・提出適格性の情報を台帳の対応項目で扱う。

### 11.1 現行基盤との対応

設計を実装へ渡すため、現行コードの再利用範囲を明示する。

| 領域 | 再利用 | 変更・新規 |
|---|---|---|
| project境界・安全性 | `ac-services` のProjectPaths、symlink拒否、0700、子プロセスの環境遮断 | 単位ファイル（problem.toml / spec.toml / unit.json / template）の追加 |
| session / rules | SessionRuntime、SQLite永続化、規約・時間窓のunknown保持 | sessionを作業単位の必須前提から外す。終了済みsessionのworkspaceも解決可能にする |
| 問題同一性 | `ProblemReference`（CLIの引数解釈）、workspace.json対応表 | `ProblemRef{contest, task}` の値型をdomain下層に1つ置き、現在の文字列の重複を集約する。WorkspaceMetaの単一contest前提は単位bindingへ移す |
| source binding | Cargo配置規約、snapshot hash | binding記録（実path・言語/profile参照・fingerprint）を永続化し、test/run/analyze/submitが共通に使う |
| ケース | testcases/ の発見規則、samples/systemのsidecarと管理対象管理、YAML取込 | ケース登録簿（由来・比較可否・hash）。現行はディレクトリ名推論のみ |
| 実行 | JobManager、runner、比較3方式（exact/token/float）、実測（wait4 rusage） | 実行結果の永続化（現行はIPC戻り値のみ）、peak RSSの単位正規化（macOS bytes / Linux KiB の差を吸収し、台帳 I-16 の単位を明示する）、特殊判定checker、対話runner |
| 制限 | statement文字列からの解析、`ProblemSpec.limits` | 制限の正本を一本化する（現行はrunnerとspecで別々に読む）。手動overrideの適用点もここに置く |
| daemon / IPC | transport、単一インスタンス、peer認証、hash鍵つき自動準備と解析watcher（1秒poll） | EventLog→EventHubの橋渡しと発行点、テスト結果の再取得method、単位snapshotの取得方法。watcherの対象を自動テストへ拡張 |
| 提出 | SubmissionPipeline一式（固定bytes、intent、単一POST、不明時照合、Turnstile broker） | `SubmissionTarget` の必須contest/problem文字列と未型付きsession参照を、任意attachment＋作業単位IDへ。方針評価点（§7）の追加。`ac-algorithm` の骨格Submission型はpipelineと二重であるため、採用時にどちらか一方へ寄せる |
| 静的解析 | ac-spec / ac-max / ac-iogen / ac-binding / ac-resource / llbc 系一式、直交する保証軸 | spec→GenSpec投影、制限との適合判定（§8.2）、型候補の推論（§8.1。現行は抽出器規則とiogenのusize経験則のみ） |
| AHC | ac-heuristic一式、manifest pin、trial永続化 | 作業単位との同一性接続のみ。意味論は変更しない |

## 12. 移行と互換性

- 既存contest workspaceと公式bindingは非破壊で移行する。workspace.json の対応情報（format_versionつき）を単位の official 付加情報と unit.json へ写し、既存Cargo manifest、`compete.toml`、生成・手動ケース資産は書き換えない。
- 既存CLI / JSON互換、既存の階層コマンド、submitの固定bytes・不明時照合・出典と証跡、競技規約とAI自律の禁止は維持する。新しい入口は同じuse case / serviceを呼び、別のIPCやテストエンジンを作らない。
- 単独問題・終了済みworkspaceも同じbindingで扱い、公式参加の有無でローカル操作（表示・編集・テスト・解析）の可否を変えない。
- daemon停止中の保存は次回操作で検出する既存契約を、自動テスト（§6）にも適用する。

## 13. 受入シナリオ

| ID | シナリオ |
|---|---|
| L01 | 完全ローカル: 公式接続なしで単位を作成し、手動ケースだけと比較テストが成立する。offlineで外部通信0、認証要求0。 |
| L02 | 公式3経路: 単独公式問題、公式contest、非接続大会が同じbindingで扱われ、偽のcontest / session / URLが生成されない。 |
| L03 | 部品独立性: ケースのみ（sourceなしでケース確認）、制約のみ（生成・型候補）、sourceのみ（build / 解析の縮小）、の各部分成立と、欠損状態の区別。 |
| L04 | 手動specとoverride: 手動spec・制限overrideが出典つきで扱われ、再取得後も保持され、矛盾が示される。 |
| L05 | テンプレート: 初回生成にだけtemplateが適用され、適用元・版・hashが記録される。既存sourceのある単位への無断上書き0、adoptで既存ファイル保持。 |
| L06 | 保存時テスト: 外部editor保存で最新snapshotの自動テストが走り、連続保存では最新世代だけがcurrentになり、旧hashの結果はstaleと示される。daemon停止中の保存も再開時に最新版だけ対象になる。 |
| L07 | 条件付き提出: (a) test-onlyで送信0、(b) 必要テスト全件成功でfixture送信が1回だけ行われ再確認dialogなし、(c) overrideで例外だけ確認して送信。条件失敗・対象不一致・認証失効・期限不明で自動送信0、重複POST 0、送信結果不明時は履歴照合され再送0。 |
| L08 | 資源適合と型候補: 実測・推定・unknownの区別、確率%表示0。型候補は根拠つき候補として示され、既存コードの自動書換え0。 |
| L09 | 対話: 別TTYから手動対話を実行し複数turnの応答→終了→記録保存→replay一致を確認する。逸脱時は停止・報告され、誤PASS・誤提出0。入力待ち時間と公式TLEの混同0。 |
| L10 | 並置同期: 起動済み狭幅TUIを横に置き、別TTYのCLI / 外部editor保存の結果が対象選択以外の操作なしで反映される。反映遅延を実測し、focus・scroll・選択単位が奪われない。 |
| L11 | 狭幅実測: 60x20未満を含む段階ごとの寸法で、対象・鮮度・失敗理由・次操作が確認できる。下限と縮退を実測で確定する。 |
| L12 | AHC: 候補評価・比較・提出適格性が同じ観測原則で扱われ、Algorithmの全sample PASSや資源推定が一律適用されない。 |

提出の実POSTは行わない。fixtureでのみ検証する。実利用評価（操作数、待機、介入、注意の切替回数）は #457 の最終受入に統合する。

## 14. 実装分割

本書の確定後に、次のwork unitへ分割してIssue化する。各Issueは受入シナリオIDを参照する。

1. 作業単位bindingと公式付加関係の移行（対象解決、unit.json、移行互換）
2. ローカル資産（手動spec / limits / runner / checker、problem.toml、template）
3. 保存検知と自動テスト（daemonのsnapshot確定、coalesce、世代管理、ダッシュボード連携）
4. 条件付き提出（方針評価、intent状態機械、override、照合）
5. 情報意味論（型候補、資源適合カテゴリ、実測の記録と表示）
6. 対話実行と対話ケース（手動実行、transcript、replay、interactor境界）
7. 常時観測TUIとdaemon event同期（縦方向観測面、寸法段階、無操作反映）
8. 統合受入（並置実利用評価、#457最終受入の改訂）

既存機能で成立する部分（project境界、ケース資産、template pin / adopt契約、§9の自動解析、submitの安全側の床）と、新規能力を要する部分（作業単位aggregate、手動specの編集可能正本、保存時自動テスト、条件付き提出の評価点、daemon eventの発行、対話runner）は、各Issueで区別して引き継ぐ。
