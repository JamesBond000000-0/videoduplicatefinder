# 検出アルゴリズム拡張(C) 設計

日付: 2026-12-18
状態: 実装済み(2026-12-18、タスク1〜12)
関連: `docs/superpowers/specs/2026-12-17-priority-batch-fingerprint-selection-design.md`, `docs/IMPLEMENTATION-LIST.md`, `docs/COMPETITIVE-ANALYSIS.md`

## 1. 意図

前の波で残った「検出アルゴリズム」の全項目を実装する。対象は、AI全体類似の配線、汎用CNN類似モードと
カスタムONNXモデル、あいまいファイル名、音楽タグ/音声内容、フォルダ重複ダイジェスト、全フォーマットの
exact dedupe、壊れたメディア検出、評価ハーネス、比較解像度の設定化、可変ハッシュサイズ、EXIF撮影日、
権限一致、PDQ回転、追加lint(badlinks/空ファイル/空フォルダ/nonstripped/不正uid-gid/重複ディレクトリ)、
許容度プリセット。

**プライバシーと試験の制約(ユーザー指示)**: 新しいテストは **ffmpegで生成したメディアだけ** を
**隔離フォルダ(tempdir)** に作り、**そのフォルダのみ** を走査対象にする。`samples/` やユーザーの
メディア・個人ファイルには触れない。生成物はコミットしない。テストは自分が作った一時ファイルだけを読む。

## 2. ゴール / 非ゴール / 反ゴール

### ゴール
- 比較解像度(8/16/32)と aHash/dHash/wHash のビット幅(8/16/32 → 64/256/1024bit)を設定可能にする
- 許容度プリセット(strict / balanced / loose)
- AI全体類似をスキャンに配線し、埋め込みをSQLiteにキャッシュする
- カスタムONNXモデル仕様(入出力名・入力サイズ・正規化)を設定可能にする
- 音楽モード(`music`): タグ比較 + 音声指紋による内容比較
- あいまいファイル名モード(`names`)とフォルダ丸ごとダイジェスト(`dirs`)
- 全フォーマットの exact dedupe(`exact --all-files`)
- lint モード(`lint`): 壊れたシンボリックリンク、空ファイル、空フォルダ、nonstripped、不正uid/gid
- 壊れたメディアの検証(`--check-broken`、GUIチェックボックス)
- 評価ハーネス(mAP / NDCG / Jaccard)
- EXIF撮影日(および動画の creation_time)を品質ランキングに使う
- ハードリンク置換前の権限一致チェック
- PDQの回転対応(compare_rotated を PDQ にも適用)

### 非ゴール
- 音楽/名前/フォルダ/lint モードのGUI画面(この波はコア+CLI。GUIは設定行と壊れたメディア表示まで)
- マルチルート走査、Web UI、多言語化(既存設計の非ゴールを踏襲)
- 32を超える比較解像度(ネイティブサンプルが32×32のため)
- 暗号学的なファイル内容ハッシュの選択(視覚指紋のみ、の前回決定を維持)
- `samples/` を使う新規テスト(既存テストはそのまま)

### 反ゴール
- テストが隔離フォルダの外(ホーム、カメラロール、ネットワーク共有)を読むこと
- 生成物や personal data をコミットすること
- 新規依存の追加(EXIFも自前の最小パーサで読む)
- 既存の公開シグネチャを壊すこと(`exact::find_duplicates` 等はラッパーを残す)

## 3. 制約

- Rust edition 2024、eframe/egui 0.38、rusqlite bundled、ffmpeg/ffprobe CLI
- 追加依存なし
- `Config` は `#[serde(default)]` を保ち、既存フィールドを削除しない
- 統合テストは ffmpeg で生成した素材だけを使い、`tempfile::tempdir()` 内の `media/` のみを走査する
- 生成素材は短く小さく(例: 160×120、2〜3秒、正弦波音声)してテスト時間を抑える
- 各タスクの終わりに `cargo test`(GUIを含むものは `cargo test --features gui`)が緑

