# 競合機能の取り込み(動画重複除去スコープ)設計

日付: 2026-12-16
状態: ドラフト(builder check 前)
関連: `docs/COMPETITIVE-ANALYSIS.md`, `docs/IMPLEMENTATION-LIST.md`

## 1. 意図

imagededup, VDF, difPy, viddupe, fclones, rmlint, rdfind, fdupes, czkawka, dupeGuru の
10ツールをコードレベルで調査した。核心アルゴリズム(グレー+pHash、PDQ、音声指紋の部分一致、
DINOv2、デイジーチェーン分割、BK-tree、確信度フュージョン)は既に競合と同等以上だが、
**レビューUX・選択の自動化・安全な後片付け・設定の永続化・レポート連携・大規模対応・評価**
で遅れている。この設計は「動画重複除去の体験に効く機能」を全部取り込むための方針を定める。

スイート化(czkawkaのような汎用クリーナー集)はしない。

## 2. ゴール / 非ゴール / 反ゴール

### ゴール
- 結果レビューが快適: 比較ビューア、メタデータ比較、フィルタ、列設定、ショートカット、デルタ値
- 選択が賢い: 一括選択プリセット、品質基準の並べ替え、カスタム選択、選択式、auto-keep戦略
- 片付けが安全: 削除方式の選択、ドライラン、リンク置換、ブラックリスト、確認要約、コピー/移動
- 結果を持ち出せる: JSON/CSV/text/fdupes レポートの書き出しと読み戻し、セッション強化
- 大規模コレクションに耐える: レプリケーション数クエリ、デバイス別I/O、増分スキャン、メモリ上限
- 品質を測れる: ラベル付きデータでの評価ハーネス(mAP/NDCG/Jaccard)
- 設定が残る: GUI設定の永続化と設定検索

### 非ゴール(スコープAで見送り)
- czkawka型スイートツール: EXIF除去、不正ファイル名、空ファイル/空フォルダ、一時ファイル、
  壊れたファイル検査、音楽重複、ファイル検索、無効シンボリックリンク
- Web UI / Docker / ヘッドレスサーバ運用(VDF.Web相当)
- 多言語化(UIは英語のまま)、モバイル
- プラグイン機構
- imagededupのaHash/dHash/wHashなど画像専用ハッシュの追加(動画パイプラインでは利得が小さい)
- CNNモデルの選択UI(DINOv2が既にある)

### 反ゴール
- ドライラン・直前再検証なしの破壊的操作を増やすこと
- 既存のCLI/GUI共有コアを壊すこと(`src/lib.rs` の公開モジュールを保つ)
- `samples/` 以外で実動画テストをすること
- 競合のコードをコピーすること(アイデアのみ。VDF=AGPL-3.0, dupeGuru=GPLv3,
  rmlint=GPLv3, rdfind=GPLv2, czkawka/imagededup/fclones/fdupes/difPy/viddupe は各ライセンス)

## 3. 制約

- Rust edition 2024、eframe 0.38 / egui 0.38(glow)、SQLite(rusqlite bundled)、ffmpeg CLI
- 依存追加は最小限。追加候補は `rfd`(ネイティブのファイル/フォルダダイアログ)と
  `trash`(ゴミ箱)、`egui_extras`(公式のegui拡張。表・画像ローダ)。バージョンは egui 0.38 系に揃える
- Windowsで開発するが、コードはクロスプラットフォーム(パスは `PathBuf`、リンクは各OSの制約を考慮)
- 各波の終わりで `cargo test` が緑。既存テストを壊さない
- 実動画の統合テストは `samples/` のみ。ラベル付き評価は `samples/` の既知の関係
  (original/subclip/resized/reencoded/exact_copy/long_*)を使う

## 4. アプローチの比較と採用

| 案 | 内容 | 長所 | 短所 | 判定 |
| --- | --- | --- | --- | --- |
| 1 | ユーザーシナリオ順の垂直スライス(各波でリリース可能) | 常に使える。価値が早く出る。テストを緑のまま保てる | 内部設計の拡張が波をまたぎ、小さな手戻りがあり得る | **採用** |
| 2 | 基盤先行(設定・レポート・キャッシュキー・評価を先に、GUIは最後) | 手戻り最小でテストしやすい | 見た目の成果が最後まで出ない | 不採用 |
| 3 | VDFパリティを地図にする | 漏れが出にくい | VDF固有の複雑さ(DBエディタ等)に引っ張られる | 不採用 |

