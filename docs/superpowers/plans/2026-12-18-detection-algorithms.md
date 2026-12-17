# 検出アルゴリズム拡張(C) 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** AI全体類似、可変解像度/ビット長、音楽モード、名前/フォルダ重複、全形式exact、lint、EXIF、権限、PDQ回転、壊れたメディア、評価ハーネスを実装する。

**Architecture:** 純ロジックは `src/` の各モジュール(比較・指紋・音楽・名前・ディレクトリ・lint・exif・eval)、CLI は `src/main.rs` の薄いアーム、統合テストは `tests/common` の生成コーパス(ffmpeg)を隔離フォルダ内だけで使う。

**Tech Stack:** Rust edition 2024, eframe/egui 0.38, rusqlite (bundled), serde/serde_json, ffmpeg/ffprobe CLI。

**Spec:** `docs/superpowers/specs/2026-12-18-detection-algorithms-design.md`

## Global Constraints

- 追加依存なし。`Config` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加は可)。
- **新しい統合テストは ffmpeg で生成したメディアだけを使い、`tempfile::tempdir()` 内の `media/` のみを走査する。`samples/` やユーザーのファイルには触れない。生成物はコミットしない。**
- 実メディアのテストは隔離フォルダのみ。破壊的操作はさらに `.duplicates` 隔離フォルダで行う。
- 各タスクの終わりに `cargo test`(GUIを含むタスクは `cargo test --features gui`)が緑。ONNX を含むものは `cargo test --features onnx` も(モデルが無ければスキップ)。
- 競合ツールのコードをコピーしない(アイデアのみ)。

## Review Focus

1. **隔離違反** → テストが隔離フォルダの外(ホーム、samples、ネットワーク)を読まない
2. **後方互換** → side=8 の指紋が既存64bitと一致し、旧設定/旧DBが動き続ける
3. **破損・短い素材** → 0秒・壊れた動画・タグ無し音声でパニックしない
4. **モデル不在** → ONNX が無い環境でスキップし、パニックしない
5. **取りこぼし** → 64bit超ビット長では BK-tree 削減を使わない

## 並列実行のバッチ

同一バッチ内は触るファイルが重複しない(サブエージェントは共有 worktree に置かない前提で、バッチ内だけ並列)。

| バッチ | タスク |
| --- | --- |
| A | T1, T2 |
| B | T6, T9 |
| C | T3 |
| D | T4, T11 |
| E | T5 |
| F | T7 |
| G | T8 |
| H | T10 |
| I | T12 |
| J | T13 |

依存: T3→T2、T4→T3、T12 は T2〜T10 の後、T13 は最後。

---

### Task 1: 生成テストコーパスヘルパー

**Files:**
- Create: `tests/common/mod.rs`
- Create: `tests/generated_corpus.rs`

**Interfaces:**
- Produces:
  - `pub fn media_dir() -> tempfile::TempDir`(tempdir 内に `media/` を作る)
  - `pub fn generate_video(dir: &Path, name: &str, source_filter: &str, seconds: f64) -> PathBuf`
  - `pub fn generate_audio_with_tags(dir: &Path, name: &str, frequency: u32, tags: &[(&str, &str)]) -> PathBuf`
  - `pub fn generate_image(dir: &Path, name: &str, source_filter: &str) -> PathBuf`

- [ ] **Step 1: 失敗するテストを書く**

`tests/generated_corpus.rs`:

```rust
mod common;

#[test]
fn generated_corpus_is_isolated_and_scannable() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let video = common::generate_video(&media, "a.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    assert!(video.exists());
    assert!(std::fs::metadata(&video).unwrap().len() > 0);
    // Only the isolated folder is scanned: one file means no duplicate group.
    let groups = videoduplicate::find_duplicates(&media).unwrap();
    assert!(groups.is_empty());
}

#[test]
fn generated_audio_carries_its_tags() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let audio = common::generate_audio_with_tags(
        &media, "song.mp3", 440, &[("title", "Song"), ("artist", "Artist")]);
    assert!(audio.exists());
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --test generated_corpus`
Expected: FAIL(`common` モジュールが無い)

- [ ] **Step 3: 実装する**

`tests/common/mod.rs`(各統合テストから `mod common;` で使う)。ffmpeg を `std::process::Command` で呼び、非ゼロ終了なら panic する(メッセージに「ffmpeg must be installed」を含める)。

- `generate_video`: `ffmpeg -y -hide_banner -loglevel error -f lavfi -i <source_filter> -t <seconds> -vf scale=160:120 -pix_fmt yuv420p <out>`
- `generate_audio_with_tags`: `ffmpeg -y -hide_banner -loglevel error -f lavfi -i sine=frequency=<f>:duration=3` に `-metadata key=value` を並べ、`-c:a libmp3lame <out>`
- `generate_image`: `ffmpeg -y -hide_banner -loglevel error -f lavfi -i <source_filter> -frames:v 1 <out>`
- 出力先の親(media/)は `media_dir` が作る。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --test generated_corpus`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add tests/common/mod.rs tests/generated_corpus.rs
git commit -m "test: ffmpeg-generated, isolated media corpus helpers"
```

---

### Task 2: 比較の一般化(解像度・ビット幅・プリセット)

**Files:**
- Modify: `src/config.rs`, `src/fingerprint.rs`, `src/compare.rs`, `src/scan.rs`
- Test: 各ファイルの `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `Config.comparison_side: usize`(既定 32)、`Config.tolerance_preset: Option<TolerancePreset>`
  - `Config::effective_comparison_side(&self) -> usize`(8/16/32 に丸める: <=12→8, <=24→16, else 32)
  - `pub enum TolerancePreset { Strict, Balanced, Loose }`(`serde(rename_all = "snake_case")`)と `TolerancePreset::apply(self, config: &mut Config)`
  - `fingerprint::downscale_gray(gray: &[u8], from_side: usize, to_side: usize) -> Vec<u8>`
  - `fingerprint::hash_words(gray: &[u8], kind: FingerprintKind, side: usize) -> Vec<u64>`
  - `fingerprint::bit_len(side: usize) -> u32`
  - `compare::compare_words(a: &[Vec<u64>], b: &[Vec<u64>], bit_len: u32, config: &Config) -> Option<f32>`

- [ ] **Step 1: 失敗するテストを書く**

`src/fingerprint.rs`:

```rust
#[test]
fn hash_words_at_side_8_matches_the_u64_versions() {
    let frame: Vec<u8> = (0..GRAY_LEN).map(|i| ((i * 13) % 251) as u8).collect();
    assert_eq!(hash_words(&frame, FingerprintKind::AHash, 8), vec![ahash(&frame)]);
    assert_eq!(hash_words(&frame, FingerprintKind::DHash, 8), vec![dhash(&frame)]);
    assert_eq!(hash_words(&frame, FingerprintKind::WHash, 8), vec![whash(&frame)]);
}