## 4. アプローチ

ユーザーと合意した4点:

| 論点 | 採用 | 不採用と理由 |
| --- | --- | --- |
| 解像度・ハッシュサイズ | キャッシュ済み32×32グレーから比較時に導出 | ffmpegのサンプリング解像度自体を可変にするとキャッシュ全更新・指紋バージョン更新が必要 |
| 音楽タスク | 独立モード(`music` コマンド+`music.rs`) | `EntryKind::Audio` を主パイプラインに混ぜると GUI・キーパー・サムネイルに波及する |
| AI全体類似 | スキャン時に埋め込みを取得してSQLiteキャッシュ、比較時に `compute_ai_similarity` | 比較時オンザフライはスキャンのたびに ffmpeg が倍になる |
| テスト素材 | ffmpeg生成のみ・隔離フォルダのみ | 実データは使わない |

追加のアーキテクチャ方針:
- 新しい検出モードはすべて「純ロジック(ライブラリ) + 薄いCLIアーム」の形にして、GUIから独立させる
- 可変ビット長は `Vec<u64>` のワード列 + `bit_len` で表し、64bitのときだけ既存の BK-tree 削減を使う
- 既存の公開関数は残し、新機能は `_with` / 新モジュールで追加する

## 5. アーキテクチャ

### 5.1 比較の一般化(解像度・ハッシュサイズ・プリセット)

- `Config` に追加:
  - `comparison_side: usize`(既定 32。8/16/32 のみ有効で、それ以外は近い有効値にクランプ)
  - `tolerance_preset: Option<TolerancePreset>`(`strict | balanced | loose`)
- `fingerprint.rs`:
  - `pub fn downscale_gray(gray: &[u8], from_side: usize, to_side: usize) -> Vec<u8>`(ボックス平均)
  - `pub fn hash_bits(gray: &[u8], kind: FingerprintKind, side: usize) -> Vec<u64>`(aHash/dHash/wHash を side×side ビットで。side=8 は既存 u64 版と同一結果)
  - `pub fn bit_len(side: usize) -> u32`(side*side)
- `compare.rs`:
  - `pub fn compare_hash_bits(a: &[Vec<u64>], b: &[Vec<u64>], bit_len: u32, config: &Config) -> Option<f32>`(`compare_phash` のクォーラムをビット長で一般化)
  - `compare_gray` は `comparison_side` にダウンサンプルしたフレームで差分を取る
  - pHash は常に 32×32 ネイティブのまま(ビット列の意味を変えない)
- `TolerancePreset::apply(&self, config: &mut Config)`:
  - strict: percent 98、quorum 0.8、SSIM有効(0.92)
  - balanced: percent 96、quorum 0.6、SSIM無効(現行既定と同じ)
  - loose: percent 90、quorum 0.4、SSIM無効
- BK-tree 削減は `bit_len == 64` かつ回転・鏡像比較が無効のときだけ使う。

### 5.2 AI全体類似

- `Config`: `enable_ai_similarity: bool`(既定 false)、`ai_similarity_threshold: f32`(既定 0.90)
- キャッシュ: 新テーブル
  `ai_embeddings(path TEXT, model_id TEXT, position REAL, embedding BLOB, PRIMARY KEY(path, model_id, position))`。
  `delete_file` / `clear` で一緒に消す。`model_id` はモデルファイル名+入力仕様の短いハッシュ。
- `sample::FrameSource` に `fn ai_frame(&self, path: &Path, timestamp: f64) -> anyhow::Result<Option<Vec<u8>>>`
  (224×224 RGB24)を追加。`CliFfmpeg` は既存の `rgb_frame_args` を 224×224 で使う。
- `ai_onnx::embed_frame(&mut OnnxEmbedder, rgb: &[u8]) -> anyhow::Result<Vec<i8>>`。
- `scan::embed_ai_frames(entries: &mut [ScannedEntry], config, cache, source, embedder) -> AiOutcome`:
  スキャン後の逐次パス(部分一致と同じ形)。サンプル位置ごとに `ai_frame` → 量子化埋め込みを
  `entries[i].ai_embeddings: Vec<Option<Vec<i8>>>` に入れ、キャッシュに保存する。
