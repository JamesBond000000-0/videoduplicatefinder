# 波1: レビュー体験 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 設定の永続化+設定検索、比較ビューア、メタデータ比較、結果テーブル(列・ソート・フィルタ)、正式なキーパーモデル、ショートカット、選択Undoを動かす。

**Architecture:** コアロジック(設定・品質順・キーパー・サムネイル差分・キャッシュ)は `src/` のライブラリモジュールに純粋関数として置き、egui の UI は `src/bin/gui/` に分割した画面ごとのモジュールから呼ぶ。サムネイル生成とファイル操作は既存の mpsc ワーカーパターンでUIスレッドから切り離す。

**Tech Stack:** Rust edition 2024, eframe/egui 0.38 (glow), egui_extras 0.38, rusqlite (bundled SQLite), serde/serde_json, ffmpeg CLI。

**Spec:** `docs/superpowers/specs/2026-12-16-competitive-parity-design.md`

## Global Constraints

- eframe/egui は 0.38 系。追加依存はこの波では `egui_extras` のみ(バージョンは egui 0.38 系)。
- `src/lib.rs` の公開モジュールを保つ。既存の公開関数のシグネチャは変えない(拡張は追加のみ)。
- 実動画を使うテストは `samples/` のみ。
- 競合ツールのコードをコピーしない(アイデアのみ)。
- 各タスクの終わりに `cargo test` が緑。

## Review Focus

1. 壊れた・未知バージョン・手編集の設定ファイル → 起動は成功し、デフォルトで動き、警告を出す
2. 0秒・破損・音声なし・巨大な動画 → サムネイル生成とメタデータ表示がパニックしない
3. 再スキャン後にキーパーがグループから消える → 迷子のキーパーを無視し、最良メンバーへ戻る
4. 旧スキーマ・読み取り専用・別プロセスがロックしたキャッシュDB → マイグレーションするか明確なエラーを出す
5. 数万グループの結果 → テーブル描画・ソート・フィルタでUIが固まらない

---

### Task 1: GUIをモジュール分割する(挙動変更なし)

**Files:**
- Create: `src/bin/gui/main.rs`(現在の `src/bin/gui.rs` の中身を移動)
- Modify: `Cargo.toml` (`[[bin]] path = "src/bin/gui/main.rs"`)
- Delete: `src/bin/gui.rs`

**Interfaces:**
- Consumes: なし
- Produces: `src/bin/gui/` ディレクトリ。以降のタスクはここに `app.rs`, `state.rs`, `results_view.rs`, `compare_view.rs`, `metadata_view.rs`, `settings_ui.rs`, `widgets.rs` を追加し、`main.rs` に `mod app; mod state; ...` を宣言する。

- [ ] **Step 1: ファイルを移動する**

`src/bin/gui.rs` の内容をそのまま `src/bin/gui/main.rs` に移し、`Cargo.toml` の `[[bin]] path` を `src/bin/gui/main.rs` に変更して `src/bin/gui.rs` を削除する。

- [ ] **Step 2: ビルドとテストで挙動が変わっていないことを確認する**

Run: `cargo test` と `cargo build --features gui --bin videoduplicate-gui`
Expected: 全テストPASS、`Finished`。

- [ ] **Step 3: 起動して見た目が同じことを確認する**

Run: `target\debug\videoduplicate-gui.exe samples`
Expected: 修正済みのテーマで従来どおりの画面が出る(スクリーンショットのピクセル解析で背景が `245,245,245`)。

- [ ] **Step 4: Commit**

```bash
git add Cargo.toml src/bin/gui
git commit -m "refactor(gui): split the egui binary into a gui/ module tree"
```

---

### Task 2: 品質基準の基盤(`quality.rs`)