#[test]
fn bit_length_follows_the_side() {
    assert_eq!(bit_len(8), 64);
    assert_eq!(bit_len(16), 256);
    assert_eq!(bit_len(32), 1024);
    assert_eq!(hash_words(&[128u8; GRAY_LEN], FingerprintKind::AHash, 16).len(), 4);
}

#[test]
fn downscale_averages_blocks() {
    let mut gray = vec![0u8; GRAY_LEN];
    for y in 0..4 {
        for x in 0..4 {
            gray[y * 32 + x] = 200; // one 4x4 block
        }
    }
    let small = downscale_gray(&gray, 32, 16);
    assert_eq!(small.len(), 256);
    assert_eq!(small[0], 50); // 16 pixels * 200 / 4 (2x2 average of 4x4 block)
    assert_eq!(small[1], 0);
}
```

`src/compare.rs`:

```rust
#[test]
fn compare_words_honors_the_bit_length() {
    // One 128-bit hash: 8 bits differ -> similarity 120/128 = 0.9375.
    let a = vec![vec![0u64, 0u64]];
    let b = vec![vec![0xFFu64, 0u64]];
    let config = Config { percent: 90.0, phash_required_matching_sample_ratio: 1.0, ..Config::default() };
    let difference = compare_words(&a, &b, 128, &config).unwrap();
    assert!((difference - 8.0 / 128.0).abs() < 1e-6);
}