- `compare_entries_with`: 既存の視覚比較でペアが成立した場合に加え、`enable_ai_similarity` のとき
  `compute_ai_similarity` が閾値以上ならペアとして採用する(差分は `1 - similarity`。両方成立なら小さい方)。
- 有効化に onnx feature が必要なことは CLI の警告で案内する。
- GUI: 設定行「AI similarity」(onnx ビルド時のみ)。

### 5.3 音楽モード

- `music.rs`:
  ```rust
  pub const AUDIO_EXTENSIONS: &[&str] = &["mp3","flac","wav","m4a","aac","ogg","opus","wma"];
  pub struct MusicTags { pub title: Option<String>, pub artist: Option<String>, pub album: Option<String>, pub year: Option<String>, pub genre: Option<String> }
  pub struct MusicEntry { pub path: PathBuf, pub size: u64, pub duration: f64, pub tags: MusicTags, pub audio_fingerprint: Option<Vec<u32>> }
  pub fn tag_similarity(a: &MusicTags, b: &MusicTags) -> f32; // title 0.5, artist 0.3, album 0.15, year 0.05。片方欠損は分母から除外
  pub fn content_similarity(a: &[u32], b: &[u32]) -> Option<f32>; // 長さ正規化した窓の最大一致(既存 sliding_window_compare を両方向に使い最大)
  pub fn find_music_duplicates(root, config, cache, source) -> anyhow::Result<Vec<MusicGroup>>;
  ```
- `probe.rs` の `MediaInfo` に `tags: BTreeMap<String, String>`(format tags と先頭音声ストリームの tags)を追加する。
- キャッシュ: `music_files(path TEXT PRIMARY KEY, size, mtime, duration, tags TEXT, audio_fp BLOB)`。
- グルーピング: タグ類似 >= `music_tag_threshold`(既定 0.85) **または**
  `--content` 指定時は音声内容類似 >= `music_content_threshold`(既定 0.80)。再生時間の許容差ゲートを併用。
- CLI: `videoduplicate music <folder> [--content] [--percent N]`。

### 5.4 あいまいファイル名とフォルダダイジェスト

- `name.rs`:
  - `pub fn normalize_name(name: &str) -> String`(小文字化、拡張子除去、区切り文字を空白化、連続空白の圧縮)
  - `pub fn tokens(name: &str) -> Vec<String>`(数字トークンはそのまま、ストップワード除去)
  - `pub fn name_similarity(a: &str, b: &str) -> f32`(順序非依存の重み付きトークン一致。類似語展開はしない)
  - `pub fn find_name_duplicates(root, config) -> Vec<NameGroup>`: 名前類似 >= 0.7 かつサイズ比が ±25% 以内
- `dirs.rs`:
  - `pub fn folder_digest(root: &Path, config: &Config) -> Vec<FolderGroup>`:
    各ディレクトリの(相対パス, ファイル内容ハッシュ)をソートして連結した blake3 をダイジェストにし、
    一致するディレクトリをグループ化する。上位ディレクトリに包含されるものは報告しない。
- CLI: `videoduplicate names <folder>`、`videoduplicate dirs <folder>`。

### 5.5 全フォーマット exact + lint

- `Config.exact_include_all_files: bool`(既定 false)。`exact::find_duplicates_with` は true のとき
  `is_video_file` をスキップして全ファイルをハッシュする。CLI `exact --all-files`。