**Files:**
- Modify: `src/quality.rs`
- Test: `src/quality.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: なし
- Produces:
  - `pub enum QualityCriterion { Resolution, Bitrate, Codec, Fps, Duration, DateModified }`(`Serialize, Deserialize, Copy, Eq, Ord`)
  - `pub struct MediaFacts { width: Option<u32>, height: Option<u32>, bitrate: Option<u64>, codec: Option<String>, fps: Option<f64>, duration: f64, modified_millis: Option<i64> }`
  - `impl QualityCriterion { pub fn label(self) -> &'static str }`
  - `pub struct QualityCriteria { order: Vec<QualityCriterion>, disabled: Vec<QualityCriterion> }`(`Default`: order = [Resolution, Bitrate, Codec, Fps, Duration, DateModified])
  - `impl QualityCriteria { pub fn active(&self) -> impl Iterator<Item = QualityCriterion> + '_; pub fn rank(&self, a: &MediaFacts, b: &MediaFacts) -> std::cmp::Ordering; pub fn best_index(&self, items: &[MediaFacts]) -> Option<usize> }`
  - `pub fn codec_rank(codec: &str) -> u8`
- 既存の `quality_score` と `best_index(scores: &[f32])` はそのまま残す。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn criteria_are_lexicographic_by_order() {
    let criteria = QualityCriteria::default();
    let hd = MediaFacts { width: Some(1920), height: Some(1080), ..MediaFacts::default() };
    let sd = MediaFacts { width: Some(640), height: Some(480), ..MediaFacts::default() };
    // Resolution comes first: the HD item ranks better regardless of bitrate.
    let sd_with_high_bitrate = MediaFacts { bitrate: Some(50_000_000), ..sd.clone() };
    assert_eq!(criteria.rank(&hd, &sd_with_high_bitrate), std::cmp::Ordering::Greater);
}

#[test]
fn disabled_criterion_is_skipped() {
    let criteria = QualityCriteria { disabled: vec![QualityCriterion::Resolution], ..QualityCriteria::default() };
    let a = MediaFacts { width: Some(640), height: Some(480), bitrate: Some(2_000_000), ..MediaFacts::default() };
    let b = MediaFacts { width: Some(1920), height: Some(1080), bitrate: Some(1_000_000), ..MediaFacts::default() };
    assert_eq!(criteria.rank(&a, &b), std::cmp::Ordering::Greater); // bitrate decides
}

#[test]
fn missing_values_rank_lowest() {
    let criteria = QualityCriteria::default();
    let known = MediaFacts { width: Some(320), height: Some(240), ..MediaFacts::default() };
    let unknown = MediaFacts::default();
    assert_eq!(criteria.rank(&known, &unknown), std::cmp::Ordering::Greater);
}

#[test]
fn newest_date_wins_and_codec_order_is_fixed() {
    let criteria = QualityCriteria { order: vec![QualityCriterion::DateModified], ..QualityCriteria::default() };
    let old = MediaFacts { modified_millis: Some(1), ..MediaFacts::default() };
    let new = MediaFacts { modified_millis: Some(2), ..MediaFacts::default() };
    assert_eq!(criteria.rank(&new, &old), std::cmp::Ordering::Greater);
    assert!(codec_rank("hevc") > codec_rank("av1"));
    assert!(codec_rank("av1") > codec_rank("vp9"));
    assert!(codec_rank("vp9") > codec_rank("h264"));
}

#[test]
fn best_index_picks_the_top_ranked_member() {
    let criteria = QualityCriteria::default();
    let items = vec![
        MediaFacts { width: Some(640), height: Some(480), ..MediaFacts::default() },
        MediaFacts { width: Some(1920), height: Some(1080), ..MediaFacts::default() },
    ];
    assert_eq!(criteria.best_index(&items), Some(1));
    assert_eq!(criteria.best_index(&[]), None);
}
```

- [ ] **Step 2: 失敗することを確認する**

Run: `cargo test quality::`
Expected: FAIL (型が未定義)。

- [ ] **Step 3: 実装する**

`MediaFacts` は `Clone, Debug, Default, PartialEq`、`QualityCriteria` は `Clone, Debug, PartialEq, Serialize, Deserialize`(`#[serde(default)]`)。`rank` は有効な基準を順に見て、`None` は最下位として比較し、差があれば返す。全て同じなら `Ordering::Equal`。`best_index` は `rank` で最大の要素の添字。`codec_rank` は `hevc|h265=5, av1=4, vp9=3, h264=2, その他=1`。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test quality::`
Expected: PASS(既存の `quality_score` テストも含む)。

- [ ] **Step 5: Commit**

```bash
git add src/quality.rs
git commit -m "feat(quality): add lexicographic quality criteria with a fixed codec order"
```

---

### Task 3: 設定の永続化(`settings.rs` + `Config` の serde + 起動時の配線)

**Files:**
- Create: `src/settings.rs`、`src/bin/gui/state.rs`
- Modify: `src/lib.rs` (`pub mod settings;`), `src/config.rs`(serde derive), `src/bin/gui/main.rs`(`mod state;`)、`src/bin/gui/app.rs`(新規。`GuiApp` を `main.rs` から移す)
- Test: `src/settings.rs`

**Interfaces:**
- Consumes: `crate::config::Config`, `crate::quality::QualityCriterion`
- Produces:
  - `pub const SETTINGS_FILE_NAME: &str = "videoduplicate_gui.json";` `pub const SETTINGS_VERSION: u32 = 1;`
  - `pub struct ColumnVisibility { path, size, duration, resolution, codec, bitrate, fps, similarity, modified: bool }`(全trueがデフォルト)
  - `pub struct ResultsFilter { path_contains: Vec<String>, path_not_contains: Vec<String>, min_size: Option<u64>, max_size: Option<u64> }` + `pub fn matches(&self, path: &Path, size: u64) -> bool`
  - `pub struct GuiSettings { version: u32, config: Config, profile: Option<String>, dark_mode: Option<bool>, root_input: String, reference_input: String, session_path: String, columns: ColumnVisibility, filter: ResultsFilter, quality_order: Vec<QualityCriterion>, quality_disabled: Vec<QualityCriterion>, compact_rows: bool, show_delta: bool, dupes_only: bool, thumbnail_position_percent: f32, thumbnail_cache_limit: usize }`
  - `impl GuiSettings { pub fn load(path: &Path) -> (Self, Option<String>); pub fn save(&self, path: &Path) -> std::io::Result<()> }`
  - `src/bin/gui/state.rs`: `pub struct SelectionUndoStack`(Task 14で使う。このタスクでは設定の保持のみ)
- `Config` に `#[derive(serde::Serialize, serde::Deserialize)]` と `#[serde(default)]`。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn config_roundtrips_through_json() {
    let config = Config { percent: 88.0, reference_folders: vec!["D:\\masters".into()], ..Config::default() };
    let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
    assert_eq!(back.percent, 88.0);
    assert_eq!(back.reference_folders, vec![std::path::PathBuf::from("D:\\masters")]);
}

#[test]
fn missing_settings_file_gives_defaults_without_warning() {
    let dir = tempfile::tempdir().unwrap();
    let (settings, warning) = GuiSettings::load(&dir.path().join(SETTINGS_FILE_NAME));
    assert_eq!(settings, GuiSettings::default());
    assert!(warning.is_none());
}

#[test]
fn broken_settings_file_gives_defaults_and_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SETTINGS_FILE_NAME);
    std::fs::write(&path, "{ not json").unwrap();
    let (settings, warning) = GuiSettings::load(&path);
    assert_eq!(settings, GuiSettings::default());
    assert!(warning.is_some());
}

#[test]
fn newer_settings_version_is_reported_but_still_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SETTINGS_FILE_NAME);
    let mut settings = GuiSettings::default();
    settings.version = SETTINGS_VERSION + 1;
    settings.save(&path).unwrap();
    let (loaded, warning) = GuiSettings::load(&path);
    assert!(warning.unwrap().contains("version"));
    assert_eq!(loaded.config, Config::default());
}