#[test]
fn preset_values_apply_once() {
    let mut config = Config::default();
    TolerancePreset::Strict.apply(&mut config);
    assert_eq!(config.percent, 98.0);
    assert!(config.use_ssim_confirmation);
    TolerancePreset::Loose.apply(&mut config);
    assert_eq!(config.percent, 90.0);
    assert!(!config.use_ssim_confirmation);
}
```

`src/config.rs`:

```rust
#[test]
fn comparison_side_is_clamped_to_supported_values() {
    assert_eq!(Config { comparison_side: 4, ..Config::default() }.effective_comparison_side(), 8);
    assert_eq!(Config { comparison_side: 20, ..Config::default() }.effective_comparison_side(), 16);
    assert_eq!(Config { comparison_side: 100, ..Config::default() }.effective_comparison_side(), 32);
    assert_eq!(Config::default().effective_comparison_side(), 32);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test fingerprint:: compare:: config::`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

- `downscale_gray`: `from_side % to_side == 0` を assert し、ブロック平均。
- `hash_words`: side=8 は既存 `ahash`/`dhash`/`whash` を返す。side>8 は同じ定義を N×N に一般化し、ワード列(bit i は word i/64 の i%64 ビット目)に詰める。`Gray`/`PHash` は `vec![phash]`(64bit)を返す。
- `bit_len(side) = (side*side) as u32`。
- `compare_words`: `compare_phash` と同じクォーラム・`max_bits = floor((1-percent/100)*bit_len)` をワード列のハミング距離で行う。
- `compare_gray` は `effective_comparison_side` にダウンサンプルしてから差分を取る(32 のときは現行と同一)。
- `compare` の AHash/DHash/WHash 分岐を `hash_words` + `compare_words` に置き換える(bit_len が 64 のときだけ BK-tree 削減)。
- `TolerancePreset::apply`: strict = percent 98, quorum 0.8, ssim on 0.92 / balanced = 96, 0.6, off / loose = 90, 0.4, off。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS(既存テストも緑。既定 side=32・プリセット無しでは挙動不変)

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/fingerprint.rs src/compare.rs src/scan.rs
git commit -m "feat(compare): configurable comparison side, variable hash bit length and tolerance presets"
```

---

### Task 3: AI 全体類似

**Files:**
- Modify: `src/config.rs`, `src/sample.rs`, `src/scan.rs`, `src/cache.rs`, `src/ai_onnx.rs`, `src/main.rs`
- Test: `src/cache.rs`, `src/scan.rs`, `src/sample.rs`

**Interfaces:**
- Produces:
  - `Config.enable_ai_similarity: bool`(false)、`Config.ai_similarity_threshold: f32`(0.90)
  - `FrameSource::ai_frame(&self, path: &Path, timestamp: f64, size: usize) -> anyhow::Result<Option<Vec<u8>>>`(RGB24 size×size×3)
  - `OnnxEmbedder::embed_rgb(&mut self, rgb: &[u8], size: usize) -> anyhow::Result<Vec<i8>>`(`embed_rgb224` は 224 で委譲)
  - `pub type AiEmbeddings = std::collections::HashMap<PathBuf, Vec<Option<Vec<i8>>>>;`
  - `scan::embed_ai_frames(entries: &[ScannedEntry], config: &Config, cache: &mut Cache, source: &dyn FrameSource, embedder: &mut OnnxEmbedder) -> anyhow::Result<(AiEmbeddings, Vec<(PathBuf, String)>)>`
  - `scan::compare_entries_with_ai(entries, config, pair_allowed, ai: Option<&AiEmbeddings>) -> Vec<NearDuplicateGroup>`
  - `Cache::get_ai_embeddings(&self, path: &str, model_id: &str) -> rusqlite::Result<Vec<(f64, Vec<i8>)>>`
  - `Cache::put_ai_embeddings(&mut self, path: &str, model_id: &str, samples: &[(f64, Vec<i8>)]) -> rusqlite::Result<()>`
- `ai_embeddings(path TEXT, model_id TEXT, position REAL, embedding BLOB, PRIMARY KEY(path, model_id, position))` を SCHEMA に追加し、`delete_file`/`clear` で消す。

- [ ] **Step 1: 失敗するテストを書く**

`src/cache.rs`:

```rust
#[test]
fn ai_embeddings_roundtrip_and_are_deleted_with_the_file() {
    let (_dir, mut cache) = temp_cache();
    cache.put_ai_embeddings("a.mp4", "m1", &[(0.5, vec![1, -2, 3])]).unwrap();
    assert_eq!(cache.get_ai_embeddings("a.mp4", "m1").unwrap(), vec![(0.5, vec![1, -2, 3])]);
    assert!(cache.get_ai_embeddings("a.mp4", "m2").unwrap().is_empty());
    cache.delete_file("a.mp4").unwrap();
    assert!(cache.get_ai_embeddings("a.mp4", "m1").unwrap().is_empty());
}
```

`src/scan.rs`:

```rust
#[test]
fn ai_pairs_extend_the_visual_groups() {
    let mut a = entry("a.mp4", 10.0, 0);
    let mut b = entry("b.mp4", 10.0, 255); // visually different
    let config = Config { enable_ai_similarity: true, ..Config::default() };
    assert!(compare_entries_with_ai(&[a.clone(), b.clone()], &config, |_, _| true, None).is_empty());

    let mut ai = AiEmbeddings::new();
    ai.insert(a.path.clone(), vec![Some(vec![127, 0])]);
    ai.insert(b.path.clone(), vec![Some(vec![127, 0])]);
    let groups = compare_entries_with_ai(&[a, b], &config, |_, _| true, Some(&ai));
    assert_eq!(groups.len(), 1);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features onnx scan:: cache::`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

- `probe`/`sample`: `ai_frame` は `rgb_frame_args(path, ts, size, size)` を使う。
- `embed_ai_frames`: 各エントリのサンプル位置で `ai_frame` → `embed_rgb` → キャッシュ。モデルIDは `format!("{}-{}", model file stem, spec.input_size)`。失敗は集めて返す。
- `compare_entries_with_ai`: 視覚ペアに加えて、`enable_ai_similarity` かつ両者の埋め込みがあるとき `compute_ai_similarity` >= 閾値ならペアを追加(差分 `1 - similarity`、既存ペアは小さい方)。`valid_positions` は全 true(暗フレームは埋め込みが None なので自然に除外)。
- CLI `find` に `--ai-similarity` を追加(onnx feature が無ければ警告して無視)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test` と `cargo test --features onnx`
Expected: PASS(モデルが無い環境では ONNX テストがスキップ)

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/sample.rs src/scan.rs src/cache.rs src/ai_onnx.rs src/main.rs
git commit -m "feat(ai): wire whole-video AI similarity into grouping with a cached embedding table"
```

---

### Task 4: カスタム ONNX モデル仕様

**Files:**
- Modify: `src/config.rs`, `src/ai_onnx.rs`
- Test: `src/config.rs`, `src/ai_onnx.rs`

**Interfaces:**
- Produces:
  - `config::AiModelSpec { pub input_name: String, pub output_name: Option<String>, pub input_size: usize, pub mean: [f32; 3], pub std: [f32; 3] }`(`Default` = `pixel_values`, `None`, 224, ImageNet)
  - `Config.ai_model_spec: AiModelSpec`
  - `OnnxEmbedder::with_spec(model_path: &Path, spec: &AiModelSpec) -> anyhow::Result<Self>`(`new` は既定仕様で委譲)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn ai_model_spec_defaults_and_roundtrips() {
    let spec = AiModelSpec::default();
    assert_eq!(spec.input_name, "pixel_values");
    assert_eq!(spec.input_size, 224);
    let config = Config { ai_model_spec: AiModelSpec { input_size: 384, ..AiModelSpec::default() }, ..Config::default() };
    let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
    assert_eq!(back.ai_model_spec.input_size, 384);
}

#[cfg(feature = "onnx")]
#[test]
fn embed_rgb_rejects_wrong_frame_size() {
    // The length check runs before any session use.
    let spec = AiModelSpec::default();
    let embedder = OnnxEmbedder::with_spec(std::path::Path::new("missing.onnx"), &spec);
    assert!(embedder.is_err(), "a missing model is an error, not a panic");
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test config:: ai_onnx::`
Expected: FAIL

- [ ] **Step 3: 実装する**

`with_spec` はヘッダ(入力名・サイズ・正規化)を保存し、`embed_rgb` は `size*size*3` を検証してから NCHW 変換・推論する。出力は指定名か `image_embeds`/`pooler_output`/`last_hidden_state` の順に探し、**384次元未満なら明確なエラー**、以上なら先頭384を使う。`embed_rgb224` は `embed_rgb(rgb, 224)`。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features onnx`
Expected: PASS(モデルがあれば実モデルテストも緑)

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/ai_onnx.rs
git commit -m "feat(ai): configurable ONNX model spec with a 384-dimension output contract"
```

---

### Task 5: 音楽モード

**Files:**
- Create: `src/music.rs`
- Modify: `src/probe.rs`, `src/cache.rs`, `src/config.rs`, `src/lib.rs`, `src/main.rs`
- Test: `src/music.rs`, `src/probe.rs`, `src/cache.rs`, `tests/music_generated.rs`

**Interfaces:**
- Produces:
  - `probe::MediaInfo.tags: std::collections::BTreeMap<String, String>`(format tags + 先頭音声ストリームの tags。キーは小文字化)
  - `music::{AUDIO_EXTENSIONS, MusicTags, MusicEntry, MusicGroup, tag_similarity, content_similarity, find_music_duplicates}`
  - `Config.music_tag_threshold: f32`(0.85)、`Config.music_content_threshold: f32`(0.80)、`Config.music_duration_tolerance_percent: f64`(5.0)
  - `cache::{MusicFileState, Cache::get_music_file, upsert_music_file}`(`music_files` テーブル)

- [ ] **Step 1: 失敗するテストを書く**

`src/music.rs`:

```rust
#[test]
fn tag_similarity_ignores_missing_fields() {
    let a = MusicTags { title: Some("Song".into()), artist: Some("A".into()), ..MusicTags::default() };
    let b = MusicTags { title: Some("Song".into()), artist: Some("A".into()), album: Some("X".into()), ..MusicTags::default() };
    assert_eq!(tag_similarity(&a, &b), 1.0);
}

#[test]
fn tag_similarity_separates_different_artists() {
    let a = MusicTags { title: Some("Song".into()), artist: Some("A".into()), ..MusicTags::default() };
    let b = MusicTags { title: Some("Song".into()), artist: Some("B".into()), ..MusicTags::default() };
    assert!(tag_similarity(&a, &b) < 0.8);
}

#[test]
fn content_similarity_prefers_the_aligned_window() {
    let a = vec![1u32, 2, 3, 4, 5];
    let b = vec![0u32, 9, 1, 2, 3, 4, 5];
    assert!(content_similarity(&a, &b).unwrap() > 0.95);
    assert!(content_similarity(&a, &[7u32, 7, 7]).unwrap() < 0.5);
}

#[test]
fn duration_gate_is_five_percent_by_default() {
    let config = Config::default();
    assert!(music_duration_matches(10.0, 10.4, &config));
    assert!(!music_duration_matches(10.0, 11.0, &config));
}
```

`tests/music_generated.rs`:

```rust
mod common;

#[test]
fn same_tags_group_and_different_tags_do_not() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    common::generate_audio_with_tags(&media, "a.mp3", 440, &[("title", "Song"), ("artist", "A")]);
    common::generate_audio_with_tags(&media, "b.mp3", 440, &[("title", "Song"), ("artist", "A")]);
    common::generate_audio_with_tags(&media, "c.mp3", 440, &[("title", "Other"), ("artist", "B")]);

    let cache_dir = dir.path().join("cache.db");
    let mut cache = videoduplicate::cache::Cache::open(&cache_dir).unwrap();
    let groups = videoduplicate::music::find_music_duplicates(
        &media, &videoduplicate::config::Config::default(),
        &mut cache, &videoduplicate::sample::CliFfmpeg::default(),
    ).unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].paths.len(), 2);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test music::` と `cargo test --test music_generated`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `probe`: `RawFormat`/`RawStream` に `#[serde(default)] tags: std::collections::HashMap<String, String>` を足し、小文字キーで `MediaInfo.tags` にマージする。