- `lint.rs`:
  ```rust
  pub enum LintKind { BrokenSymlink, EmptyFile, EmptyDir, NonStrippedBinary, BadUidGid }
  pub struct LintItem { pub kind: LintKind, pub path: PathBuf, pub detail: String }
  pub struct LintConfig { pub broken_links: bool, pub empty_files: bool, pub empty_dirs: bool, pub nonstripped: bool, pub bad_ids: bool }
  pub fn lint(root: &Path, config: &LintConfig) -> Vec<LintItem>;
  ```
  - BrokenSymlink: `WalkDir` で symlink を見て `fs::metadata` がエラーなら報告(Windows では junction を含む)
  - EmptyFile / EmptyDir: size 0 のファイル、子を持たないディレクトリ
  - NonStrippedBinary / BadUidGid: `#[cfg(unix)]` のみ。ELF セクション名を最小パースして `.symtab` があれば報告、
    uid/gid が `/etc/passwd` / `/etc/group` に無ければ報告。Windows では「このプラットフォームでは利用不可」と説明を出す
- CLI: `videoduplicate lint <folder>`。

### 5.6 EXIF撮影日と権限一致

- `exif.rs`: JPEG の APP1(Exif)と TIFF ヘッダを読む最小パーサ。
  `pub fn exif_timestamp_millis(path: &Path) -> Option<i64>`(DateTimeOriginal)。
- `probe.rs` の tags から `creation_time` を取り、動画はそれを撮影日として使う。
- `quality::MediaFacts` に `captured_millis: Option<i64>` を追加し、`DateModified` 基準は
  `captured_millis.or(modified_millis)` を使う。
- 権限一致: `quarantine::permissions_equal(a: &Metadata, b: &Metadata) -> bool`(全OSで readonly、
  `#[cfg(unix)]` で mode/uid/gid)。`replace_with_hardlink` は権限が違うとき拒否する
  (`Config.force_hardlink: bool` で強制可)。

### 5.7 PDQ 回転

- `compare_rotated` を PDQ にも適用する(前の波の除外を撤廃)。
- `pdq_samples` に `rotation INTEGER NOT NULL DEFAULT 0` を追加し PK を `(path, position, rotation)` に変更。
  既存DBは「新テーブルを作って rotation=0 でコピー」の一回限りの移行を行う。
- `scan_pdq_collect` は `compare_rotated` のとき4回転分のハッシュを保存する(コスト4倍は明示オプション)。
- `compare_pdq` は相対回転 `(r_b - r_a) mod 4` を考慮して最良一致を採る。

### 5.8 壊れたメディア検証

- `Config.verify_media_decode: bool`(既定 false)。
- `probe`/`sample` の失敗は従来どおり `errors` に積む。加えて `--check-broken` 時は
  `ffmpeg -v error -i <path> -f null -` を実行し、非ゼロ終了なら
  `ScanOutcome.broken: Vec<BrokenMedia { path, reason }>` に積む(サンプリング成功後も検証する)。
- CLI `find --check-broken`、GUIチェックボックス+結果に「Broken media (N)」の折りたたみ。
- レポート(`ReportData`)にも `broken` を含める。

### 5.9 評価ハーネス

- `eval.rs`(純関数):
  ```rust
  pub fn average_precision(ranked_relevant: &[bool]) -> f32;
  pub fn ndcg_at_k(ranked_relevance: &[u32], k: usize) -> f32;
  pub fn jaccard(detected: &BTreeSet<BTreeSet<PathBuf>>, truth: &BTreeSet<BTreeSet<PathBuf>>) -> f32;
  ```
- 統合テストは生成動画コーパス(5.11)で既知の関係(同一/再エンコード/別内容)を作り、
  `#[ignore]` で既定スキップ、`cargo test -- --ignored` で実行。

### 5.10 カスタム ONNX モデル仕様

- `Config` に `ai_model_spec: AiModelSpec`:
  ```rust
  pub struct AiModelSpec { pub input_name: String, pub output_name: Option<String>, pub input_size: usize, pub mean: [f32; 3], pub std: [f32; 3] }
  ```
  既定は DINOv2 の契約(`pixel_values`, 出力自動判定, 224, ImageNet 正規化)。
