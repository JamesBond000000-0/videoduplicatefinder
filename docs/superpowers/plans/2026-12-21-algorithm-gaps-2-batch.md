# アルゴリズム・比較 第2弾 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** ハッシュ選択と段階設定、画像リサイズフィルタとMSE、ワード照合の詳細、動画サンプリング範囲・クロップ検出・PDQ鏡像を実装する。

**Architecture:** 既存の exact / fingerprint / compare / name / pdq_scan に純関数と `Config` フィールドを足し、CLI と共有する。新しい既定挙動は変えない(すべて opt-in)。追加依存は SHA-256 のためだけに `sha2` を1つ。

**Tech Stack:** Rust edition 2024, sha2 0.10, 既存の egui_kittest(dev)。

**Spec:** `docs/COMPETITIVE-ANALYSIS.md`

## Global Constraints

- 追加依存は `sha2 = "0.10"` のみ(手書きの SHA-256 より既知の実装が安全)。それ以外の追加なし。
- `Config`/`GuiSettings` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加のみ)。
- **テストに使う動画・画像は FFmpeg で生成した合成サンプルだけ**。隔離した一時フォルダに作り、そのフォルダだけを走査する。実在のメディアは `samples/` に隔離し、テストからは読まない。この計画のテストはテキスト/バイト列と tempdir で足りる。
- 破壊的操作は追加しない。既存の安全契約を変えない。
- 既定のテキスト出力と既存 CLI 挙動を変えない(新機能は opt-in、既定値は現行と同じ)。
- Windows のパス比較は大小文字を無視する。
- 各タスクの終わりに `cargo test`(GUI を含むものは `cargo test --features gui`)が緑の状態でコミットする。

## Review Focus

1. **ハッシュ選択** → 既定 byte-for-byte 不変、内部の `content_hash` は blake3 のまま、既知ベクタで検証。
2. **段階サイズ** → 0 や巨大値を与えてもハング/過剰読込せず、`skip_content_hash` は明示警告付きでだけ動く。
3. **リサイズフィルタ** → 既定 Box は完全に不変、非整数倍では従来どおり縮小しない。
4. **MSE** → 長さ不一致で panic せず既定の assert 規約に従い、表示だけを足してデータモデルを変えない。
5. **ワード照合** → 既定スコアは不変、fuzzy/ordered を有効にしたときだけ変化し、数値トークンの重みが保たれる。
6. **サンプリング範囲** → 既定 0..1 は既存位置と完全一致、範囲変更でキャッシュ位置が不一致になり再サンプルされる。
7. **クロップ** → 均一でない枠を切り過ぎず(半分未満にしない)、既定 off。
8. **PDQ鏡像** → 既存4ローテーションのキャッシュ行を壊さず、フラグ off では従来と同一結果。

---

## 対象ファイルと責務

| ファイル | この計画での責務 |
| --- | --- |
| `Cargo.toml` | `sha2` 追加 |
| `src/config.rs` | 新フィールド9個 |
| `src/exact.rs` | ハッシュ種別、段階サイズ、省略、漸進、区間 |
| `src/fingerprint.rs` | `ScaleFilter`, `mean_squared_error`, サンプリング範囲、クロップ/リサンプル |
| `src/compare.rs` | リサイズフィルタとクロップの適用 |
| `src/name.rs` | fuzzy トークン、順序考慮 |
| `src/pdq_scan.rs` | 8バリアント(4回転+鏡像) |
| `src/cache.rs` | 既存の rotation 列(0..7)をそのまま使う。スキーマ変更なし |
| `src/main.rs` | 新フラグ一式と `hash` の区間オプション |
| `src/bin/gui/results_view.rs` | MSE 表示 |

実行順はタスク番号順。1→2→3 は `exact.rs`、4→8→5 は `fingerprint.rs` を共有する。

---

### Task 1: ハッシュアルゴリズム選択

**Files:**
- Modify: `Cargo.toml`, `src/config.rs`, `src/exact.rs`, `src/main.rs`
- Test: `src/exact.rs` の `mod tests`