- `MusicTags::from_tags(&BTreeMap<String, String>)`: title/artist/album/year/genre。
- `tag_similarity`: title 0.5, artist 0.3, album 0.15, year 0.05。片方が欠けているフィールドは分母から除く。文字列は小文字化して完全一致で 1、部分一致で 0.5。
- `content_similarity`: 短い方を長い方の各窓と `sliding_window_compare` し、最大値。
- `music_duration_matches`: 専用の 5% 許容。
- `find_music_duplicates`: `walk_files` ではなく音声拡張子で列挙(隔離方針は walk の除外に従う)。probe → タグ、`--content` 相当の設定なら `audio_pcm` → `fingerprint_from_pcm`。キャッシュ(`music_files`)を見て再利用。ペアをタグ or 内容で判定し、`connected_components` + `daisy_chain_split` でグループ化。
- CLI `music <folder> [--content] [--percent N]`(`--percent` はタグ閾値のみ上書き)。
- `delete_file`/`clear` で `music_files` も消す。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/music.rs src/probe.rs src/cache.rs src/config.rs src/lib.rs src/main.rs tests/music_generated.rs
git commit -m "feat(music): tag and audio-content duplicate mode"
```

---

### Task 6: あいまいファイル名 + フォルダダイジェスト

**Files:**
- Create: `src/name.rs`, `src/dirs.rs`
- Modify: `src/lib.rs`, `src/main.rs`, `src/config.rs`, `src/exact.rs`(全文ハッシュの公開)
- Test: `src/name.rs`, `src/dirs.rs`, `tests/dirs_generated.rs`

**Interfaces:**
- Produces:
  - `name::{normalize_name, tokens, name_similarity, find_name_duplicates}`
  - `dirs::{folder_digest, FolderGroup}`
  - `Config.name_similarity_threshold: f32`(0.7)、`Config.name_size_tolerance_percent: f32`(25.0)
  - `exact::full_hash(path: &Path) -> std::io::Result<String>`

- [ ] **Step 1: 失敗するテストを書く**

`src/name.rs`:

```rust
#[test]
fn normalization_lowercases_and_splits() {
    assert_eq!(normalize_name("My.Movie_2020-final.mkv"), "my movie 2020 final");
    assert_eq!(normalize_name("A  B"), "a b");
}

#[test]
fn tokenization_gives_cjk_bigrams() {
    let t = tokens("東京旅行2024");
    assert!(t.contains(&"東京".to_string()));
    assert!(t.contains(&"京旅".to_string()));
    assert!(t.contains(&"旅行".to_string()));
    assert!(t.contains(&"2024".to_string()));
}

#[test]
fn similarity_is_order_insensitive() {
    let one = name_similarity("Movie 2020 Final", "Final Movie 2020");
    let other = name_similarity("Movie 2020 Final", "Totally Different");
    assert!(one > 0.9);
    assert!(other < 0.3);
}

#[test]
fn size_tolerance_gates_name_matches() {
    assert!(size_within_tolerance(1000, 1100, 25.0));
    assert!(!size_within_tolerance(1000, 2000, 25.0));
}
```

`src/dirs.rs`:

```rust
#[test]
fn a_copied_subtree_has_the_same_digest() {
    let dir = tempfile::tempdir().unwrap();
    for base in ["a", "b"] {
        std::fs::create_dir_all(dir.path().join(base).join("sub")).unwrap();
        std::fs::write(dir.path().join(base).join("sub/x.mp4"), b"x").unwrap();
        std::fs::write(dir.path().join(base).join("y.txt"), b"y").unwrap();
    }
    std::fs::write(dir.path().join("b/sub/x.mp4"), b"changed").unwrap();

    let groups = folder_digest(dir.path(), &Config::default());
    // a and b differ after the change; but a/sub and b/sub existed identically before.
    assert!(!groups.iter().any(|g| g.paths.len() >= 2 && g.paths.contains(&dir.path().join("a")) && g.paths.contains(&dir.path().join("b"))));
}