- `OnnxEmbedder::with_spec(model: &Path, spec: &AiModelSpec)` を追加し、既存 `new` は既定仕様で委譲。
  出力名が未指定なら `image_embeds` / `pooler_output` / `last_hidden_state` の順に試す。

### 5.11 生成テストコーパス

- `tests/common/mod.rs`(統合テスト共有ヘルパー):
  ```rust
  pub fn media_dir() -> tempfile::TempDir; // tempdir 内に media/ を作って返す
  pub fn generate_video(dir: &Path, name: &str, source_filter: &str, seconds: f64) -> PathBuf;
  // ffmpeg -y -f lavfi -i "<source_filter>" -t <seconds> -vf scale=160:120 -pix_fmt yuv420p <out>
  pub fn generate_audio_with_tags(dir: &Path, name: &str, freq: u32, tags: &[(&str, &str)]) -> PathBuf;
  pub fn generate_image(dir: &Path, name: &str, source_filter: &str) -> PathBuf;
  ```
- 例: `testsrc2=size=160x120:rate=10`、`sine=frequency=440`、色違いの `color=c=red`。
- すべての新規統合テストは `media_dir()` の `media/` のみを走査する。
- ffmpeg が無い環境ではヘルパーが明確なメッセージで panic する(実行時依存と同じ前提)。

## 6. タスク分割(工数)

| # | タスク | 工数 |
| --- | --- | --- |
| 1 | 生成テストコーパスヘルパー(`tests/common`) | S |
| 2 | 比較の一般化(解像度・ビット幅・プリセット) | M |
| 3 | AI全体類似(埋め込みキャッシュ+比較+設定) | M |
| 4 | カスタムONNXモデル仕様 | S |
| 5 | 音楽モード | M |
| 6 | あいまい名前 + フォルダダイジェスト | M |
| 7 | 全フォーマットexact + lint | M |
| 8 | EXIF/creation_time + 権限一致 | S |
| 9 | PDQ回転(+DB移行) | M |
| 10 | 壊れたメディア検証 | S |
| 11 | 評価ハーネス | S |
| 12 | GUI統合(設定行、壊れたメディア、AIトグル) | S |
| 13 | ドキュメント更新 | S |

順序: 1 は最初。2 は独立。3 は 2 の後(比較に AI を足すため)。4 は 3 の後。5/6/7/8/9/10/11 は互いに独立(9 は DB 移行を含む)。12 は 2〜10 の後。13 は最後。
並列バッチの目安:
- A: 1, 2
- B: 3, 5, 6, 7, 10, 11
- C: 4, 8, 9
- D: 12
- E: 13

## 7. 決定済みの設計判断(私のコール)

1. `comparison_side` は 8/16/32 のみ。32 がネイティブ上限で、それを超える解像度はこの波の範囲外。
2. pHash と PDQ はネイティブ解像度のまま。可変サイズはグレー差分と aHash/dHash/wHash にだけ効く。
3. 64bit を超える指紋では BK-tree 削減を無効化する(正しさ優先)。
4. 音楽モードは主パイプラインと分離する(GUIは対象外)。
5. AI全体類似は「visual の結果に AI ペアを追加」する和集合で、差分は小さい方を採る。
6. AI 埋め込みはモデル仕様の識別子つきでキャッシュする(モデル変更で誤再利用しない)。
7. lint の nonstripped / bad uid-gid は unix 限定で、Windows では利用不可と表示する。
8. EXIF は最小の自前パーサ(JPEG/TIFF)。依存は増やさない。
9. PDQ 回転はスキャン時に4回転を保存する明示オプション(計算コスト4倍を許容する)。
10. 壊れたメディアはサンプリングとは別枠で、既定オフの明示検証。
11. 評価ハーネスの統合テストは `#[ignore]`(既定で走らせない)。
12. 新しい統合テストは生成素材のみ・隔離フォルダのみ。`samples/` は既存テストだけが使う。

## 8. 検証方法

