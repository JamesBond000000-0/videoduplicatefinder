# 優先バッチ + 視覚指紋選択 設計

日付: 2026-12-17
状態: 実装済み(2026-12-17、タスク1〜12)
関連: `docs/superpowers/specs/2026-12-16-competitive-parity-design.md`, `docs/IMPLEMENTATION-LIST.md`

## 1. 意図

10ツールのコード調査レポートで「最優先(高効果・低〜中コスト)」とされた8項目と、
「複数ハッシュ対応」のうちユーザーが選んだ **視覚指紋(比較アルゴリズム)の選択** を、
1つの波としてまとめて実装する。既存の競合パリティ設計の波構成を引き継ぎ、
各タスクが独立にテスト緑のまま完了できる垂直スライスに分割する。

## 2. ゴール / 非ゴール / 反ゴール

### ゴール
- 比較の回転耐性(0/90/180/270°、既存の鏡像オプションと組み合わせて最大8方位)
- スキャン時フィルタ(サイズ範囲、除外ディレクトリ、深さ、隠しディレクトリ)
- ハードリンク(inode/dev または Windows file ID)の折りたたみ
- ゴミ箱 / 完全削除 + dry-run(実行前の操作計画表示)
- スキャンの並列化(デバイス種別に応じた並列度)
- JSON / CSV レポート出力
- キャッシュ保守(prune / clear / vacuum)のCLI公開
- クロスボリュームの move フォールバック
- 視覚指紋の選択: Grayscale / pHash / AHash / DHash / WHash / PDQ(GUIドロップダウン)

### 非ゴール
- ファイル内容ハッシュの選択(blake3 / xxh3 / crc32 / sha256)は今回やらない
  (ユーザーの選択: 視覚指紋のみ)
- 音楽タグモード、フォルダ重複ダイジェスト、Web UI、多言語化
  (既存パリティ設計の非ゴールを踏襲)
- 指紋のビット長可変(8/16/32/64)とリサイズフィルタ選択は 64bit 固定の後に回す
- PDQ の回転対応(`docs/IMPLEMENTATION-LIST.md` M4-3 のまま)
- マルチルート走査(単一ルート+参照フォルダの現行モデルを維持)

### 反ゴール
- dry-run と直前再検証なしの破壊的操作
- 指紋の切り替えでキャッシュ全消しを強いること(64bit系はグレーフレームから導出)
- `samples/` 以外で実動画テストをすること
- 競合コードのコピー(アイデアのみ)

## 3. 制約

- Rust edition 2024、eframe/egui 0.38(glow)、rusqlite bundled SQLite、ffmpeg CLI
- 追加依存: `trash`(ゴミ箱)、`same-file`(walkdir が既に間接依存)。
  並列化は `std::thread` で行い、rayon は増やさない
- `Config` は `#[serde(default)]` を保ち、既存フィールドは削除しない
- `src/lib.rs` の公開モジュール構成を保つ(追加のみ)
- 実動画テストは `samples/` のみ。各タスク終了時に `cargo test` が緑

## 4. アプローチ

### 4.1 視覚指紋の選択

| 案 | 内容 | 長所 | 短所 | 判定 |
| --- | --- | --- | --- | --- |
| A | `FingerprintKind` を `Config` に持ち、比較時に分岐。64bit系は保存済み32×32グレーから導出、PDQは既存 `pdq_samples` を使う | キャッシュ変更なし・実装小・UIが自然 | 指紋ごとのサンプル数最適化はできない | **採用** |
| B | スキャン時に各指紋を事前計算してキャッシュに列を追加 | 再比較が速い | スキーマ変更・ストレージ増。導出は元々軽量 | 不採用 |
| C | 指紋ごとに別スキャン(PDQ方式を全指紋へ) | 各指紋に専用サンプリング | ffmpeg 再実行で高コスト | 不採用 |

A を採用する。理由: 64bit系は同一の32×32グレーから決定論的に導出でき、
PDQ は既に専用テーブルとキャッシュ経路があるため、選択は「比較時の分岐」だけで済む。

### 4.2 バッチの進め方

既存パリティ設計と同じ **垂直スライス**(タスク単位で独立に緑にできる)を採用する。
各タスクは小さく、途中で止めても壊れない。

## 5. アーキテクチャ

### 5.1 指紋モデル

- `config.rs`:
  ```rust
  #[serde(rename_all = "snake_case")]
  pub enum FingerprintKind { Gray, PHash, PDQ, AHash, DHash, WHash } // Default = Gray
  ```
  `Config` に `pub fingerprint: FingerprintKind` を追加。
  既存の `use_phashing` / `combine_grayscale_and_phash` は後方互換のため残し、
  **`fingerprint != Gray` のときは `fingerprint` が優先**される規則を明文化する。