**Interfaces:**
- Produces: `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)] pub enum HashKind { #[default] Blake3, Sha256 }`(`label()` 付き)、`Config::exact_hash: HashKind`
- Produces: `pub fn hash_file_with(path: &Path, kind: HashKind) -> std::io::Result<String>`, `pub fn full_hash_with(path: &Path, kind: HashKind) -> std::io::Result<String>`
- Produces(CLI): `--hash <blake3|sha256>`(exact モードと `hash` コマンドに適用)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn sha256_matches_the_nist_vector() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("abc.bin");
    std::fs::write(&file, b"abc").unwrap();
    assert_eq!(
        full_hash_with(&file, HashKind::Sha256).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_ne!(full_hash_with(&file, HashKind::Blake3).unwrap(), full_hash_with(&file, HashKind::Sha256).unwrap());
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib exact::tests::sha256`
Expected: FAIL(`HashKind` 未定義)

- [ ] **Step 3: 実装する**

`Cargo.toml` に `sha2 = "0.10"`。`HashKind` は `config.rs`。`exact.rs` では `sha2::{Digest, Sha256}` と既存の blake3 を1つの `enum` ディスパッチにまとめ、`hash_file` は `hash_file_with(path, HashKind::Blake3)`、`full_hash` も同様に保つ。`find_duplicates_with` の最終段は `config.exact_hash` を使う。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib exact::tests`
Expected: PASS

- [ ] **Step 5: CLI に配線する**

`--hash <blake3|sha256>` を引数ループに追加し、不正値は `usage()`。`hash` サブコマンドと exact の動作が `config.exact_hash` を使うようにする。`usage()` を更新。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add Cargo.toml Cargo.lock src/config.rs src/exact.rs src/main.rs
git commit -m "feat(exact): selectable blake3/sha256 hash"
```

---

### Task 2: 段階ハッシュの設定と content hash 省略

**Files:**
- Modify: `src/config.rs`, `src/exact.rs`, `src/main.rs`
- Test: `src/exact.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::prehash_bytes: u64`(既定 4096)、`Config::midhash_bytes: u64`(既定 65536)、`Config::skip_content_hash: bool`(既定 false)
- Produces(CLI): `--prehash-bytes <n>`, `--midhash-bytes <n>`, `--skip-content-hash`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn stage_sizes_change_where_files_split() {
    let dir = tempfile::tempdir().unwrap();
    // Same first and last byte, different second byte: only the 64 KiB stage
    // (or the full hash) can separate them.
    std::fs::write(dir.path().join("a.mp4"), b"aXc").unwrap();
    std::fs::write(dir.path().join("b.mp4"), b"aYc").unwrap();
    let config = Config { prehash_bytes: 1, midhash_bytes: 2, ..Config::default() };
    let groups = find_duplicates_with(dir.path(), &config).unwrap();
    assert!(groups.is_empty());

    let skipping = Config { skip_content_hash: true, ..config };
    let groups = find_duplicates_with(dir.path(), &skipping).unwrap();
    assert_eq!(groups.len(), 1, "skipping the full hash trusts the stages");
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib exact::tests::stage_sizes`
Expected: FAIL(フィールドが無い)

- [ ] **Step 3: 実装する**

`PREHASH_CHUNK`/`MIDHASH_CHUNK` を `config.prehash_bytes.max(1)` / `config.midhash_bytes.max(1)` に置き換え、`prehash_file(path, chunk)` / `midhash_file(path, chunk)` に引数を足す。`skip_content_hash` のときは最終の全文ハッシュをせず、midhash の hex とサイズから作る識別文字列(`format!("{size}-{mid_hex}")`、12文字以上を保証)を `DuplicateGroup.hash` にする。CLI は `--skip-content-hash` 使用時に stderr へ警告を1行出す。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib exact::tests`
Expected: PASS

- [ ] **Step 5: CLI に3フラグと usage を足す**

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/config.rs src/exact.rs src/main.rs
git commit -m "feat(exact): configurable stages and content-hash skip"
```

---

### Task 3: 漸進的ハッシュと区間ハッシュ

**Files:**
- Modify: `src/config.rs`, `src/exact.rs`, `src/main.rs`
- Test: `src/exact.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::progressive_hash: bool`(既定 false)
- Produces: `pub fn prefix_hash(path: &Path, length: u64, kind: HashKind) -> std::io::Result<Option<String>>`(`None` は「ファイルが length 以下で全体を読んだ」)
- Produces: `pub fn range_hash(path: &Path, offset: u64, length: u64, kind: HashKind) -> std::io::Result<String>`
- Produces(CLI): `--progressive`, `hash <file> [--offset <n>] [--length <n>]`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn prefix_hash_reads_only_the_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("long.bin");
    std::fs::write(&file, vec![7u8; 4096]).unwrap();
    assert!(prefix_hash(&file, 1024, HashKind::Blake3).unwrap().is_some());
    assert!(prefix_hash(&file, 8192, HashKind::Blake3).unwrap().is_none());
}