#[test]
fn save_then_load_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SETTINGS_FILE_NAME);
    let settings = GuiSettings { compact_rows: true, filter: ResultsFilter { path_contains: vec!["movie".into()], ..Default::default() }, ..GuiSettings::default() };
    settings.save(&path).unwrap();
    let (loaded, warning) = GuiSettings::load(&path);
    assert!(warning.is_none());
    assert_eq!(loaded, settings);
}

#[test]
fn filter_matches_path_and_size() {
    let filter = ResultsFilter { path_contains: vec!["clip".into()], path_not_contains: vec!["draft".into()], min_size: Some(10), max_size: Some(100), ..Default::default() };
    assert!(filter.matches(Path::new("C:/v/clip a.mp4"), 50));
    assert!(!filter.matches(Path::new("C:/v/clip a.mp4"), 5));
    assert!(!filter.matches(Path::new("C:/v/draft clip.mp4"), 50));
    assert!(!filter.matches(Path::new("C:/v/other.mp4"), 50));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test settings::`
Expected: FAIL(モジュール未定義)。

- [ ] **Step 3: 実装する**

`GuiSettings` は `#[serde(default)]` で未知キーと欠落キーに耐える。`Default` は `version` を `SETTINGS_VERSION` にする。`save` は `path.with_extension("json.tmp")` に書いてから `rename` する(原子的)。`load` はファイル無し→(default, None)、パース失敗→(default, Some("設定ファイルを読めませんでした…")), `version > SETTINGS_VERSION` → Some(警告)。`ResultsFilter::matches` はパス文字列を `#[cfg(windows)]` では小文字化して比較する。`GuiApp::new` は `GuiSettings::load` の結果を各フィールドへ適用し、`persist_settings()` で保存する。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test settings::` と `cargo test config::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/settings.rs src/config.rs src/lib.rs src/bin/gui
git commit -m "feat(settings): persist GUI settings and scan config as JSON"
```

---

### Task 4: 設定ウィンドウ+設定検索(`settings_ui.rs`)

**Files:**
- Create: `src/bin/gui/settings_ui.rs`
- Modify: `src/bin/gui/main.rs` (`mod settings_ui;`), `src/bin/gui/app.rs`(`show_settings_window`, ツールバーに「Settings」ボタン)
- Test: `src/bin/gui/settings_ui.rs`(`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `GuiSettings`(Task 3)
- Produces: `pub fn matches_search(label: &str, query: &str) -> bool`、`pub fn settings_window(app: &mut GuiApp)`(eguiウィンドウ。セクション見出しは「General」「Scan」「Results」「Actions」)。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn search_is_case_insensitive_and_matches_substrings() {
    assert!(matches_search("Thumbnail position", "thumb"));
    assert!(matches_search("Thumbnail position", "THUMB"));
    assert!(!matches_search("Thumbnail position", "codec"));
}

#[test]
fn empty_query_matches_everything() {
    assert!(matches_search("anything", ""));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui settings_ui::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

`settings_window` は検索 `TextEdit` と各行を描画する。行は `label` とウィジェットの組で持ち、`matches_search(label, query)` が偽の行は描画しない。編集された項目は `app.persist_settings()` を呼ぶ。
このタスクで描画する行: Dark mode(チェックで `ctx.set_theme`)、Thumbnail position(%)、Thumbnail cache limit、Compact rows、Show delta、Dupes only、Results filter(contains/not/size min/max)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui settings_ui::`
Expected: PASS。

- [ ] **Step 5: 手動確認とCommit**

起動してウィンドウを開き、検索で行が絞られることを確認(スクリーンショットのピクセル解析)。

```bash
git add src/bin/gui
git commit -m "feat(gui): add a searchable settings window"
```

---

### Task 5: メディア属性(解像度・コーデック・ビットレート・FPS)をパイプラインに通す

**Files:**
- Modify: `src/probe.rs`(`MediaInfo.bitrate_bps`)、`src/scan.rs`(`ScannedEntry` の新フィールド)、`src/cache.rs`(`CachedFile` と列・マイグレーション)、`src/session.rs`(`SessionEntry` の新フィールド)
- Test: 各ファイルの `#[cfg(test)]`

**Interfaces:**
- Consumes: `probe::MediaInfo`, `probe::StreamInfo`
- Produces:
  - `MediaInfo { bitrate_bps: Option<u64>, .. }`
  - `ScannedEntry { width: Option<u32>, height: Option<u32>, bitrate: Option<u64>, codec: Option<String>, fps: Option<f64>, .. }`
  - `CachedFile` に同じ5フィールド、`files` テーブルに `width, height, bitrate, codec, fps` 列
  - `SessionEntry` に同じ5フィールド(`#[serde(default)]`)
  - `pub fn media_facts(entry: &ScannedEntry) -> crate::quality::MediaFacts`(scan.rs)

- [ ] **Step 1: 失敗するテストを書く**

```rust
// probe.rs
#[test]
fn parses_format_bitrate() {
    let json = r#"{ "streams": [], "format": { "duration": "10", "bit_rate": "1500000" } }"#;
    assert_eq!(parse_ffprobe_json(json).unwrap().bitrate_bps, Some(1_500_000));
}

// cache.rs: file() ヘルパーに新フィールドを足した上で
#[test]
fn stores_media_attributes() {
    let (_dir, cache) = temp_cache();
    let entry = CachedFile { width: Some(1920), height: Some(1080), bitrate: Some(4_000_000), codec: Some("h264".into()), fps: Some(29.97), ..file("a.mp4", 10, 1, None) };
    cache.upsert_file(&entry).unwrap();
    assert_eq!(cache.get_file("a.mp4").unwrap(), Some(entry));
}

// session.rs
#[test]
fn old_sessions_without_media_attributes_still_load() {
    let json = r#"{"root":"C:/v","entries":[{"path":"C:/v/a.mp4","kind":"video","duration":1.0,"size":1,"mtime":1,"too_dark":false,"samples":[]}],"groups":[],"partial_clips":[]}"#;
    let session: SessionData = serde_json::from_str(json).unwrap();
    assert_eq!(session.entries[0].width, None);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test probe::` と `cargo test cache::` と `cargo test session::`
Expected: FAIL(フィールド未定義)。

- [ ] **Step 3: 実装する**

`RawFormat` に `bit_rate: Option<String>` を足し `parse::<u64>` する。`scan_one` は `MediaInfo` から最初の `video` ストリーム(attached_pic以外)の width/height/codec_name/r_frame_rate と format bitrate を取り出し、キャッシュ命中時は `CachedFile` から同じ値を写す。`Cache::open` の既存マイグレーションループに5列を追加。`session.rs` の `entry_from_runtime`/読込側も写す。`media_facts` は `ScannedEntry` → `MediaFacts` の変換。テスト用の `ScannedEntry` コンストラクタ(scan.rs の `entry()` ヘルパー)にも新フィールドを足す。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: 全PASS。

- [ ] **Step 5: Commit**

```bash
git add src/probe.rs src/scan.rs src/cache.rs src/session.rs
git commit -m "feat(core): carry resolution, codec, bitrate and fps through probe, cache and sessions"
```

---

### Task 6: 実効キーパーのモデル(U-1c)

**Files:**
- Modify: `src/selection.rs`, `src/session.rs`(`SessionGroup.keeper`), `src/bin/gui/app.rs`(`keepers: HashMap<usize, PathBuf>` と、既存のグループ表示へのキーパーラジオ+BESTバッジ。Task 11 でこの表示は `results_view.rs` へ移る)
- Test: `src/selection.rs`, `src/session.rs`

**Interfaces:**
- Consumes: `QualityCriteria`, `MediaFacts`(Task 2)、`media_facts`(Task 5)
- Produces:
  - `pub fn effective_keeper(paths: &[PathBuf], facts: &[MediaFacts], criteria: &QualityCriteria, explicit: Option<&Path>) -> Option<PathBuf>`
  - `pub fn movable_paths_for(groups: &[NearDuplicateGroup], selected: &HashSet<PathBuf>, keepers: &[Option<PathBuf>]) -> Vec<PathBuf>`
  - `pub fn select_all_but(groups: &[NearDuplicateGroup], keepers: &[Option<PathBuf>]) -> HashSet<PathBuf>`
  - `SessionGroup { paths, difference, #[serde(default)] keeper: Option<String> }`、`impl SessionData { pub fn keepers(&self) -> Vec<Option<PathBuf>> }`
  - 既存の `movable_paths` / `select_all_but_keeper` / `pair_allowed_by_reference` はそのまま。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn explicit_keeper_wins_over_quality() {
    let paths = vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")];
    let facts = vec![MediaFacts { width: Some(1920), height: Some(1080), ..MediaFacts::default() }, MediaFacts::default()];
    let criteria = QualityCriteria::default();
    assert_eq!(effective_keeper(&paths, &facts, &criteria, Some(Path::new("b.mp4"))), Some(PathBuf::from("b.mp4")));
    assert_eq!(effective_keeper(&paths, &facts, &criteria, None), Some(PathBuf::from("a.mp4")));
}

#[test]
fn stale_explicit_keeper_falls_back_to_best() {
    let paths = vec![PathBuf::from("a.mp4")];
    let facts = vec![MediaFacts::default()];
    assert_eq!(effective_keeper(&paths, &facts, &QualityCriteria::default(), Some(Path::new("gone.mp4"))), Some(PathBuf::from("a.mp4")));
}

#[test]
fn movable_paths_never_include_the_keeper() {
    let groups = vec![NearDuplicateGroup { paths: vec!["a".into(), "b".into()], difference: 1.0 }];
    let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
    let keepers = vec![Some(PathBuf::from("b"))];
    assert_eq!(movable_paths_for(&groups, &selected, &keepers), vec![PathBuf::from("a")]);
    assert_eq!(select_all_but(&groups, &keepers), HashSet::from([PathBuf::from("a")]));
}

#[test]
fn session_keepers_roundtrip_and_old_sessions_default_to_none() {
    let group = SessionGroup { paths: vec!["a".into(), "b".into()], difference: 1.0, keeper: Some("b".into()) };
    let text = serde_json::to_string(&group).unwrap();
    let back: SessionGroup = serde_json::from_str(&text).unwrap();
    assert_eq!(back.keeper.as_deref(), Some("b"));
    let old: SessionGroup = serde_json::from_str(r#"{"paths":["a","b"],"difference":1.0}"#).unwrap();
    assert_eq!(old.keeper, None);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test selection::` と `cargo test session::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

`effective_keeper` は明示キーパーが paths に含まれればそれを、なければ `criteria.best_index(facts)` のメンバーを、facts が空なら先頭を返す。`movable_paths_for` は `selected` のうちキーパーでないものだけを返し、`keepers[i] == None` のグループは先頭をキーパー扱い。`select_all_but` は同じ規則で全グループのキーパー以外を返す。GUI は `keepers` を保持し、再スキャン後に無効なエントリを捨てる。各行にラジオボタン、BESTバッジは品質順の最良メンバーに付ける。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: 全PASS。

- [ ] **Step 5: Commit**

```bash
git add src/selection.rs src/session.rs src/bin/gui
git commit -m "feat(selection): effective keeper with per-group override and quality default"
```

---

### Task 7: サムネイル生成のコア(`thumbnail.rs` + `FrameSource::rgb_frame_at`)

**Files:**
- Create: `src/thumbnail.rs`
- Modify: `src/lib.rs`(`pub mod thumbnail;`), `src/sample.rs`(引数生成関数と `FrameSource` の新メソッド)
- Test: `src/thumbnail.rs`, `src/sample.rs`, `tests/samples_scan.rs` は触らない

**Interfaces:**
- Consumes: `sample::FrameSource`
- Produces:
  - `pub const THUMB_WIDTH: usize = 320;` `pub const THUMB_HEIGHT: usize = 180;`
  - `FrameSource::rgb_frame_at(&self, path: &Path, timestamp_seconds: f64) -> anyhow::Result<Option<Vec<u8>>>`(デフォルトは `bail!`、`CliFfmpeg` は `rgb_frame_args` で実装)
  - `pub fn rgb_frame_args(path: &Path, timestamp: f64, width: usize, height: usize) -> Vec<OsString>`
  - `pub fn thumbnail_time(duration: f64, position_percent: f32) -> f64`
  - `pub fn diff_rgb(a: &[u8], b: &[u8], amplify: u8) -> Vec<u8>`(RGBA。差の大きさに応じた赤系)
  - `pub fn zoomed_uv(zoom: f32, pan: (f32, f32)) -> (f32, f32, f32, f32)`
  - `pub struct ThumbKey { pub path: String, pub mtime: i64, pub size: u64, pub at_seconds_millis: i64 }`(`Eq, Hash, Clone`)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn thumbnail_time_stays_inside_the_clip() {
    assert!((thumbnail_time(100.0, 50.0) - 50.0).abs() < 1e-6);
    assert!(thumbnail_time(100.0, 100.0) < 100.0);
    assert_eq!(thumbnail_time(0.0, 50.0), 0.0);
    assert_eq!(thumbnail_time(100.0, -5.0), 0.0);
    assert_eq!(thumbnail_time(600.0, 10.0), 60.0);
}

#[test]
fn diff_of_identical_frames_is_black() {
    let frame = vec![10u8; 3 * 2];
    let diff = diff_rgb(&frame, &frame, 4);
    assert!(diff.chunks_exact(4).all(|px| px[0] == 0 && px[3] == 255));
}

#[test]
fn diff_marks_changed_pixels_red_and_amplifies() {
    let a = vec![0u8, 0, 0, 0, 0, 0];
    let b = vec![40u8, 0, 0, 0, 0, 0];
    let diff = diff_rgb(&a, &b, 4);
    assert_eq!(diff[0], 160); // 40 * 4
    assert_eq!(diff[3], 255);
    assert_eq!(diff[4], 0); // unchanged pixel
}

#[test]
fn zoom_is_clamped_to_the_frame() {
    let (u0, v0, u1, v1) = zoomed_uv(2.0, (0.0, 0.0));
    assert!((u1 - u0 - 0.5).abs() < 1e-6);
    let (u0, _, u1, _) = zoomed_uv(1.0, (0.9, 0.0));
    assert_eq!((u0, u1), (0.0, 1.0)); // pan clamped at zoom 1
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test thumbnail::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

`rgb_frame_args` は既存の引数関数と同じスタイルで `-ss <t> -i <path> -vf scale=W:H:flags=bicubic,format=rgb24 -frames:v 1 -f rawvideo -` を組み立てる。`diff_rgb` は各ピクセルのRGB差分の最大値を `amplify` 倍して赤チャネルに、alpha は255。`zoomed_uv` は `zoom >= 1.0` にクランプし、pan は `±(1 - 1/zoom)/2` にクランプ。`thumbnail_time` は `duration <= 0` → 0、それ以外は `(duration * percent / 100).clamp(0, duration - 0.05)`。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test thumbnail::` と `cargo test sample::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/thumbnail.rs src/sample.rs src/lib.rs
git commit -m "feat(thumbnail): rgb frame extraction, amplified diff and zoom math"
```

---

### Task 8: サムネイルのSQLiteキャッシュ

**Files:**
- Modify: `src/cache.rs`
- Test: `src/cache.rs`

**Interfaces:**
- Consumes: `thumbnail::ThumbKey`
- Produces:
  - `pub struct CachedThumbnail { pub width: u32, pub height: u32, pub rgba: Vec<u8> }`
  - `pub fn get_thumbnail(&self, key: &ThumbKey) -> rusqlite::Result<Option<CachedThumbnail>>`
  - `pub fn put_thumbnail(&self, key: &ThumbKey, thumb: &CachedThumbnail) -> rusqlite::Result<()>`
  - `pub fn prune_thumbnails(&self) -> rusqlite::Result<usize>`(消えたファイル・mtime/sizeの変わった行を削除)
  - `delete_file` / `clear` は thumbnails も消す。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn thumbnails_roundtrip_and_respect_the_key() {
    let (_dir, cache) = temp_cache();
    let key = ThumbKey { path: "a.mp4".into(), mtime: 1, size: 10, at_seconds_millis: 5000 };
    assert_eq!(cache.get_thumbnail(&key).unwrap(), None);
    let thumb = CachedThumbnail { width: 320, height: 180, rgba: vec![7; 320 * 180 * 4] };
    cache.put_thumbnail(&key, &thumb).unwrap();
    assert_eq!(cache.get_thumbnail(&key).unwrap(), Some(thumb));
    let other_mtime = ThumbKey { mtime: 2, ..key };
    assert_eq!(cache.get_thumbnail(&other_mtime).unwrap(), None);
}

#[test]
fn prune_thumbnails_drops_rows_of_changed_files() {
    let (dir, cache) = temp_cache();
    let present = dir.path().join("present.mp4");
    std::fs::write(&present, b"x").unwrap();
    let key = ThumbKey { path: present.to_string_lossy().into(), mtime: 1, size: 1, at_seconds_millis: 0 };
    cache.put_thumbnail(&key, &CachedThumbnail { width: 1, height: 1, rgba: vec![0; 4] }).unwrap();
    assert_eq!(cache.prune_thumbnails().unwrap(), 0);
    cache.delete_file(&key.path).unwrap();
    assert_eq!(cache.get_thumbnail(&key).unwrap(), None);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test cache::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

`SCHEMA` に `thumbnails(path TEXT NOT NULL, mtime INTEGER NOT NULL, size INTEGER NOT NULL, at_seconds REAL NOT NULL, width INTEGER NOT NULL, height INTEGER NOT NULL, rgba BLOB NOT NULL, PRIMARY KEY(path, mtime, size, at_seconds))` を追加。`prune_thumbnails` は `files` テーブルと突き合わせて mtime/size 不一致か実在しない行を削除。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test cache::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/cache.rs
git commit -m "feat(cache): store generated thumbnails keyed by path, mtime, size and time"
```

---

### Task 9: サムネイルワーカー+比較ビューア(`compare_view.rs`)

**Files:**
- Create: `src/bin/gui/compare_view.rs`
- Modify: `src/bin/gui/main.rs`, `src/bin/gui/app.rs`(ワーカーチャネル、`thumb_cache: HashMap<PathBuf, egui::TextureHandle>`)
- Test: `src/bin/gui/compare_view.rs`(純粋関数のみ)

**Interfaces:**
- Consumes: `thumbnail::*`(Task 7), `Cache`(Task 8), `ScannedEntry`
- Produces:
  - `enum ThumbMessage { Done { path: PathBuf, at_seconds: f64, rgba: Vec<u8>, width: usize, height: usize }, Failed { path: PathBuf, reason: String } }`
  - `pub fn compare_window(app: &mut GuiApp, ui: &mut egui::Ui, group_index: usize)`
  - `pub fn clamp_pan(pan: egui::Vec2, zoom: f32) -> egui::Vec2`(テスト対象)
  - `app.rs` に `spawn_thumb_worker(db: PathBuf, requests: Receiver<ThumbRequest>, out: Sender<ThumbMessage>)`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn pan_is_limited_by_zoom() {
    assert_eq!(clamp_pan(egui::vec2(0.9, -0.9), 1.0), egui::Vec2::ZERO);
    assert_eq!(clamp_pan(egui::vec2(0.9, 0.0), 2.0), egui::vec2(0.25, 0.0));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui compare_view::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

グループの各行の横に「Preview」ボタンを置き、押すと `compare_window` が開く。`compare_window` はグループ内の各メンバーのテクスチャを横並びに表示し、ズームスライダー(1.0〜4.0)・パン(ドラッグ)・「Show diff」トグル(最初のメンバーとの `diff_rgb`)・ホバーで差分表示を持つ。テクスチャが無いメンバーはワーカーにリクエストを送り「Loading…」を出す。ワーカーは `Cache` を開いてキーで引き、無ければ `CliFfmpeg::rgb_frame_at` で生成して保存し、`ThumbMessage` を送る。`ThumbKey` は `ScannedEntry` の size/mtime と `thumbnail_time(entry.duration, app.settings.thumbnail_position_percent)` から作る。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui compare_view::`
Expected: PASS。

- [ ] **Step 5: 手動確認とCommit**

`samples` をスキャンし、グループのPreviewで2本のサムネイルと差分が表示されることを確認。

```bash
git add src/bin/gui
git commit -m "feat(gui): thumbnail comparison viewer with diff overlay and zoom"
```

---

### Task 10: メタデータ比較ウィンドウ(`metadata_view.rs`)

**Files:**
- Create: `src/bin/gui/metadata_view.rs`
- Modify: `src/bin/gui/main.rs`, `src/bin/gui/app.rs`(グループ行に「Metadata」ボタン)
- Test: `src/bin/gui/metadata_view.rs`

**Interfaces:**
- Consumes: `ScannedEntry`(Task 5の属性つき)
- Produces: `pub fn metadata_rows(entries: &[&ScannedEntry]) -> Vec<(String, Vec<String>)>`(行ラベルと各メンバーの値)、`pub fn metadata_window(app: &mut GuiApp, ui: &mut egui::Ui, group_index: usize)`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn rows_cover_every_compared_field() {
    let entry = ScannedEntry { path: "a.mp4".into(), kind: EntryKind::Video, duration: 12.5, samples: vec![], too_dark: false, audio_fingerprint: None, size: 1000, mtime: 0, width: Some(1920), height: Some(1080), bitrate: Some(4_000_000), codec: Some("h264".into()), fps: Some(30.0) };
    let rows = metadata_rows(&[&entry]);
    let labels: Vec<&str> = rows.iter().map(|(label, _)| label.as_str()).collect();
    for expected in ["Duration", "Size", "Resolution", "Codec", "Bitrate", "FPS", "Modified", "Samples"] {
        assert!(labels.contains(&expected), "missing {expected}");
    }
    assert!(rows.iter().find(|(l, _)| l == "Resolution").unwrap().1[0].contains("1920"));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui metadata_view::`
Expected: FAIL(`ScannedEntry` の全フィールド初期化子が必要な点に注意)。

- [ ] **Step 3: 実装する**

`metadata_rows` は `human_size` 等の既存フォーマッタを再利用して文字列を作る(未取得の属性は `-`)。`metadata_window` は `egui::Grid` で行ラベル+各メンバー列を表示する。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui metadata_view::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): metadata comparison window per duplicate group"
```

---

### Task 11: 結果テーブル(列・ソート・コンパクト行・列の表示設定)

**Files:**
- Create: `src/bin/gui/results_view.rs`
- Modify: `src/bin/gui/main.rs`, `src/bin/gui/app.rs`(グループ一覧の描画をこちらへ移す)、`Cargo.toml`(`egui_extras`)
- Test: `src/bin/gui/results_view.rs`

**Interfaces:**
- Consumes: `GuiSettings.columns`(Task 3), `effective_keeper`(Task 6), `media_facts`(Task 5)
- Produces:
  - `pub enum Column { Path, Size, Duration, Resolution, Codec, Bitrate, Fps, Similarity, Modified }`
  - `impl Column { pub fn label(self) -> &'static str; pub fn visible(self, columns: &ColumnVisibility) -> bool }`
  - `pub enum SortColumn { Group, Path, Size, Duration, Similarity, Modified }`
  - `pub fn sort_rows(rows: &mut [Row], sort: SortColumn, descending: bool)`(`Row { group_index: usize, entry_index: usize, path: PathBuf, entry_size: u64 }`。`Row::test(group_index, path, entry_size)` はテスト用コンストラクタ)
  - `pub fn cell_text(column: Column, entry: &ScannedEntry) -> String`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn sorting_by_size_is_numeric_not_lexical() {
    let mut rows = vec![Row::test(0, "a", 1000), Row::test(1, "b", 900), Row::test(2, "c", 100_000)];
    sort_rows(&mut rows, SortColumn::Size, false);
    let sizes: Vec<u64> = rows.iter().map(|row| row.entry_size).collect();
    assert_eq!(sizes, vec![900, 1000, 100_000]);
}

#[test]
fn sorting_descending_reverses() {
    let mut rows = vec![Row::test(0, "a", 1), Row::test(1, "b", 2)];
    sort_rows(&mut rows, SortColumn::Size, true);
    assert_eq!(rows[0].entry_size, 2);
}

#[test]
fn missing_resolution_renders_as_dash() {
    let entry = /* 属性 None の ScannedEntry */;
    assert_eq!(cell_text(Column::Resolution, &entry), "-");
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui results_view::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

`egui_extras::TableBuilder` で列を描画する。ヘッダクリックで `SortColumn` を切替(同じ列なら昇順/降順)。列メニュー(歯車ボタン)で `ColumnVisibility` をトグルし `persist_settings()`。行はグループ単位の CollapsingHeader ではなく、グループ列に「Group N(差分%)」を持つフラットな行とし、グループが変わるところに区切り線を入れる。キーパー行にはラジオと「KEEP」、品質最良には「BEST」バッジ。`compact_rows` で行高を詰める。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui results_view::`
Expected: PASS。

- [ ] **Step 5: 手動確認とCommit**

起動し、列の表示切替・ソートが動き、再起動後も列設定が残ることを確認。

```bash
git add Cargo.toml Cargo.lock src/bin/gui
git commit -m "feat(gui): results table with configurable columns and sorting"
```

---

### Task 12: 結果フィルタバー(永続化)

**Files:**
- Modify: `src/bin/gui/results_view.rs`, `src/bin/gui/app.rs`
- Test: `src/bin/gui/results_view.rs`(`ResultsFilter::matches` は Task 3 でテスト済み。ここでは適用関数)

**Interfaces:**
- Consumes: `ResultsFilter`(Task 3)
- Produces: `pub fn visible_entry(filter: &ResultsFilter, entry: &ScannedEntry) -> bool`(薄いラッパー。テスト用にエッジケースを固定)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn empty_filter_shows_everything() {
    let filter = ResultsFilter::default();
    let entry = /* ScannedEntry サイズ100 */
    assert!(visible_entry(&filter, &entry));
}

#[test]
fn size_bounds_are_inclusive() {
    let filter = ResultsFilter { min_size: Some(100), max_size: Some(200), ..Default::default() };
    assert!(visible_entry(&filter, &entry_with_size(100)));
    assert!(visible_entry(&filter, &entry_with_size(200)));
    assert!(!visible_entry(&filter, &entry_with_size(201)));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui results_view::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

テーブルの上にフィルタ行を置く: パス含む/含まない `TextEdit`、最小/最大サイズ。適用は描画時に `visible_entry` で行を絞る。値は `persist_settings()` で保存。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui results_view::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): persisted results filter bar"
```

---

### Task 13: デルタ値表示と重複のみ表示のトグル

**Files:**
- Modify: `src/bin/gui/results_view.rs`
- Test: `src/bin/gui/results_view.rs`

**Interfaces:**
- Consumes: `Column`, `cell_text`(Task 11)
- Produces:
  - `pub fn delta_text(column: Column, entry: &ScannedEntry, keeper: &ScannedEntry) -> Option<String>`
  - `pub fn visible_rows(rows: &[Row], dupes_only: bool, keepers: &[Option<PathBuf>]) -> Vec<Row>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn delta_is_signed_and_only_for_numeric_columns() {
    let small = entry_with_size(1000);
    let big = entry_with_size(1500);
    assert_eq!(delta_text(Column::Size, &big, &small).as_deref(), Some("+500 B"));
    assert_eq!(delta_text(Column::Size, &small, &big).as_deref(), Some("-500 B"));
    assert_eq!(delta_text(Column::Path, &big, &small), None);
}

#[test]
fn dupes_only_hides_the_keeper_row() {
    let rows = vec![Row::test(0, "keep", 1), Row::test(0, "dupe", 2)];
    let keepers = vec![Some(PathBuf::from("keep"))];
    let visible = visible_rows(&rows, true, &keepers);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].path, PathBuf::from("dupe"));
}

#[test]
fn dupes_only_keeps_everything_when_group_has_no_keeper() {
    let rows = vec![Row::test(0, "a", 1)];
    assert_eq!(visible_rows(&rows, true, &vec![None]).len(), 1);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui results_view::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

ツールバーに「Show delta」「Dupes only」のチェックボックス(設定に永続化)。`delta_text` は数値列(Size, Duration, Bitrate, Fps, Similarity, Resolution=面積)のみ差分文字列を返し、それ以外は `None`。`visible_rows` は `dupes_only` のとき各グループのキーパー行を除く。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui results_view::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): delta values and dupes-only toggles"
```

---

### Task 14: 選択Undoスタック+Ctrl+Z

**Files:**
- Modify: `src/bin/gui/state.rs`, `src/bin/gui/app.rs`
- Test: `src/bin/gui/state.rs`

**Interfaces:**
- Consumes: `HashSet<PathBuf>`
- Produces:
  - `pub struct SelectionUndoStack { snapshots: Vec<HashSet<PathBuf>>, limit: usize }`(`limit` 既定50)
  - `impl SelectionUndoStack { pub fn new(limit: usize) -> Self; pub fn push(&mut self, current: &HashSet<PathBuf>); pub fn undo(&mut self, current: &mut HashSet<PathBuf>) -> bool; pub fn clear(&mut self) }`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn undo_restores_the_previous_selection() {
    let mut stack = SelectionUndoStack::new(50);
    let mut current: HashSet<PathBuf> = HashSet::from([PathBuf::from("a")]);
    stack.push(&current);
    current.insert(PathBuf::from("b"));
    assert!(stack.undo(&mut current));
    assert_eq!(current, HashSet::from([PathBuf::from("a")]));
}

#[test]
fn undo_on_empty_stack_is_a_no_op() {
    let mut stack = SelectionUndoStack::new(50);
    let mut current: HashSet<PathBuf> = HashSet::new();
    assert!(!stack.undo(&mut current));
}

#[test]
fn old_snapshots_are_dropped_past_the_limit() {
    let mut stack = SelectionUndoStack::new(2);
    for i in 0..3 { stack.push(&HashSet::from([PathBuf::from(i.to_string())])); }
    let mut current = HashSet::new();
    stack.undo(&mut current);
    stack.undo(&mut current);
    assert!(!stack.undo(&mut current));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui state::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

一括選択(プリセット、「Select all but keeper」、ignore、チェックボックスの手動切替)の直前に `push` する。`Ctrl+Z` は `undo` を呼んで選択を復元する。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui state::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): selection undo stack bound to Ctrl+Z"
```

---

### Task 15: キーボードショートカット(グループ移動・Alt+K・Delete)

**Files:**
- Modify: `src/bin/gui/results_view.rs`, `src/bin/gui/app.rs`
- Test: `src/bin/gui/results_view.rs`

**Interfaces:**
- Consumes: `keepers`(Task 6), `SelectionUndoStack`(Task 14)
- Produces:
  - `pub fn next_group_index(current: Option<usize>, group_count: usize, forward: bool) -> Option<usize>`
  - `app.focused_group: Option<usize>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn group_navigation_wraps_and_handles_empty() {
    assert_eq!(next_group_index(None, 3, true), Some(0));
    assert_eq!(next_group_index(Some(1), 3, true), Some(2));
    assert_eq!(next_group_index(Some(2), 3, true), Some(0));
    assert_eq!(next_group_index(Some(0), 3, false), Some(2));
    assert_eq!(next_group_index(Some(1), 0, true), None);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui results_view::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

入力処理(テキスト入力中でないときのみ):
- `Ctrl+↑` / `Ctrl+↓`: フォーカスグループを移動しスクロール
- `Alt+K`: フォーカスグループのキーパー以外を未選択にし、次のグループへ
- `Delete`: 選択が空でなければ移動の確認ダイアログを開く
- `Ctrl+Z`: Task 14 の Undo
F2リネームはファイル操作の追加が必要なため波3(アクション)へ送る(このプランでは実装しない)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui results_view::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): keyboard navigation and keep-and-advance shortcut"
```

---

### Task 16: パスの中央省略ウィジェット(`widgets.rs`)

**Files:**
- Create: `src/bin/gui/widgets.rs`
- Modify: `src/bin/gui/main.rs`, `src/bin/gui/results_view.rs`(パス列に使う)
- Test: `src/bin/gui/widgets.rs`

**Interfaces:**
- Consumes: なし
- Produces: `pub fn middle_ellipsis(text: &str, max_chars: usize) -> String`、`pub fn path_label(ui: &mut egui::Ui, path: &Path)`(中央省略表示+ホバーでフルパス)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn short_text_is_unchanged() {
    assert_eq!(middle_ellipsis("a.mp4", 10), "a.mp4");
}

#[test]
fn long_text_keeps_both_ends() {
    let text = "C:\\very\\long\\folder\\name\\video.mp4";
    let out = middle_ellipsis(text, 20);
    assert!(out.starts_with("C:\\very"));
    assert!(out.ends_with("video.mp4"));
    assert!(out.contains('\u{2026}'));
    assert!(out.chars().count() <= 20);
}

#[test]
fn multibyte_text_is_safe() {
    let out = middle_ellipsis("日本語パス/とても長い/ファイル名.mp4", 12);
    assert!(out.chars().count() <= 12);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui widgets::`
Expected: FAIL。

- [ ] **Step 3: 実装する**

文字単位(`chars`)で先頭と末尾に分割し、合計が `max_chars` を超えたら `…` を挟む。`path_label` は `Label` を `Sense::hover` で描き `on_hover_text` にフルパス。長さ上限は利用可能幅から概算(固定 `max_chars` で開始し、後で幅基準に置き換え可)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui widgets::`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): middle-ellipsis path label with full-path tooltip"
```

---

## Self-Review

**1. Spec coverage(波1の範囲):** 設定永続化+検索=Task 3/4、比較ビューア=Task 9、メタデータ比較=Task 10、結果フィルタ=Task 12、列設定・ソート・コンパクト行=Task 11、デルタ値=Task 13、重複のみ=Task 13、ショートカット=Task 15、選択Undo=Task 14、中央省略+ツールチップ=Task 16、キーパーモデル=Task 6、メディア属性=Task 5。漏れなし。F2リネームはファイル操作の追加が必要なため波3へ延期する(このプランに明記)。

**2. ステップ走査:** 各テストは名前とアサーションを持ち、各コードステップはシグネチャか具体的な挙動を固定している。TBD・「適切に処理する」の類はない。

**3. 型の一貫性:** `ColumnVisibility`・`ResultsFilter`・`QualityCriteria`・`MediaFacts`・`ThumbKey`・`CachedThumbnail`・`Row` は定義タスク以降で同じ名前・形を使う。

**4. Review Focus:** (1) 壊れた設定=Task 3のテスト、(2) 0秒・破損動画=Task 7の `thumbnail_time` が0秒をクランプ、(3) 迷子キーパー=Task 6の `stale_explicit_keeper_falls_back_to_best`、(4) 旧スキーマDB=Task 5/8のマイグレーションと既存 `has_column` パターン、(5) 大量結果=Task 11の数値ソートと描画時フィルタ。すべてオーナータスクのテストで固定。

**5. 分量:** 各タスクは数ステップで、実装本体は書かずシグネチャとテストのアサーションに留めている。