- `fingerprint.rs` に追加(すべて32×32グレーから決定論的に計算、64bit固定):
  - `pub fn ahash(gray: &[u8]) -> u64` — 4×4ブロック平均で8×8に縮小し、全体平均より大きいビットを立てる
  - `pub fn dhash(gray: &[u8]) -> u64` — 9×8を等間隔サンプルし、隣接列の大小でビットを立てる
  - `pub fn whash(gray: &[u8]) -> u64` — 2段の2次元Haarで8×8 LL係数を得て、中央値より大きいビットを立てる
  - `pub fn hash_for(kind: FingerprintKind, gray: &[u8], phash: u64) -> u64`
- `compare.rs`: `compare_direction` が `config.fingerprint` で分岐する。
  AHash/DHash/WHash は `SampleSet.gray` から導出して Hamming 距離を計算し、
  **既存 `compare_phash` のクォーラム機構をそのまま再利用**する(64bit同士の比較のため)。
  PDQ は `pdq_scan::compare_pdq_entries` に委譲する(GUIでは下記 5.2)。
  BK-tree の候補削減は **有効な指紋のハッシュから再構築**する(AHash等で pHash の木を
  使うと本物の重複を取りこぼす)。`compare_rotated` が有効なときは削減を無効化する
  (正しさ優先。O(n²×方位)は許容する)。
- 既存 `Profile` プリセットは `fingerprint` を設定するように同期する
  (Default→Gray, PHash→PHash, Combined→Gray+PHashの併用は現行どおり, PartialClips→Gray)。

### 5.2 PDQ の GUI 合流

GUI で PDQ を選んだときだけ、スキャンワーカーが通常スキャンの後に
`pdq_scan::scan_pdq`(512×512サンプリング、`pdq_samples` にキャッシュ)を実行し、
`compare_pdq_entries` の結果を `NearDuplicateGroup { paths, difference }` に変換する。
**PDQ 選択時は通常の類似グループの代わりに PDQ グループを表示する**(重複グループが
2系統あると、キーパー・選択・`ActionPlan` が同じファイルを二重に扱うため)。
メタデータ・キーパー解決はパス一致で `ScannedEntry` に紐付ける(見つからなければ facts 未取得)。
**PDQ パスは既存の `files` 行を上書きしない**(`pdq_samples` のみ書く。`scan_pdq` が
upsert している場合は取り除く)。そうしないと次回スキャンでグレーサンプルが
非互換と判定され、指紋切替のたびに全動画を再デコードしてしまう。
PDQ のエラーは1本ごとに収集し、1本の破損でスキャン全体を失敗させない
(既存 `pdq` CLI コマンドも同じ方針に揃える)。

### 5.3 回転

- `Config` に `pub compare_rotated: bool`(既定 false)を追加。
- `fingerprint::rotate_gray(gray: &[u8], side: usize, quarter_turns: u8) -> Vec<u8>`
  (90°時計回り×n。32×32正方画像のみを想定するが side 可変で実装)。
- `compare()` は有効時に 4回転(鏡像オプションも有効なら 8方位)を試し、最小差分を採る。
  pHash は回転後のグレーから再計算する(ビット列の回転ではなく画像の回転)。
- 回転は Gray 比較と64bit指紋(PHash/AHash/DHash/WHash)の両方に適用する(PDQは対象外)。
- SSIM 二次確認が有効なときは、**最小差分を出した方位のフレーム**で SSIM を評価する
  (現行は compare の後に無回転フレームで評価しており、回転一致が SSIM で落ちるため)。
- 計算コストは方位数×サンプル数。32×32のため許容する。

### 5.4 スキャン時フィルタ

- `Config` に追加:
  - `min_file_size: Option<u64>`, `max_file_size: Option<u64>`
  - `excluded_dirs: Vec<String>`(`*` ワイルドカード対応。Windowsは大文字小文字を無視)
  - `max_depth: Option<usize>`
  - `include_hidden_dirs: bool`(既定 false。`<root>/.duplicates` は常に除外)
- `scan.rs` に `pub fn walk_media(root: &Path, config: &Config) -> impl Iterator<Item = PathBuf>` を新設し、
  `scan` / `exact` / `pdq_scan` の `WalkDir` を共通化する。
- サイズ判定はファイルの `metadata.len()` で行う(読み込み前)。

### 5.3 inode 折りたたみ

- `same-file` の `Handle::from_path` で `FileIdentity` を得る。
- `Config` に `treat_hardlinks_as_one: bool`(既定 true)を追加。
- 走査後、同一 identity のパス群を「代表1本+エイリアス」にまとめる。
  重複グループへ並べるのは代表のみ(ハードリンクはディスクを回収できないため)。