- 純ロジックはユニットテスト: ダウンスケール、可変ビット長のハミング/クォーラム、プリセット適用、
  タグ類似、名前正規化/類似、フォルダダイジェスト、lint の各判定(tempdirで作成)、EXIFパーサ
  (手組みの最小JPEG/TIFFバイト列)、権限一致、PDQの回転比較、評価指標。
- 統合テストは `tests/common` の生成素材を隔離フォルダに作り、そのフォルダだけを走査:
  AI全体類似(モデルがある場合のみ)、音楽タグ/内容、名前/フォルダ、exact全形式、壊れたメディア、
  評価ハーネス(`#[ignore]`)。
- ffmpeg の生成物は短く、テストは数秒で終わるようにする。
- 各タスクの終わりに `cargo test`(GUIは `cargo test --features gui`)。

## 9. リスク

- ffmpeg の生成素材が環境によって揺れる → 決定的な lavfi ソース(testsrc2, sine, color)だけを使い、
  比較は閾値に対して十分離れたケースにする
- AI統合テストはモデルファイルに依存 → 無い環境ではスキップし、ユニットテストで埋める
- 可変ビット長で既存の64bit経路を壊す → side=8 が既存結果と一致するテストを必須にする
- PDQ回転のDB移行 → 旧テーブルからのコピーを tempdir の旧スキーマDBでテストする
- EXIFパーサの誤読 → 失敗時は None(クラッシュしない)。手組みバイト列でテストする
- lint の unix 限定部分が Windows で未検証 → cfg で明示し、ドキュメントに書く

## 10. ビルダーに残すこと

- 各ハッシュの side ごとの正確な定義(8×8 の既存定義を N×N に一般化する式)
- `ai_embeddings` / `music_files` / `pdq_samples` の正確な SQL と移行手順
- 生成コーパスの各ケース(どのテストがどの素材を必要とするか)
- 評価指標の式とテストベクター
- 各 CLI サブコマンドの usage 文言

## 11. ビルダーチェックへの回答

1. **許容度プリセットの権威**: プリセットは選んだ瞬間に一度だけ `Config` の該当フィールドへ書き込む
   ワンショット適用(CLIパース時またはGUIで選択時)。比較時には再適用しないので、スライダーや
   `--percent` は常に有効。`tolerance_preset` は「最後に適用したプリセット」の表示用に保存する。
   GUIの `Profile` とは別コントロールで、後から操作した方が勝つ。
2. **カスタムONNXモデルの契約**: `FrameSource::ai_frame(path, timestamp, size: usize)` とし、
   `input_size` のサイズでRGBフレームを取る。出力の埋め込み幅は **384次元のみ対応** で、
   違う幅のモデルはロード時に明確なエラーで拒否する(`sign_signature` の前提を守る)。
3. **PDQ回転のキャッシュ無効化**: `compare_rotated` が有効なとき、サンプル数が
   `expected_positions × 4` に満たないファイルだけを再計算する。バージョンは上げないので、
   回転を使わないユーザーの再スキャンは発生しない。
4. **フォルダダイジェストの入力集合**: そのディレクトリ以下の全通常ファイル(メディアに限らない)。
   サイズ・メディア種別フィルタは適用せず、`excluded_dirs` と隠しディレクトリ方針は `walk_files` に従う。
   シンボリックリンクは追従しない(隔離の制約を守る)。
5. **非ASCIIのトークン化**: 空白・記号で分割したうえで、非ASCIIの連続(CJK等)は文字バイグラムに割る。
   日本語のファイル名でも類似度が意味を持つようにする。
6. **AI全体類似とPDQモード**: AI類似は視覚パイプライン専用。PDQ選択時は適用せず、
   GUI/CLIに「AI similarity is not used with the PDQ fingerprint」と明示する(黙って無視しない)。
7. **音楽の再生時間ゲートと `--percent`**: 専用の `music_duration_tolerance_percent`(既定 5%)を使う。
   `music --percent N` はタグ類似の閾値だけを上書きする(内容閾値・時間許容は変えない)。