案1を採用する。理由: 各波が独立にリリース可能で、既存の `docs/IMPLEMENTATION-LIST.md` の
優先順位とも整合し、ユーザー価値が継続的に出るため。

## 5. アーキテクチャ

### 5.1 GUIのモジュール分割(必須の前提)

現在は `src/bin/gui.rs` の単一ファイル(約830行)。今回の機能群で数千行になるため、
`src/bin/gui/` ディレクトリへ分割する(Cargo の `[[bin]] path` を `src/bin/gui/main.rs` に変更)。

```
src/bin/gui/
  main.rs          # 起動、eframe::run_native、テーマ適用
  app.rs           # GuiApp 本体、update/ui、ポーリング
  state.rs         # GuiSettings(永続化つき)、AppState、SelectionUndoStack
  results_view.rs  # 結果テーブル(列設定、ソート、フィルタ、グループ展開)
  compare_view.rs  # サムネイル比較ビューア(差分オーバーレイ、ズーム/パン、ホバー)
  metadata_view.rs # メタデータ比較ウィンドウ
  selection_ui.rs  # 一括選択、カスタム選択ダイアログ、品質順ダイアログ
  expression_ui.rs # 選択式ビルダー(プリセット・履歴)
  actions_ui.rs    # 削除方式選択、確認要約、ドライラン、コピー/移動、ブラックリスト
  settings_ui.rs   # 設定ウィンドウ + 設定検索
  widgets.rs       # 共通部品(省略パス、バッジ、トースト、進捗オーバーレイ)
```

### 5.2 新しいコアモジュール(`src/`)

| モジュール | 役割 |
| --- | --- |
| `settings.rs` | `GuiSettings`(root, profile, dark_mode, 列設定, フィルタ, 品質順, 参照フォルダ, セッションパス…)のserde定義と読み書き |
| `report.rs` | `ReportData` と JSON/CSV/text/fdupes の書き出し・読み込み |
| `expression.rs` | 選択式の字句解析・構文解析・評価(純粋関数) |
| `actions.rs` | 操作計画(`FileAction`)と実行(ドライラン対応)、ドライランJSONレポート |
| `thumbnail.rs` | 動画フレーム→RGBA、差分画像生成、キャッシュキー |
| `eval.rs` | 評価指標(mAP, NDCG, Jaccard) |

既存モジュールの拡張: `config.rs`(serde derive), `quality.rs`(基準リスト),
`selection.rs`(選択プリセットとカスタム選択プラン), `quarantine.rs`(シンボリックリンク、
ゴミ箱、完全削除)、`session.rs`(設定スナップショット)。

### 5.3 設定の永続化

- `Config` と `GuiSettings` に `#[derive(Serialize, Deserialize)]` + `#[serde(default)]`
- 保存先: カレントディレクトリの `videoduplicate_gui.json`(DBと同じ場所。CLIは対象外)
- 形式はJSON(serde_jsonは既存依存。TOMLのためだけに依存を増やさない)
- スキーマバージョン番号を持ち、読めない項目はデフォルトに落として警告トースト
- 設定ウィンドウの各行は宣言的なリストで持ち、検索ボックスで絞り込む(VDFの設定検索相当)

### 5.4 並行処理のパターン

既存の `scan_rx`(mpsc + worker thread)と同じ形を踏襲:
- `thumbnail_rx`: 比較ビューア用サムネイル生成
- `action_rx`: コピー/移動/削除の進捗
- 進捗は `Progress { done, total }` をチャネルで送り、UIは毎フレーム `try_recv`

### 5.5 サムネイルのキャッシュ

- 保存先: 既存の SQLite キャッシュに `thumbnails` テーブルを追加
  `(path TEXT, mtime INTEGER, size INTEGER, at_seconds REAL, width INTEGER, height INTEGER, rgba BLOB)`
- キーは `(path, mtime, size, at_seconds)`。ファイルが変われば自動的に再生成
- メモリ上は `egui::TextureHandle` をパスごとにLRUで保持(上限は設定可能)

## 6. 波ごとの設計

各波の受け入れ基準は「その波の機能がGUIとCLI(該当する場合)から使え、テストがある」。
出典はコードで確認した機能名。

### 波1: レビュー体験(規模: L)