- エイリアスは `ScannedEntry` には持たせず、GUI ではグループ行のツールチップに
  「N hardlink alias(es)」として表示する(別マップ `HashMap<PathBuf, Vec<PathBuf>>`)。
- exact モードでも同じ折りたたみを行う。

### 5.4 アクション(dry-run / ゴミ箱 / 削除)

- 新モジュール `actions.rs`:
  ```rust
  pub enum FileAction { MoveToQuarantine, MoveTo(PathBuf), Trash, Delete }
  pub struct PlannedAction { pub path: PathBuf, pub action: FileAction, pub bytes: u64 }
  pub struct ActionPlan { pub actions: Vec<PlannedAction>, pub reclaimed_bytes: u64 }
  pub fn plan(groups: &[NearDuplicateGroup], keepers: &[Option<PathBuf>],
              selected: &HashSet<PathBuf>, action: FileAction, root: &Path) -> ActionPlan
  pub fn execute(plan: &ActionPlan, dry_run: bool) -> ActionReport
  ```
- 実行契約: 計画 → size+mtime 再検証 → グループごとに最低1本保護 → 実行。
  `Delete` は明示チェック+二段確認+監査ログ。`Trash` は `trash` クレート。
- GUI: ツールバーにアクションのドロップダウン(既定は既存の `.duplicates` 移動)、
  「Preview plan」(dry-run の一覧ウィンドウ、回収見込みバイト数)、「Execute」。
- CLI: `exact` に `--action <quarantine|trash|delete>` を追加。**新しい一括操作は既定が
  dry-run** で、実行には `--apply` を要求する(既存パリティ設計の安全契約)。
  exact グループのキーパーはソート済み先頭。
- 既存の「.duplicates へ移動」も `actions::plan/execute` を通す単一経路にする
  (確認ダイアログ・Undo・監査ログの意味論は維持する)。
- `quarantine::move_file` を新設し、`move_to_quarantine` / `undo_move` はこれを使う(5.7)。

### 5.5 並列スキャン

- `scan::scan` を「列挙(逐次)→ ワーカープール(N本、各ワーカーが WAL 接続を持つ)→
  パス順にマージ」に変更する。`scan_threads` は `Config` に追加(既定 4)。
- 並列度 = `device::effective_parallelism(root, config.scan_threads)`。
  ネットワーク/リムーバブルは 1、固定ディスクは設定値。
- 各接続は `PRAGMA busy_timeout` を設定し、書き込み競合はリトライする。
  競合が実運用で問題になる場合に備え、`scan_threads = 1` で従来動作に戻せる。
- 結果は最後にパスで決定的に並べる(並列度によらず同一出力)。

### 5.6 レポート

- 新モジュール `report.rs`:
  ```rust
  pub struct ReportData { pub version: u32, pub root: PathBuf, pub generated_at: u64,
      pub config: Config, pub entries: Vec<ReportEntry>, pub groups: Vec<ReportGroup>,
      pub partial_clips: Vec<ReportPartialClip> }
  ```
  `ReportEntry` は path/kind/duration/size/mtime/メディア属性を持つ。
  `write_json(path)`, `write_csv(path)`, `read_json(path) -> ReportData`。
- JSON は往復可能。CSV は表示用(往復不可): `group,difference,keeper,path,size,duration` 行。
- CLI: `find` に `--report-json <path>` / `--report-csv <path>`。
- GUI: 設定/ツールバーにエクスポートパスのテキスト欄と「Export JSON」「Export CSV」ボタン。

### 5.7 キャッシュ保守 CLI

- `videoduplicate cache <prune|clear|vacuum> [--db <path>]` を追加。
  既存 `Cache::prune_missing` / `clear` / `vacuum` を呼ぶだけ。

### 5.8 クロスボリューム move

- `quarantine::move_file(from, to)`: `std::fs::rename` を試し、クロスデバイス
  (Unix EXDEV / Windows `ERROR_NOT_SAME_DEVICE`)のときだけ copy → fsync → remove に
  フォールバックする。部分コピーの失敗時はコピー先を削除する。

### 5.9 GUI 配線

- 設定「Scan」セクションに次の行を追加する(すべて検索対象): 指紋ドロップダウン、
  回転比較、最小/最大ファイルサイズ、除外フォルダ、最大深さ、隠しディレクトリを含める、
  スキャンスレッド数、ハードリンクを1本として扱う。
- `Profile::apply` は直交する設定(参照フォルダ、スキャンフィルタ、スレッド数、
  ハードリンク折りたたみ)をリセットしない。

## 6. タスク分割(工数)