#[test]
fn range_hash_matches_the_slice_hash() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("data.bin");
    std::fs::write(&file, b"0123456789").unwrap();
    let slice = dir.path().join("slice.bin");
    std::fs::write(&slice, b"2345").unwrap();
    assert_eq!(
        range_hash(&file, 2, 4, HashKind::Blake3).unwrap(),
        full_hash_with(&slice, HashKind::Blake3).unwrap()
    );
    assert_ne!(
        range_hash(&file, 2, 4, HashKind::Blake3).unwrap(),
        range_hash(&file, 3, 4, HashKind::Blake3).unwrap()
    );
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib exact::tests::prefix_hash range_hash`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`prefix_hash` は先頭 `length` バイトを読んでハッシュ化し、ファイルがそれ以下なら `None`。`range_hash` は `seek(offset)` して `length` バイト(EOF まで)をハッシュ化。`find_duplicates_with` は prehash → midhash の後、`progressive_hash` なら 1 MiB → 16 MiB の prefix 段を挟む(`Some` のときだけ分割に使う)。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib exact::tests`
Expected: PASS

- [ ] **Step 5: CLI に配線する**

`--progressive` を足し、`hash` サブコマンドで `--offset`/`--length` を読む(両方指定時 `range_hash`、指定なし `full_hash_with`)。`usage()` を更新。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/config.rs src/exact.rs src/main.rs
git commit -m "feat(exact): progressive stages and range hashing"
```

---

### Task 4: リサイズフィルタ選択

**Files:**
- Modify: `src/config.rs`, `src/fingerprint.rs`, `src/compare.rs`, `src/main.rs`
- Test: `src/fingerprint.rs` の `mod tests`

**Interfaces:**
- Produces: `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)] pub enum ScaleFilter { #[default] Box, Nearest, Triangle }`
- Produces: `pub fn downscale_gray_with(gray: &[u8], from_side: usize, to_side: usize, filter: ScaleFilter) -> Vec<u8>`
- Produces: `Config::scale_filter: ScaleFilter`
- Produces(CLI): `--scale-filter <box|nearest|triangle>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn scale_filters_agree_on_flat_blocks_and_differ_on_gradients() {
    // 4x4 horizontal gradient, downscaled to 2x2 (factor 2).
    let gradient: Vec<u8> = (0..16).map(|i| (i % 4) as u8 * 60).collect();
    let boxed = downscale_gray_with(&gradient, 4, 2, ScaleFilter::Box);
    let nearest = downscale_gray_with(&gradient, 4, 2, ScaleFilter::Nearest);
    let triangle = downscale_gray_with(&gradient, 4, 2, ScaleFilter::Triangle);
    // Box averages each 2x2 block; Nearest takes its centre pixel.
    assert_eq!(boxed, vec![30, 150, 30, 150]);
    assert_eq!(nearest, vec![60, 180, 60, 180]);
    // With factor 2 a tent is the block average, so it equals Box here; the
    // factor-3 test below separates them.
    assert_eq!(triangle, boxed);
    // The default path is exactly the old function.
    assert_eq!(downscale_gray(&gradient, 4, 2), boxed);

    // 6x6 -> 2x2 (factor 3): tent weights the centre more than a flat average.
    let spiky: Vec<u8> = (0..36).map(|i| if i % 3 == 1 { 255 } else { 0 }).collect();
    assert_ne!(
        downscale_gray_with(&spiky, 6, 2, ScaleFilter::Triangle),
        downscale_gray_with(&spiky, 6, 2, ScaleFilter::Box)
    );
}

#[test]
fn hash_side_eight_is_a_64_bit_hash() {
    assert_eq!(bit_len(8), 64);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib fingerprint::tests::scale_filters`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`ScaleFilter` は `config.rs`。`downscale_gray_with` は Box の既存ループ、Nearest は `(y*f + f/2, x*f + f/2)`、Triangle は `sx = (x as f32 + 0.5) * f as f32 - 0.5` の双線形補間(端はクランプ)。`downscale_gray` は Box を呼ぶだけにする。`compare.rs::downscale_to` は `config.scale_filter` を受ける形に変え、`compare_gray` から渡す。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib fingerprint::tests compare::tests`
Expected: PASS

- [ ] **Step 5: CLI に `--scale-filter` を足し、`usage()` を更新**

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/config.rs src/fingerprint.rs src/compare.rs src/main.rs
git commit -m "feat(compare): selectable downscale filter"
```

---

### Task 5: MSE スコア表示

**Files:**
- Modify: `src/fingerprint.rs`, `src/bin/gui/results_view.rs`
- Test: `src/fingerprint.rs` の `mod tests`

**Interfaces:**
- Produces: `pub fn mean_squared_error(a: &[u8], b: &[u8]) -> f32`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn mean_squared_error_is_zero_for_equal_frames() {
    assert_eq!(mean_squared_error(&[10, 20, 30], &[10, 20, 30]), 0.0);
    assert_eq!(mean_squared_error(&[0, 255], &[255, 0]), 65025.0);
    assert!((mean_squared_error(&[0, 10], &[10, 0]) - 100.0).abs() < 1e-6);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib fingerprint::tests::mean_squared_error`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

長さは `percentage_difference` と同じ assert 規約。平均二乗誤差を f32 で返す。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib fingerprint::tests`
Expected: PASS

- [ ] **Step 5: GUI のペア詳細行に表示する**

`results_view.rs` の `pair {}-{}: gray diff ... pHash hamming ...` の行に `MSE {:.0}` を追加する(最初のフレーム同士)。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/fingerprint.rs src/bin/gui/results_view.rs
git commit -m "feat(gui): show MSE in the group details"
```

---

### Task 6: ワード照合の詳細(fuzzy トークン・順序)

**Files:**
- Modify: `src/config.rs`, `src/name.rs`
- Test: `src/name.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::name_fuzzy_tokens: bool`(既定 false)、`Config::name_ordered: bool`(既定 false)
- Produces: `pub fn name_similarity_detailed(a: &str, b: &str, fuzzy: bool, ordered: bool) -> f32`
- Produces(private): `fn levenshtein(a: &str, b: &str) -> usize`, `fn tokens_match(a: &str, b: &str) -> bool`, `fn ordered_lcs(a: &[String], b: &[String]) -> usize`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn fuzzy_tokens_match_plural_and_typo_forms() {
    assert_eq!(tokens_match("video", "video"), true);
    assert_eq!(tokens_match("video", "videos"), true);
    assert_eq!(tokens_match("clip", "clop"), true);
    assert_eq!(tokens_match("abc", "abcd"), false, "short tokens need an exact match");
    let base = name_similarity("holiday video 2020", "holiday videos 2020");
    let fuzzy = name_similarity_detailed("holiday video 2020", "holiday videos 2020", true, false);
    assert!(fuzzy > base);
}

#[test]
fn ordered_similarity_punishes_reordered_tokens() {
    let in_order = name_similarity_detailed("final cut 01", "final cut 01", false, true);
    let swapped = name_similarity_detailed("final cut 01", "cut final 01", false, true);
    assert_eq!(in_order, 1.0);
    assert!(swapped < in_order);
    // Numeric weights are unchanged by the detailed path.
    assert_eq!(weighted_similarity(&token_weights(tokens("2020")), &token_weights(tokens("2020"))), 1.0);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib name::tests::fuzzy_tokens name::tests::ordered_similarity`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`levenshtein` は2行 DP。`tokens_match` は完全一致、または短い方が4文字以上で「前方一致」か「編集距離1以下」。`name_similarity_detailed` は既存の重み付き集合類似度を基本に、fuzzy のとき一致トークンを0.5重みで加点し、ordered のとき `(set_score + lcs / max(len)) / 2` にブレンドする。既定 `name_similarity` は現状のまま。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib name::tests`
Expected: PASS

- [ ] **Step 5: 走査に配線する**

`find_name_duplicates` で `config.name_fuzzy_tokens || config.name_ordered` のとき詳細版を使い、`else` は既存関数。CLI フラグ2つと `usage()` を追加。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/config.rs src/name.rs
git commit -m "feat(names): fuzzy tokens and order-aware similarity"
```

---

### Task 7: サンプリング位置の範囲ノブ

**Files:**
- Modify: `src/config.rs`, `src/fingerprint.rs`, `src/scan.rs`, `src/pdq_scan.rs`, `src/main.rs`
- Test: `src/fingerprint.rs` の `mod tests`

**Interfaces:**
- Produces: `pub fn sample_positions_in_range(thumbnail_count: usize, start: f32, end: f32) -> Vec<f32>`
- Produces: `Config::sample_position_start: f32`(既定 0.0)、`Config::sample_position_end: f32`(既定 1.0)
- Produces(CLI): `--sample-start <0..1>`, `--sample-end <0..1>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn sample_range_maps_positions_and_defaults_to_the_whole_video() {
    assert_eq!(sample_positions_in_range(2, 0.0, 1.0), sample_positions(2));
    let middle = sample_positions_in_range(2, 0.25, 0.75);
    assert!((middle[0] - (0.25 + (1.0 / 3.0) * 0.5)).abs() < 1e-6);
    assert!((middle[1] - (0.25 + (2.0 / 3.0) * 0.5)).abs() < 1e-6);
    assert!(sample_positions_in_range(2, 0.6, 0.6).iter().all(|p| (*p - 0.6).abs() < 1e-6));
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib fingerprint::tests::sample_range`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`sample_positions` は `sample_positions_in_range(count, 0.0, 1.0)` に委譲。範囲は `start + p * (end - start)`(開始 > 終了なら入れ替え、0..1 にクランプ)。`scan.rs` と `pdq_scan.rs` の `sample_positions(config.thumbnail_count)` を範囲版に置き換える(位置がキャッシュキーなので、範囲変更は自然に再サンプルになる)。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib fingerprint::tests`
Expected: PASS

- [ ] **Step 5: CLI に2フラグを足し、`usage()` を更新**

- [ ] **Step 6: コミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/config.rs src/fingerprint.rs src/scan.rs src/pdq_scan.rs src/main.rs
git commit -m "feat(scan): sample position range"
```

---

### Task 8: クロップ(均一枠)検出

**Files:**
- Modify: `src/config.rs`, `src/fingerprint.rs`, `src/compare.rs`, `src/main.rs`
- Test: `src/fingerprint.rs` の `mod tests`

**Interfaces:**
- Produces: `pub fn crop_uniform_borders(gray: &[u8], side: usize, tolerance: u8) -> (usize, usize, usize, usize)`(`x, y, width, height`)
- Produces: `pub fn resize_region_nearest(gray: &[u8], from_side: usize, rect: (usize, usize, usize, usize), to_side: usize) -> Vec<u8>`
- Produces: `Config::crop_borders: bool`(既定 false)
- Produces(CLI): `--crop-borders`

- [ ] **Step 1: 失敗するテストを書く**

```rust
fn bars(side: usize, border: usize) -> Vec<u8> {
    let mut frame = vec![0u8; side * side];
    for y in border..side - border {
        for x in border..side - border {
            frame[y * side + x] = 200;
        }
    }
    frame
}

#[test]
fn uniform_borders_are_cropped_but_never_below_half() {
    assert_eq!(crop_uniform_borders(&bars(32, 4), 32, 8), (4, 4, 24, 24));
    // A featureless frame crops at most side/4 per edge, keeping half the side.
    let solid = vec![0u8; 32 * 32];
    let (_, _, width, height) = crop_uniform_borders(&solid, 32, 8);
    assert_eq!((width, height), (16, 16));
}

#[test]
fn cropped_region_resamples_back_to_the_inner_pattern() {
    // An 8x8 pattern scaled 2x inside 8-pixel uniform borders.
    let inner: Vec<u8> = (0..64).map(|i| (i * 7 % 251) as u8).collect();
    let mut framed = vec![0u8; 32 * 32];
    for y in 0..8 {
        for x in 0..8 {
            for dy in 0..2 {
                for dx in 0..2 {
                    framed[(8 + y * 2 + dy) * 32 + 8 + x * 2 + dx] = inner[y * 8 + x];
                }
            }
        }
    }
    let rect = crop_uniform_borders(&framed, 32, 8);
    assert_eq!(rect, (8, 8, 16, 16));
    assert_eq!(resize_region_nearest(&framed, 32, rect, 8), inner);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib fingerprint::tests::uniform_borders fingerprint::tests::cropped_bars`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`crop_uniform_borders`: 上端から行の最大-最小が tolerance 以下なら内側へ、下端・左端・右端も同様。各辺は `side/4` までしか削らない(残りは常に半分以上)。`resize_region_nearest`: 出力 `(ox, oy)` に対して元座標 `x0 + ox * w / to_side`, `y0 + oy * h / to_side`。`compare_gray` で `config.crop_borders` のとき両フレームに適用してから比較する(pHash 比較はキャッシュ済みハッシュなので対象外、と doc に明記)。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib fingerprint::tests compare::tests`
Expected: PASS

- [ ] **Step 5: CLI に `--crop-borders` を足し、`usage()` を更新**

- [ ] **Step 6: コミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/config.rs src/fingerprint.rs src/compare.rs src/main.rs
git commit -m "feat(compare): uniform-border crop detection"
```

---

### Task 9: PDQ 鏡像比較

**Files:**
- Modify: `src/pdq_scan.rs`, `src/cache.rs`(既存 rotation 列を使用、スキーマ変更なし), `src/config.rs`(既存 `compare_horizontally_flipped` を使用)
- Test: `src/pdq_scan.rs` の `mod tests`

**Interfaces:**
- Changes: `PdqEntry::rotations: Vec<Option<[PdqHash; 8]>>`(0..3 = 4回転、4..7 = 鏡像の4回転。鏡像フラグ off のときは 0..3 のみ)
- Produces: `fn group_variants(rows: &[(f64, u32, [u64; 4])], expected: &[f64], mirror: bool) -> Option<Vec<[PdqHash; 8]>>`
- Produces: `compare_pdq_rotated` が `config.compare_horizontally_flipped` のときだけ 8 バリアント間の最小距離を許す

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn mirrored_hashes_match_only_with_the_flag() {
    let base = [hash(1), hash(2), hash(3), hash(4)];
    let mirrored = [hash(5), hash(6), hash(7), hash(8)];
    let a = PdqEntry { path: "a.mp4".into(), duration: 10.0, hashes: vec![hash(1)],
        rotations: vec![Some([base[0], base[1], base[2], base[3], mirrored[0], mirrored[1], mirrored[2], mirrored[3]])] };
    let b = PdqEntry { path: "b.mp4".into(), duration: 10.0, hashes: vec![hash(5)],
        rotations: vec![Some([hash(5), hash(5), hash(5), hash(5), hash(1), hash(1), hash(1), hash(1)])] };
    let off = Config { compare_rotated: true, compare_horizontally_flipped: false, ..Config::default() };
    let on = Config { compare_rotated: true, compare_horizontally_flipped: true, ..Config::default() };
    assert!(compare_pdq_rotated(&a, &b, &off).is_none());
    assert!(compare_pdq_rotated(&a, &b, &on).is_some());
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib pdq_scan::tests::mirrored_hashes`
Expected: FAIL(型が4要素)

- [ ] **Step 3: 実装する**

`PdqEntry::rotations` を8要素にし、`scan_pdq_collect_with_control` は `compare_horizontally_flipped` のとき鏡像フレーム(`crate::fingerprint::rotate_gray` の前に左右反転)の4回転も `rotation = 4..7` で保存する。`group_variants` は mirror のとき8行/位置、off のとき4行/位置を要求する。`best_rotation_distance` は off なら 0..3 同士、on なら 0..7 同士の最小値を取る。既存の `[PdqHash; 4]` を使うテストは `[PdqHash; 8]` に直す。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib pdq_scan::tests`
Expected: PASS

- [ ] **Step 5: キャッシュ互換を確認する**

鏡像フラグ off では従来どおり4行だけを読み、on でキャッシュに4行しか無ければ `compatible = false` として再サンプルする(`group_variants` が `None` を返す)。スキーマは変えない。

- [ ] **Step 6: コミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/pdq_scan.rs
git commit -m "feat(pdq): mirror-aware rotation comparison"
```

---

## この計画でやらないこと

- **GPU 実行プロバイダ(ONNX EP)**: この環境に GPU が無く、プラットフォーム別の実行時パッケージが必要。
- **音楽タグの近似比較・指紋ゲート**: 指紋はファイル単位で計算済みで、ペアのゲートでは安い窓照合しか節約できない。
- **ワードの IDF 重み**: 数値トークンの既存重みで足り、調整にはラベル付きコーパスが要る。
- **クロップの pHash 側への適用**: pHash はスキャン時にキャッシュされるため、クロップ後のハッシュを再計算するにはキャッシュ設計を変える必要がある。今回はグレー比較のみ。