| 機能 | 出典 | 設計 |
| --- | --- | --- |
| 設定の永続化+設定検索 | VDF `SettingsFile`, `SettingsSearch` | 5.3 の通り |
| 比較ビューア(サムネイル並列・差分オーバーレイ・ズーム/パン・ホバー差分) | VDF `ThumbnailComparerVM`, `DifferenceMap`, `ZoomPanPresenter` | `thumbnail.rs` でフレーム抽出と差分RGBA生成。`compare_view.rs` は egui の `Image` と UV rect でズーム/パン。差分は増幅+赤系カラーマップ |
| メタデータ比較ウィンドウ | VDF `MetadataCompareVM` | `probe.rs` の情報をグループ内で表にする(解像度・コーデック・ビットレート・FPS・長さ・サイズ・更新日時) |
| 結果フィルタ(パス含む/含まない、サイズ範囲) | VDF `MainWindowVM_Filter` | 表示時の絞り込み。設定に永続化 |
| 列の表示設定・ソート・コンパクト行 | VDF `ResultsSortMode`, czkawka列設定 | `egui_extras::TableBuilder` で結果テーブル化。列メニューで表示切替、ヘッダクリックでソート |
| デルタ値表示(キーパー基準の差分) | dupeGuru | メタデータ列の差分を表示するトグル |
| 重複のみ表示トグル | dupeGuru | グループ内の重複行だけに畳む |
| キーボードショートカット | VDF `KeyboardShortcutDefaults` | Ctrl+↑/↓ グループ移動、Space チェック、Alt+K 残して次へ、F2 リネーム、Delete 削除(要確認)、Ctrl+Z 選択Undo。再割当は今回の範囲外(固定) |
| 選択Undo | VDF `BeginSelectionUndoBatch` | `SelectionUndoStack`(スナップショットのスタック、上限50) |
| パスの中央省略+ツールチップ | VDF `MiddleEllipsisTextBlock` | `widgets.rs` の共通部品 |

### 波2: 選択と自動化(規模: L)

| 機能 | 出典 | 設計 |
| --- | --- | --- |
| 一括選択プリセットの拡充 | czkawka `selection_*` | `selection.rs` に純粋関数: 最大/最小サイズ・解像度・最新/最古・最短/最長パス、および「〜以外」。テスト付き |
| 品質基準の並べ替え/無効化ダイアログ | VDF `QualityOrderVM` | `quality.rs` を基準リスト(`Resolution, Bitrate, Codec, Fps, Duration, DateModified`)に拡張。順序は設定に永続化し、BESTバッジと推奨キーパーに反映 |
| 最低品質を自動チェック | VDF `CheckLowestQualityCommand` | 選択プリセットとして実装 |
| カスタム選択ダイアログ | VDF `CustomSelectionData` | 条件構造体と純粋なプラン関数(`ComputeCustomSelection` 相当)。UIはダイアログ |
| 選択式(Expression Builder) | VDF `SelectionExpression` | `expression.rs`: 文法 `expr := term (('&&'|'||') term)*`, `term := '!'? '(' expr ')' | field op value`。フィールド: size, duration, width, height, bitrate, similarity, path, name, mtime。比較: `== != < > <= >= contains matches`。プリセットと履歴を設定に保存 |
| auto-keep戦略(best/smallest/oldest/newest) | viddupe, difPy | 選択プリセットとして実装。best は品質順ダイアログの順序を使う |

### 波3: 安全な後片付け(規模: L)

| 機能 | 出典 | 設計 |
| --- | --- | --- |
| 削除方式の選択 | VDF, czkawka, dupeGuru | `actions.rs` の `FileAction`: `MoveToQuarantine`(既存), `MoveTo(PathBuf)`, `CopyTo(PathBuf)`, `Trash`, `DeletePermanently`, `LinkHard { keeper }`(既存), `LinkSym { keeper }`, `Blacklist`, `RemoveFromResults` |
| ドライランJSONレポート | VDF `CleanupDryRunReport` | 操作計画をJSONで書き出す(グループ別の節約見込みバイト数、理由、keep/remove一覧)。破壊操作の既定はドライラン |
| 確認要約 | czkawka | 「N件/Mグループ」「全件選択されたグループ」警告をダイアログに表示 |
| コピー/移動(進捗付き) | VDF, czkawka | 宛先は `rfd` のフォルダ選択。進捗オーバーレイ |
| ブラックリスト管理 | VDF `BlacklistManagerVM`, dupeGuru ignore list | 既存の ignored_pairs を一覧・解除できるUI |
| 存在チェック | VDF, dupeGuru | スキャン後に消えたファイルを選択 |
| リンク置換の拡張 | VDF, rdfind, fclones | ハードリンク(既存)にシンボリックリンクを追加 |
| ゴミ箱/完全削除 | dupeGuru, viddupe | `trash` crate。完全削除は明示チェック+二段確認+監査ログ |