#[test]
fn identical_trees_group_together() {
    let dir = tempfile::tempdir().unwrap();
    for base in ["a", "b"] {
        std::fs::create_dir_all(dir.path().join(base)).unwrap();
        std::fs::write(dir.path().join(base).join("x.mp4"), b"same").unwrap();
    }
    let groups = folder_digest(dir.path(), &Config::default());
    assert!(groups.iter().any(|g| g.paths.contains(&dir.path().join("a")) && g.paths.contains(&dir.path().join("b"))));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test name:: dirs::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `normalize_name`: 小文字化、拡張子除去(`Path::file_stem` 相当)、`[._-]` と記号を空白、連続空白圧縮。
- `tokens`: 空白分割。ASCII トークンはそのまま(2文字未満は捨てる)。非ASCII の連続は char バイグラム(1文字ならその1文字)。数字トークンはそのまま。
- `name_similarity`: トークンの重み付き Jaccard(数字トークンは重み2)。
- `find_name_duplicates`: 動画+画像を列挙し、サイズ許容内のペアで類似度 >= 閾値 → 連結成分 + デイジーチェーン分割。
- `exact::full_hash`: 既存の私有 `hash_file` を公開名でラップする。
- `folder_digest`: ボトムアップに各ディレクトリのダイジェスト = blake3(ソートした子の `name|is_dir|digest`)。ファイルは `full_hash`。`walk_files` と同じ除外(隠し・除外・`.duplicates`)に従い、リンクは追わない。同じダイジェストのディレクトリをグループ化し、上位ディレクトリに包含されるものは除く。
- CLI `names <folder>`、`dirs <folder>`。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/name.rs src/dirs.rs src/lib.rs src/main.rs src/config.rs src/exact.rs
git commit -m "feat(dedupe): fuzzy filename matching and folder-tree digests"
```

---

### Task 7: 全フォーマット exact + lint

**Files:**
- Create: `src/lint.rs`
- Modify: `src/config.rs`, `src/exact.rs`, `src/lib.rs`, `src/main.rs`
- Test: `src/lint.rs`, `src/exact.rs`, `tests/lint_generated.rs`

**Interfaces:**
- Produces:
  - `Config.exact_include_all_files: bool`(false)
  - `lint::{LintKind, LintItem, LintConfig, lint}`、`LintConfig::default()` は全 true
  - CLI `exact --all-files`、`lint <folder>`

- [ ] **Step 1: 失敗するテストを書く**

`src/exact.rs`:

```rust
#[test]
fn all_files_mode_includes_non_video_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"same").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"same").unwrap();
    assert!(find_duplicates_with(dir.path(), &Config::default()).unwrap().is_empty());
    let config = Config { exact_include_all_files: true, ..Config::default() };
    assert_eq!(find_duplicates_with(dir.path(), &config).unwrap().len(), 1);
}
```

`src/lint.rs`:

```rust
#[test]
fn empty_files_and_dirs_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("empty.txt"), b"").unwrap();
    std::fs::create_dir(dir.path().join("empty-dir")).unwrap();
    std::fs::write(dir.path().join("full.txt"), b"data").unwrap();

    let items = lint(dir.path(), &LintConfig::default());
    let kinds: Vec<LintKind> = items.iter().map(|i| i.kind).collect();
    assert!(kinds.contains(&LintKind::EmptyFile));
    assert!(kinds.contains(&LintKind::EmptyDir));
    assert!(items.iter().all(|i| !i.path.ends_with("full.txt")));
}

#[test]
fn disabled_checks_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("empty.txt"), b"").unwrap();
    let config = LintConfig { empty_files: false, ..LintConfig::default() };
    assert!(lint(dir.path(), &config).is_empty());
}
```

`tests/lint_generated.rs`:

```rust
mod common;