| # | タスク | 工数 |
| --- | --- | --- |
| 1 | 64bit指紋の追加(aHash/dHash/wHash)+ 性質テスト | S |
| 2 | `FingerprintKind` の Config 追加 + `compare` の分岐 + Profile 同期 | M |
| 3 | GUI: 指紋ドロップダウン(設定「Scan」セクション) | S |
| 4 | PDQ の GUI 合流 | M |
| 5 | 回転耐性(`rotate_gray` + 比較方位) | S |
| 6 | スキャンフィルタ + `walk_media` 共通化 | M |
| 7 | ハードリンク折りたたみ | S |
| 8 | 並列スキャン | M |
| 9 | `actions.rs` + GUI(dry-run / ゴミ箱 / 削除) | M |
| 10 | `report.rs`(JSON/CSV)+ CLI/GUI 配線 | M |
| 11 | キャッシュ保守 CLI | S |
| 12 | クロスボリューム move | S |

順序: 1→2→3 (指紋の縦切り)、5 は 2 の後、6/7 は走査層、8 は 6 の後、
9/10/11/12 は独立。各タスクは単独で緑にする。

## 7. 決定済みの設計判断(私のコール)

1. 64bit指紋はすべて 8×8 出力(64bit)固定。比較は既存 `compare_phash` のクォーラム機構を再利用する。
2. 指紋選択は視覚指紋のみ。ファイル内容ハッシュの選択は今回の範囲外(ユーザーの選択)。
3. `Config.fingerprint` は既存フィールドを消さずに追加し、`fingerprint != Gray` のとき優先する。
4. PDQ 選択時のみ 512×512 サンプリングの追加コストを払う。
5. 並列度の既定は 4。HDD で問題があれば設定で 1 に落とせる。
6. ゴミ箱は `trash` クレート。完全削除は二段確認+監査ログ。
7. CSV は表示用(往復不可)、JSON は往復可能。
8. ハードリンクは既定で折りたたむ(ディスクを回収できないため)。設定で解除できる。
9. 回転は画像を回してから再指紋化する(ビット回転ではない)。
10. 除外パターンは `*` ワイルドカードのみ。正規表現は今回導入しない。

## 8. 検証方法

- 純ロジックはユニットテスト: 指紋の安定性・感度、回転の可逆性、比較の方位最小化、
  フィルタの境界(サイズ・深さ・除外)、identity 折りたたみ、アクション計画
  (キーパー保護・dry-run が変更しないこと)、レポートの JSON 往復と CSV エスケープ。
- 並列スキャンは FakeSource を `Mutex`/原子的カウンタ版にして、
  `scan_threads = 1` と `4` の出力が一致することを確認する(決定的マージ)。
- アクションは tempdir + 隔離フォルダで検証(`quarantine.rs` の既存方針)。
- 実動画は `samples/` のみ: 回転耐性は既存サンプルの回転コピーをtempdirに作って確認。
- 各タスクの終わりに `cargo test`(GUIは `cargo test --features gui`)。

## 9. リスク

- 並列スキャン中の SQLite 書き込み競合 → `busy_timeout` + リトライ、ダメなら単一書き込みに戻す
- 回転比較で比較コストが方位数倍 → 64bit指紋時のみ有効化、既定はオフ
- ハードリンク折りたたみが「重複として見たい」ユーザーと衝突 → 設定で解除可能
- `trash` クレートのプラットフォーム差(Windows のごみ箱) → 失敗時は理由を出して何もしない
- PDQ 合流で二重サンプリングのコスト増 → PDQ 選択時のみ
- レポート形式の将来変更 → `version` フィールドで吸収

## 10. ビルダーチェックへの回答

1. **PDQ は通常グループを置換する**(両方は表示しない)。`compare_direction` は PDQ のとき
   通常比較を行わず、パイプライン側で `compare_pdq_entries` の結果に差し替える。
2. **PDQ パスは `files` 行を上書きしない**(`pdq_samples` のみ)。次回スキャンの再デコードを防ぐ。
3. **BK-tree の削減は有効な指紋から再構築**し、回転比較時は無効化する(取りこぼし防止)。
4. **新しい設定はすべて GUI 行を持つ**(5.9)。Profile は直交設定をリセットしない。
5. **CLI の新規一括操作は dry-run が既定**で、`--apply` で実行する。
6. **既存の隔離移動も `actions` 経由に一本化**する(確認・Undo・監査ログは維持)。
7. **回転は Gray と64bit指紋の両方**に適用し、PDQ は対象外。
8. **SSIM は最小差分の方位で評価**する。
9. **PDQ のエラーは1本ごとに収集**し、スキャン全体を失敗させない。

## 11. ビルダーに残すこと

- 8×8 縮小や Haar 係数の正確な実装式、テストベクターの作り方
- ワーカープールのチャネル構成とマージ処理の詳細
- dry-run 一覧ウィンドウの egui ウィジェット構成
- CSV 列の正確な順序とエスケープ規則のテスト列挙
- 並列度ごとのベンチマーク手順