### 波4: 持ち出せる結果(規模: M)

| 機能 | 出典 | 設計 |
| --- | --- | --- |
| レポート形式(text/JSON/CSV/fdupes)の書き出し | fclones `report.rs` | `report.rs` に `ReportData{version, root, generated_at, settings, entries, groups, partial_groups}` と `write_report(format, path)` |
| レポートの読み戻し | fclones `TextReportReader`, `JsonReportReader` | `read_report(path) -> ReportData`。CLI `show-session` とGUI「レポートを開く」で再利用 |
| 削除スクリプトの生成 | rmlint | チェック済み項目からシェルスクリプト(rm/mv)を生成 |
| セッション強化 | dupeGuru, VDF | 既存 `session.rs` に設定スナップショットと部分一致グループを保存(部分一致は既にあり) |
| HTMLエクスポート | dupeGuru | P2。テーブルの静的HTML |

### 波5: 大規模対応(規模: M)

| 機能 | 出典 | 設計 |
| --- | --- | --- |
| レプリケーション数クエリのGUI化 | fclones `--unique/--rf-over/--rf-under/--keep` | 既存 `replication.rs` をGUIに露出(unique / keep N / under-replicated) |
| デバイス別I/O | fclones, rmlint | 既存 `device.rs` を scan の並列度に配線(HDDは逐次1本) |
| 増分スキャン | rmlint `--newer-than-stamp` | スタンプファイル(mtime)を保存し、キャッシュ命中で未変更をスキップ |
| メモリ上限 | rmlint, fclones | サンプル保持に上限を設け、超過時は類似度行列をチャンク処理 |
| レポート再入力パイプライン | fclones | 波4の `read_report` をCLIパイプとして使えるようにする(`videoduplicate report <cmd> <file>`) |
| 読み取りスロットリング | rdfind | P2。スキャン間スリープ設定 |

### 波6: 品質評価(規模: S-M)

| 機能 | 出典 | 設計 |
| --- | --- | --- |
| 評価ハーネス(mAP/NDCG/Jaccard) | imagededup `evaluation.py` | `eval.rs` に純粋関数。`samples/` の既知の関係を正解マップにした統合テスト(`#[ignore]` で既定はスキップ、`cargo test -- --ignored` で実行) |
| 重複画像のプロット | imagededup `plotter.py` | 見送り(コンソールで十分。GUIの比較ビューアがある) |

### 波7(任意): 動画最適化(規模: M)

| 機能 | 出典 | 設計 |
| --- | --- | --- |
| 黒帯/静止部分のクロップ | czkawka `video_optimizer` | ffmpeg で検出→クロップ。結果は新しいファイルとして書く(元は残す) |
| ノイズ除去付き再エンコード | czkawka | P2。画質設定と保存先の選択。破壊的操作にしない |

## 7. 決定済みの設計判断(私のコール)

- 設定はJSON(`serde_json` 既存依存)。TOMLのためだけに依存を増やさない
- GUIは `src/bin/gui/` に分割。`[[bin]] path` を変更する
- 結果はテーブル(`egui_extras::TableBuilder`)。列設定・ソートと相性が良い
- 選択式は小さなパーサ(`expression.rs`)で、文法は上記に制限。評価は純粋関数
- サムネイルはSQLiteにRGBA blobでキャッシュ。メモリ上はLRU
- 破壊操作の既定はドライラン。実行時も既存の `move_to_quarantine_if_unchanged` と同様に
  size+mtime を再検証する
- ショートカットは固定(再割当は今回の範囲外)
- `rfd` / `trash` / `egui_extras` を追加する(バージョンは egui 0.38 系)

## 8. 検証方法

- 各波の終わりに `cargo test`(全既存テスト+新規テスト)
- 純粋ロジック(選択プラン、式、レポート往復、評価指標)はユニットテスト
- GUIは手動起動+スクリーンショットのピクセル解析で確認(テーマ修正時と同じ方法)
- 実動画の統合テストは `samples/` のみ。評価ハーネスは `#[ignore]`
- 破壊的操作は隔離フォルダ+tempdirでテスト(`quarantine.rs` の既存方針)

## 9. リスク

- eguiテクスチャのメモリ肥大(大量サムネイル) → LRU上限とSQLiteキャッシュ
- ffmpeg起動コストが高い → ワーカースレッド+キャッシュで緩和
- 選択式パーサの複雑化 → 文法を限定し、UIは後回しにできる構造にする
- スコープ膨張(「全部」の誘惑) → 波の外の機能は足さない。非ゴールを守る
- ライセンス混入 → 競合コードは読むだけでコピーしない