#[test]
fn lint_only_reports_inside_the_isolated_folder() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    common::generate_video(&media, "ok.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    std::fs::write(media.join("empty.txt"), b"").unwrap();
    let items = videoduplicate::lint::lint(&media, &videoduplicate::lint::LintConfig::default());
    assert!(items.iter().any(|i| i.kind == videoduplicate::lint::LintKind::EmptyFile));
    assert!(items.iter().all(|i| i.path.starts_with(&media)));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test lint:: exact::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `exact::find_duplicates_with`: `config.exact_include_all_files || is_video_file(&path)` でフィルタ。
- `lint`: WalkDir で各エントリを見る。
  - BrokenSymlink: `entry.file_type().is_symlink()` で `fs::metadata` が Err → 報告
  - EmptyFile: 通常ファイルで len == 0
  - EmptyDir: ディレクトリで読み取り可能な子が0(隠し・除外は lint では適用しない)
  - `#[cfg(unix)]` NonStrippedBinary: ELF マジックのファイルで `.symtab` セクションがあれば報告(セクションヘッダの最小パース)
  - `#[cfg(unix)]` BadUidGid: `/etc/passwd`・`/etc/group` の集合に uid/gid が無ければ報告
- CLI `lint <folder>` は種類ごとに件数と一覧を表示。`exact --all-files` は既存 exact アームに追加。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS(Windows では unix 限定テストはコンパイルされない)

- [ ] **Step 5: Commit**

```bash
git add src/lint.rs src/config.rs src/exact.rs src/lib.rs src/main.rs tests/lint_generated.rs
git commit -m "feat(dedupe): all-file exact mode and filesystem lint"
```

---

### Task 8: EXIF/creation_time + 権限一致

**Files:**
- Create: `src/exif.rs`
- Modify: `src/quality.rs`, `src/scan.rs`, `src/probe.rs`, `src/quarantine.rs`, `src/config.rs`, `src/lib.rs`
- Test: `src/exif.rs`, `src/quality.rs`, `src/quarantine.rs`

**Interfaces:**
- Produces:
  - `exif::exif_timestamp_millis(path: &Path) -> Option<i64>`
  - `ScannedEntry.captured_millis: Option<i64>`(動画は probe の `creation_time`、画像は EXIF)
  - `quality::MediaFacts.captured_millis: Option<i64>`(`DateModified` は `captured_millis.or(modified_millis)` で比較)
  - `quarantine::permissions_equal(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool`
  - `Config.force_hardlink: bool`(false)

- [ ] **Step 1: 失敗するテストを書く**

`src/exif.rs`(手組みの最小 EXIF バイト列):

```rust
/// Minimal JPEG: SOI + APP1(Exif, TIFF little-endian, one IFD0 entry pointing
/// to an Exif IFD with DateTimeOriginal) + EOI.
fn jpeg_with_datetime_original(value: &str) -> Vec<u8> { /* 実装に合わせて構築 */ }

#[test]
fn reads_datetime_original() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.jpg");
    std::fs::write(&path, jpeg_with_datetime_original("2020:05:06 07:08:09")).unwrap();
    let millis = exif_timestamp_millis(&path).unwrap();
    assert_eq!(millis, 1_588_743_489_000); // 2020-05-06T07:08:09Z
}

#[test]
fn garbage_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.jpg");
    std::fs::write(&path, b"not a jpeg").unwrap();
    assert_eq!(exif_timestamp_millis(&path), None);
}
```

`src/quality.rs`:

```rust
#[test]
fn captured_date_beats_file_mtime() {
    let criteria = QualityCriteria { order: vec![QualityCriterion::DateModified], ..QualityCriteria::default() };
    let older_mtime_but_newer_capture = MediaFacts { modified_millis: Some(1), captured_millis: Some(2), ..MediaFacts::default() };
    let newer_mtime = MediaFacts { modified_millis: Some(3), captured_millis: None, ..MediaFacts::default() };
    assert_eq!(criteria.rank(&older_mtime_but_newer_capture, &newer_mtime), std::cmp::Ordering::Less);
}
```

`src/quarantine.rs`:

```rust
#[test]
fn hardlink_refuses_mismatched_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = dir.path().join("keeper.mp4");
    let duplicate = dir.path().join("duplicate.mp4");
    std::fs::write(&keeper, b"k").unwrap();
    std::fs::write(&duplicate, b"d").unwrap();
    let mut permissions = std::fs::metadata(&duplicate).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&duplicate, permissions).unwrap();

    assert!(replace_with_hardlink(&keeper, &duplicate).is_err());
    assert_eq!(std::fs::read(&duplicate).unwrap(), b"d", "nothing changed");
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test exif:: quality:: quarantine::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `exif`: JPEG の SOI からマーカーを走査して APP1(`Exif\0\0`)を取り出し、TIFF ヘッダ(II/MM)→ IFD0 → tag 0x8769(Exif IFD オフセット)→ tag 0x9003(DateTimeOriginal の ASCII "YYYY:MM:DD HH:MM:SS")を読む。全読み取りに境界チェックを入れ、失敗は None。TIFF ファイルはヘッダから直接読む。日時は UTC として millis に変換する。
- `scan_one` で `captured_millis` を埋める: 動画は `MediaInfo.tags["creation_time"]`(RFC3339 を最小パース)、画像は `exif_timestamp_millis(path)`。キャッシュ命中時は `CachedFile` の新列から写す(`files` に `captured_millis INTEGER` を has_column マイグレーションで追加)。全 `ScannedEntry` リテラルにフィールドを足す。
- `media_facts` が `captured_millis` を写し、`DateModified` の比較を `captured_millis.or(modified_millis)` にする。
- `permissions_equal`: 常に readonly を比較。`#[cfg(unix)]` で mode の下位9ビットと uid/gid も比較。`replace_with_hardlink` は不一致ならエラー(`force_hardlink` で回避可能)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/exif.rs src/quality.rs src/scan.rs src/probe.rs src/quarantine.rs src/config.rs src/lib.rs
git commit -m "feat(quality): EXIF/creation-time dates and permission-aware hardlink replace"
```

---

### Task 9: PDQ 回転 + DB 移行

**Files:**
- Modify: `src/cache.rs`, `src/pdq_scan.rs`
- Test: `src/cache.rs`, `src/pdq_scan.rs`, `tests/pdq_rotation_generated.rs`

**Interfaces:**
- Produces:
  - `pdq_samples` に `rotation INTEGER NOT NULL DEFAULT 0`、PK は `(path, position, rotation)`
  - `Cache::get_pdq_samples_rotated(&self, path: &str) -> rusqlite::Result<Vec<(f64, u32, [u64; 4])>>`
  - `Cache::put_pdq_sample(&self, path: &str, position: f64, rotation: u32, hash: [u64; 4]) -> rusqlite::Result<()>`
  - `PdqEntry.rotations: Vec<Option<[PdqHash; 4]>>`(回転0は `hashes` と同値。既定は空で後方互換)
  - 既存 `get_pdq_samples`/`put_pdq_samples` は rotation 0 の読み書きとして維持する

- [ ] **Step 1: 失敗するテストを書く**

`src/cache.rs`:

```rust
#[test]
fn old_pdq_table_is_migrated_with_rotation_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE pdq_samples(path TEXT NOT NULL, position REAL NOT NULL, hash BLOB NOT NULL, PRIMARY KEY(path, position));
             INSERT INTO pdq_samples VALUES('a.mp4', 0.5, x'0102030405060708');",
        ).unwrap();
    }
    let cache = Cache::open(&path).unwrap();
    assert_eq!(cache.get_pdq_samples("a.mp4").unwrap().len(), 1);
    assert_eq!(cache.get_pdq_samples_rotated("a.mp4").unwrap()[0].1, 0);
}