## 10. ビルダーに残すこと

- 各画面の正確なeguiウィジェット構成、関数の分割、状態遷移の詳細
- 列ごとの型とソートキー、テーブルの仮想化の要否
- サムネイル生成の ffmpeg 呼び出し詳細(既存 `sample.rs` の再利用形)
- 各波のテストケースの列挙と、推定工数の内訳
- 既存 `docs/IMPLEMENTATION-LIST.md` の項目との対応表の更新

## 11. ビルダーチェックの質問への回答

### ユーザーが決定したこと

- **U-1 キーパーの意味論 → (c)**: グループごとに明示的なキーパーを指定でき、未指定時は
  品質順で最良のメンバーをキーパーとする。`movable_paths`・`select_all_but_keeper`・
  デルタ列・`--keep N`・BESTバッジはすべて「実効キーパー」に従う。
  `SessionGroup` にはキーパーを保存し(serde default は先頭パスで後方互換)、
  GUIの各行にキーパー指定のラジオを置く
- **U-2 部分一致グループの扱い → (a)**: 表示のみのまま。selection/actions のコアに
  2つ目のグループ型は入れない。ソースは常にキーパー。将来の拡張候補として残す

### 私のコール(確定)

1. **メディア属性**: `ScannedEntry` に width/height/codec/bitrate/fps を `Option` で追加。
   キャッシュはスキーマバージョンを上げ、既存行は未設定のまま(必要時に再probe、その結果を保存)。
   `SessionEntry`/`ReportData` にも同じ属性を含める
2. **品質基準の意味論**: 辞書式。有効な基準を順に比較し、最初に差が出た基準で決める。
   向きは Resolution=面積降順、Bitrate=降順、Fps=降順、Duration=降順、
   DateModified=新しいほど良い、Codec=固定のランク表(h265 > av1 > vp9 > h264 > その他
   はドキュメントの表で明示)。無効化した基準は比較から除く
3. **操作の安全契約**: 新しい全ファイル操作は「計画 → サイズ+mtime再検証 → グループごとに
   最低1本保護 → 実行」を通る。新規の一括操作はドライランが既定。既存の
   「.duplicates へ移動」は既に確認+再検証+Undoがあるため現行フローのまま。
   `FileAction` はグループ計画(キーパー付き)の単位で、`Blacklist` はペア単位の永続化、
   `RemoveFromResults` は表示のみ(再スキャンで戻る)
4. **レポートとセッション**: `SessionData` は後方互換のため残し、`show-session` もそのまま。
   `ReportData` は JSON の完全往復用のスーパーセット(設定スナップショットを含む)。
   text/fdupes は書き出し専用(損失あり)、CSV は読み戻し可能。読み込んだレポートは
   wave 4 では表示専用(操作可能化は範囲外)
5. **増分スキャン**: スタンプは DB に保存した最終成功スキャン時刻。「前回以降に変更された
   ファイルだけ probe する」フィルタとして実装し、古いファイルもキャッシュ経由で比較対象に
   残す(結果を欠落させない)。既定はオフ
6. **スキャンの並列化**: wave 5 に含める。ワーカープール+ワーカーごとのSQLite接続
   (WALモード)で probe を並列化し、結果は最後にパスで決定的に並べる。
   `device::effective_parallelism` を配線する。キャッシュの並行性テストを追加する
7. **選択式の意味論**: `similarity` はグループの類似度(100 - difference)。`> 90` は
   差分10%未満を意味する。`matches` はglob(正規表現依存は増やさない)。
   `path` の比較は Windows では大文字小文字を無視する
8. **カスタム選択**: マッチした項目を選択し、グループごとに最低1本は未選択に残す。
   「チェック済みグループを除外」オプションを付ける
9. **評価ハーネス**: クエリは各サンプルファイル、ランキングは類似度によるペア全候補。
   正解は `samples/` の既知の関係から構築(reencoded/resized/exact_copy = 関連度2、
   subclip/long_clip = 関連度1、unrelated = 0)。mAP/NDCG はペアランキングで計算し、
   Jaccard は検出グループ集合と正解グループ集合で計算する
10. **設定の優先順位**: 読み込み時は `GuiSettings` が正で、その中の `Config` スナップショットが
    スキャン設定。プロファイルを選ぶと即座に `Config` に反映して保存する。
    保存されたプロファイル名はUI表示用で、`Config` と食い違った場合は `Config` を優先する