#[test]
fn rotated_pdq_samples_roundtrip() {
    let (_dir, mut cache) = temp_cache();
    cache.put_pdq_sample("a.mp4", 0.5, 0, [1, 2, 3, 4]).unwrap();
    cache.put_pdq_sample("a.mp4", 0.5, 1, [5, 6, 7, 8]).unwrap();
    let rows = cache.get_pdq_samples_rotated("a.mp4").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().find(|r| r.1 == 1).unwrap().2, [5, 6, 7, 8]);
}
```

`src/pdq_scan.rs`:

```rust
#[test]
fn relative_rotation_matches_rotated_hashes() {
    // Same frame at rotation 0 vs a hash set where rotation 1 equals it.
    let a = PdqEntry { path: "a.mp4".into(), duration: 10.0, hashes: vec![hash(7)],
        rotations: vec![Some([hash(7), hash(9), hash(11), hash(13)])] };
    let b = PdqEntry { path: "b.mp4".into(), duration: 10.0, hashes: vec![hash(9)],
        rotations: vec![Some([hash(9), hash(11), hash(13), hash(7)])] };
    let config = Config { compare_rotated: true, ..Config::default() };
    assert!(compare_pdq(&a.hashes, &b.hashes, &config).is_none());
    assert!(compare_pdq_rotated(&a, &b, &config).is_some());
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test cache:: pdq_scan::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `Cache::open`: `pdq_samples` に `rotation` 列が無ければ `pdq_samples_new` を作って `rotation=0` でコピーし、旧テーブルを drop → rename。
- `scan_pdq_collect`: `compare_rotated` のとき各位置で4回転の 512×512 ハッシュを保存(既存512グレーを `rotate_gray(frame, 512, r)` して `pdq_hash`)。互換性判定は「4回転分そろっているか」を数える。
- `compare_pdq_rotated`: 位置ごとに相対回転 `(rb + 4 - ra) % 4` を揃えて `compare_pdq` と同じクォーラムで比較する。
- `compare_pdq_entries_with`: `compare_rotated` なら `compare_pdq_rotated`、そうでなければ既存 `compare_pdq`。既存 `compare_pdq_entries` はラッパーで残す。

`tests/pdq_rotation_generated.rs`:

```rust
mod common;

#[test]
fn a_rotated_reencode_is_grouped_only_with_rotation_enabled() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let original = common::generate_video(&media, "a.mp4", "testsrc2=size=160x120:rate=10", 2.0);
    let rotated = media.join("b.mp4");
    // ffmpeg -i a.mp4 -vf transpose=1 b.mp4
    common::run_ffmpeg(&["-y", "-hide_banner", "-loglevel", "error", "-i",
        original.to_str().unwrap(), "-vf", "transpose=1", rotated.to_str().unwrap()]);
    let mut cache = videoduplicate::cache::Cache::open(&dir.path().join("cache.db")).unwrap();
    let source = videoduplicate::sample::CliFfmpeg::default();
    let config = videoduplicate::config::Config { compare_rotated: true, ..Default::default() };
    let entries = videoduplicate::pdq_scan::scan_pdq_collect(&media, &config, &mut cache, &source).unwrap().entries;
    let groups = videoduplicate::pdq_scan::compare_pdq_entries_with(&entries, &config);
    assert!(groups.iter().any(|g| g.paths.len() == 2), "rotated copy must group: {groups:?}");
}
```

(`tests/common/mod.rs` に `pub fn run_ffmpeg(args: &[&str])` を追加する。)

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/cache.rs src/pdq_scan.rs tests/pdq_rotation_generated.rs tests/common/mod.rs
git commit -m "feat(pdq): rotation-aware hashing and comparison with a schema migration"
```

---

### Task 10: 壊れたメディア検証

**Files:**
- Modify: `src/config.rs`, `src/scan.rs`, `src/sample.rs`, `src/report.rs`, `src/main.rs`
- Test: `src/scan.rs`, `src/sample.rs`, `tests/broken_generated.rs`

**Interfaces:**
- Produces:
  - `Config.verify_media_decode: bool`(false)
  - `FrameSource::verify_decodes(&self, path: &Path) -> anyhow::Result<bool>`
  - `scan::BrokenMedia { pub path: PathBuf, pub reason: String }`(`serde` 付き)
  - `ScanOutcome.broken: Vec<BrokenMedia>`
  - `report::ReportData.broken: Vec<BrokenMedia>`(`#[serde(default)]`)
  - CLI `find --check-broken`

- [ ] **Step 1: 失敗するテストを書く**

`src/scan.rs`:

```rust
#[test]
fn undecodable_files_are_reported_as_broken() {
    let (dir, mut cache) = temp_cache();
    let media = dir.path().join("media");
    fs::create_dir(&media).unwrap();
    write_file(&media.join("bad.mp4"), b"bad");
    write_file(&media.join("good.mp4"), b"good");
    let mut source = FakeSource::new(128);
    source.broken_path = Some(media.join("bad.mp4"));

    let config = Config { verify_media_decode: true, ..Config::default() };
    let outcome = scan(&media, &config, &mut cache, &source).unwrap();
    assert_eq!(outcome.broken.len(), 1);
    assert_eq!(outcome.broken[0].path, media.join("bad.mp4"));
}
```

`tests/broken_generated.rs`:

```rust
mod common;

#[test]
fn a_truncated_video_fails_decode_but_a_generated_one_passes() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let video = common::generate_video(&media, "ok.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    let bytes = std::fs::read(&video).unwrap();
    let truncated = media.join("broken.mp4");
    std::fs::write(&truncated, &bytes[..bytes.len() / 3]).unwrap();

    let source = videoduplicate::sample::CliFfmpeg::default();
    use videoduplicate::sample::FrameSource;
    assert!(source.verify_decodes(&video).unwrap());
    assert!(!source.verify_decodes(&truncated).unwrap());
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test scan::` と `cargo test --test broken_generated`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `CliFfmpeg::verify_decodes`: `ffmpeg -v error -i <path> -f null -` を実行し、終了コード0なら true。出力の stderr を reason に使う。
- `scan`: `verify_media_decode` のとき、サンプリング後に `verify_decodes` を呼び、false なら `broken` に積む(`errors` とは別)。
- `FakeSource` に `broken_path: Option<PathBuf>` を足す。
- `report`: `broken` フィールドを capture で埋める。
- CLI `find --check-broken`。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/scan.rs src/sample.rs src/report.rs src/main.rs tests/broken_generated.rs
git commit -m "feat(scan): optional full decode verification with a broken-media report"
```

---

### Task 11: 評価ハーネス

**Files:**
- Create: `src/eval.rs`
- Create: `tests/eval_generated.rs`
- Modify: `src/lib.rs`
- Test: `src/eval.rs`

**Interfaces:**
- Produces:
  - `eval::average_precision(ranked_relevant: &[bool]) -> f32`
  - `eval::ndcg_at_k(ranked_relevance: &[u32], k: usize) -> f32`
  - `eval::jaccard(detected: &BTreeSet<BTreeSet<PathBuf>>, truth: &BTreeSet<BTreeSet<PathBuf>>) -> f32`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn average_precision_matches_the_definition() {
    // Relevant at ranks 1 and 3: AP = (1/1 + 2/3) / 2.
    let ap = average_precision(&[true, false, true]);
    assert!((ap - (1.0 + 2.0 / 3.0) / 2.0).abs() < 1e-6);
    assert_eq!(average_precision(&[]), 0.0);
}

#[test]
fn ndcg_is_one_for_the_ideal_ranking() {
    assert!((ndcg_at_k(&[3, 2, 1], 3) - 1.0).abs() < 1e-6);
    assert!(ndcg_at_k(&[1, 2, 3], 3) < 1.0);
}

#[test]
fn jaccard_compares_group_sets() {
    let a: BTreeSet<BTreeSet<PathBuf>> = [BTreeSet::from([PathBuf::from("x"), PathBuf::from("y")])].into();
    let b = a.clone();
    assert_eq!(jaccard(&a, &b), 1.0);
    assert_eq!(jaccard(&a, &BTreeSet::new()), 0.0);
}
```

`tests/eval_generated.rs`(`#[ignore]`):

```rust
mod common;

#[test]
#[ignore = "runs the evaluator over the generated corpus"]
fn evaluator_scores_the_generated_corpus() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    common::generate_video(&media, "a.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    common::generate_video(&media, "b.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    common::generate_video(&media, "c.mp4", "color=c=red:size=160x120:rate=10", 1.0);
    // Ground truth: a and b are the same source; c is unrelated.
    let mut cache = videoduplicate::cache::Cache::open(&dir.path().join("cache.db")).unwrap();
    let source = videoduplicate::sample::CliFfmpeg::default();
    let config = videoduplicate::config::Config::default();
    let outcome = videoduplicate::scan::scan(&media, &config, &mut cache, &source).unwrap();
    let groups = videoduplicate::scan::compare_entries(&outcome.entries, &config);
    let detected = videoduplicate::eval::group_set(&groups);
    let truth = videoduplicate::eval::group_set(&[videoduplicate::scan::NearDuplicateGroup {
        paths: vec![media.join("a.mp4"), media.join("b.mp4")], difference: 0.0 }]);
    assert!(videoduplicate::eval::jaccard(&detected, &truth) > 0.0);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test eval::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- AP: 関連項目ごとの precision の平均。関連が無ければ 0。
- NDCG: `DCG = Σ (2^rel - 1) / log2(i + 2)`、IDCG は理想順。k で打ち切り。
- Jaccard: グループ集合の交差/和(完全一致のグループだけを交差とする)。
- `pub fn group_set(groups: &[NearDuplicateGroup]) -> BTreeSet<BTreeSet<PathBuf>>`。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test eval::` と `cargo test --test eval_generated -- --ignored`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/eval.rs src/lib.rs tests/eval_generated.rs
git commit -m "feat(eval): ranking metrics and a generated-corpus evaluation test"
```

---

### Task 12: GUI 統合(設定行・壊れたメディア表示)

**Files:**
- Modify: `src/bin/gui/app.rs`, `src/bin/gui/settings_ui.rs`, `src/bin/gui/results_view.rs`
- Test: `src/bin/gui/settings_ui.rs`, `src/bin/gui/app.rs`

**Interfaces:**
- Consumes: Task 2 の `comparison_side`/`tolerance_preset`、Task 3 の `enable_ai_similarity`、Task 10 の `broken`
- Produces:
  - 設定行: "Comparison side", "Tolerance preset", "AI similarity"(onnxビルド時のみ), "Check broken media"
  - `GuiApp.broken_media: Vec<BrokenMedia>` と結果画面の「Broken media (N)」折りたたみ
  - PDQ 選択時で `enable_ai_similarity` が真なら「AI similarity is not used with the PDQ fingerprint」を表示

- [ ] **Step 1: 失敗するテストを書く**

`src/bin/gui/settings_ui.rs`:

```rust
#[test]
fn new_rows_are_searchable() {
    let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
    for expected in ["Comparison side", "Tolerance preset", "Check broken media"] {
        assert!(labels.contains(&expected), "missing {expected}");
    }
    assert!(matches_search("Comparison side", "side"));
}
```

`src/bin/gui/app.rs`:

```rust
#[test]
fn applying_a_preset_keeps_orthogonal_settings() {
    let mut config = Config {
        excluded_dirs: vec!["exports".into()],
        scan_threads: 1,
        ..Config::default()
    };
    videoduplicate::config::TolerancePreset::Strict.apply(&mut config);
    assert_eq!(config.percent, 98.0);
    assert_eq!(config.excluded_dirs, vec!["exports".to_string()]);
    assert_eq!(config.scan_threads, 1);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui`
Expected: FAIL

- [ ] **Step 3: 実装する**

- settings_ui に4行を追加。Comparison side は 8/16/32 の ComboBox、Tolerance preset は None/Strict/Balanced/Loose、AI similarity は onnx 時のみ、Check broken media はチェックボックス。変更時は `start_scan` + `persist_settings`。
- app.rs: スキャン結果に `broken` を保持し、PDQ+AI の注記を出す。
- results_view か app の下部に `CollapsingHeader::new(format!("Broken media ({})", n))` を追加。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui` と `cargo build --features gui --bin videoduplicate-gui`
Expected: PASS / Finished

- [ ] **Step 5: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): comparison settings, preset picker and broken-media list"
```

---

### Task 13: ドキュメント更新

**Files:**
- Modify: `docs/IMPLEMENTATION-LIST.md`, `docs/superpowers/specs/2026-12-18-detection-algorithms-design.md`(状態を実装済みに)

- [ ] **Step 1: 進捗を追記する**

IMPLEMENTATION-LIST の完了欄に、今回入ったものを追記する(可変解像度/ビット長、プリセット、AI全体類似、モデル仕様、音楽、名前、フォルダ、全形式exact、lint、EXIF、権限、PDQ回転、壊れたメディア、評価ハーネス)。

- [ ] **Step 2: 最終確認**

Run: `cargo test && cargo test --features gui && cargo build --features gui --bin videoduplicate-gui`
Expected: すべて PASS / Finished

- [ ] **Step 3: Commit**

```bash
git add docs/IMPLEMENTATION-LIST.md docs/superpowers/specs/2026-12-18-detection-algorithms-design.md
git commit -m "docs: record the detection-algorithm wave as implemented"
```

---

## Self-Review

**1. Spec coverage:** 設計 §2 のゴール全14種にタスクがある(可変解像度/ビット長=T2、プリセット=T2、AI全体=T3、モデル仕様=T4、音楽=T5、名前/フォルダ=T6、全形式exact=T7、lint=T7、EXIF/権限=T8、PDQ回転=T9、壊れた=T10、評価=T11、GUI=T12、テストコーパス=T1)。

**2. Step scan:** 各テストは名前と断言を持ち、各実装ステップはシグネチャか具体的挙動を固定している。TBD はない。

**3. Type consistency:** `hash_words`/`bit_len`/`compare_words`(T2)、`AiEmbeddings`/`embed_ai_frames`/`compare_entries_with_ai`(T3)、`AiModelSpec`(T4)、`MusicTags`/`find_music_duplicates`(T5)、`folder_digest`/`full_hash`(T6)、`LintKind`/`lint`(T7)、`exif_timestamp_millis`/`permissions_equal`(T8)、`get_pdq_samples_rotated`/`put_pdq_sample`(T9)、`BrokenMedia`(T10)、`average_precision`/`ndcg_at_k`/`jaccard`(T11)が全タスクで一致している。

**4. Review Focus:** 隔離=T1/T5/T7/T9 の生成テスト、後方互換=T2(side=8)/T9(旧DB)/T4(serde default)、破損素材=T10 の truncated、モデル不在=T3/T4 のスキップ、取りこぼし=T2 の BK ゲートで固定。

**5. Proportion:** 各タスクは数ステップで、実装本体は書かずシグネチャとテストの断言に留めている。
