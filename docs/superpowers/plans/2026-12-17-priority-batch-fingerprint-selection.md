# 優先バッチ + 視覚指紋選択 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 10ツール調査で挙がった最優先8項目と、視覚指紋(Gray/pHash/AHash/DHash/WHash/PDQ)のGUI選択を、独立にテスト緑へできるタスクで実装する。

**Architecture:** コアの純ロジックは `src/` のライブラリモジュール(指紋・比較・走査・操作計画・レポート)に置き、egui のUIは `src/bin/gui/` から呼ぶ。破壊的操作は「計画 → 再検証 → 最低1本保護 → 実行」の単一経路を通し、既定は dry-run。

**Tech Stack:** Rust edition 2024, eframe/egui 0.38 (glow), rusqlite (bundled), serde/serde_json, ffmpeg CLI, `trash`, `same-file`。

**Spec:** `docs/superpowers/specs/2026-12-17-priority-batch-fingerprint-selection-design.md`

## Global Constraints

- eframe/egui は 0.38 系、Windows で開発するがコードはクロスプラットフォーム。
- 追加依存は `trash`(5系)と `same-file`(1系)のみ。並列化は `std::thread`(rayon は増やさない)。
- `Config` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加は可)。
- 実動画テストは `samples/` のみ。
- 破壊的操作のテストは tempdir(必要なら `.duplicates` 隔離フォルダ)で行う。
- 各タスクの終わりに `cargo test`(GUIを含むタスクは `cargo test --features gui`)が緑。
- 競合ツールのコードはコピーしない(アイデアのみ)。

## Review Focus

1. **破損・権限なしファイルが1本あるスキャン** → 全体を失敗させず、そのファイルだけエラーとして記録される
2. **指紋・回転・SSIMの組合せ** → SSIMは最小差分を出した方位で評価され、回転一致を落とさない
3. **ハードリンク/同一inodeのファイル群** → 二重に計画・隔離・削除されない
4. **ロック中・クロスボリュームのファイル移動** → 失敗しても元ファイルが残る(部分コピーを残さない)
5. **dry-run と旧データ** → dry-run はディスクに触らず、旧設定/旧DBは serde(default) とマイグレーションで動き続ける

## 並列実行のバッチ

サブエージェントは同じ作業ツリーを共有するため、**同じバッチ内のタスクは触るファイルが重複しない**ようにしてある。バッチ内は並列実行でき、バッチ間は順序を守る。

| バッチ | タスク | 根拠 |
| --- | --- | --- |
| A | T1, T2, T4, T5 | fingerprint.rs / walk層 / main.rs / quarantine.rs が互いに独立 |
| B | T3, T6 | T3はT2後、T6はT5後。config+compare+scan+fp と actions+lib+quarantine+Cargo は重ならない |
| C | T7, T8, T10 | T8はT1+T3後、T10はT2後。report+lib / fp+compare+scan / cache+pdq+main は重ならない |
| D | T9, T11 | T9はT2+T3後、T11はT4+T6+T7後。scan系 と main.rs のみ |
| E | T12 | GUI(app.rs / settings_ui.rs)を1タスクに集約 |
| F | T13 | ドキュメント更新 |

---

### Task 1: 64bit指紋(aHash / dHash / wHash)

**Files:**
- Modify: `src/fingerprint.rs`
- Test: `src/fingerprint.rs`(`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: なし
- Produces:
  - `pub fn ahash(gray: &[u8]) -> u64`
  - `pub fn dhash(gray: &[u8]) -> u64`
  - `pub fn whash(gray: &[u8]) -> u64`
  - 3つとも `gray.len() == GRAY_LEN`(1024)を要求し、違えば panic(`phash` と同じ契約)。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn new_hashes_are_stable_and_length_checked() {
    let frame: Vec<u8> = (0..GRAY_LEN).map(|i| (i % 251) as u8).collect();
    for hash in [ahash, dhash, whash] {
        assert_eq!(hash(&frame), hash(&frame));
    }
}

#[test]
fn flat_frame_has_zero_ahash() {
    // No block is above the mean when every pixel is equal.
    assert_eq!(ahash(&[128u8; GRAY_LEN]), 0);
}

#[test]
fn horizontal_gradient_is_all_zero_for_dhash() {
    // dhash bit = left sample > right sample: a rising gradient never sets it.
    let mut frame = vec![0u8; GRAY_LEN];
    for y in 0..32 {
        for x in 0..32 {
            frame[y * 32 + x] = x as u8;
        }
    }
    assert_eq!(dhash(&frame), 0);
}

#[test]
fn ahash_of_a_gradient_has_half_the_bits_set() {
    let mut frame = vec![0u8; GRAY_LEN];
    for y in 0..32 {
        for x in 0..32 {
            frame[y * 32 + x] = x as u8;
        }
    }
    // 8 columns of block means span 4..28: half are above the mean.
    assert_eq!(ahash(&frame).count_ones(), 32);
}

#[test]
fn inverted_frame_differs_for_every_hash() {
    let frame: Vec<u8> = (0..GRAY_LEN).map(|i| ((i * 7) % 251) as u8).collect();
    let inverted: Vec<u8> = frame.iter().map(|v| 255 - v).collect();
    for hash in [ahash, dhash, whash] {
        assert!( (hash(&frame) ^ hash(&inverted)).count_ones() > 20 );
    }
}

#[test]
#[should_panic]
fn ahash_rejects_wrong_length() {
    ahash(&[0u8; 512]);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test fingerprint::`
Expected: FAIL(関数が未定義)

- [ ] **Step 3: 実装する**

`fingerprint.rs` の `phash` の近くに追加する。補助関数はプライベートでよい。

- `ahash`: 32×32 を 4×4 ブロック平均で 8×8 に縮小し、64値の平均より大きいブロックにビットを立てる(行優先、bit i = 8×8 の i 番目)。
- `dhash`: 列 x=0..8 のサンプル位置を `((x as f32 * 31.0 / 8.0).round() as usize)`、行 y=0..7 を `((y as f32 * 31.0 / 7.0).round() as usize)` とし、`sample(x, y) > sample(x + 1, y)` でビットを立てる(8×8=64bit)。
- `whash`: 32×32 に2段の2次元Haar変換をかけ、得られた 8×8 LL 係数64個の中央値より大きい係数にビットを立てる。
- 3つとも `assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");` で始める。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test fingerprint::`
Expected: PASS(既存の phash/ssim テストも緑)

- [ ] **Step 5: Commit**

```bash
git add src/fingerprint.rs
git commit -m "feat(fingerprint): add aHash, dHash and wHash 64-bit variants"
```

---

### Task 2: walk層(スキャンフィルタ + ハードリンク折りたたみ)

**Files:**
- Modify: `Cargo.toml`(`same-file = "1"`), `src/config.rs`, `src/scan.rs`, `src/exact.rs`, `src/pdq_scan.rs`
- Test: `src/scan.rs`, `src/config.rs`, `src/exact.rs`

**Interfaces:**
- Consumes: なし
- Produces:
  - `Config` の新フィールド(すべて `#[serde(default)]` 経由の Default 付き):
    `min_file_size: Option<u64>`, `max_file_size: Option<u64>`,
    `excluded_dirs: Vec<String>`, `max_depth: Option<usize>`,
    `include_hidden_dirs: bool`(既定 false), `treat_hardlinks_as_one: bool`(既定 true)
  - `scan.rs`:
    - `pub fn walk_files(root: &Path, config: &Config) -> Vec<PathBuf>`
    - `pub fn dir_matches_pattern(path: &str, pattern: &str) -> bool`
    - `pub fn fold_hardlinks(paths: Vec<PathBuf>) -> (Vec<PathBuf>, std::collections::BTreeMap<PathBuf, Vec<PathBuf>>)`
    - `ScanOutcome` に `pub aliases: std::collections::BTreeMap<PathBuf, Vec<PathBuf>>` を追加(`Default` で空)
  - `exact.rs`: `pub fn find_duplicates_with(root: &Path, config: &Config) -> std::io::Result<Vec<DuplicateGroup>>`(既存 `find_duplicates` は `Config::default()` で委譲)

- [ ] **Step 1: 失敗するテストを書く**

`src/scan.rs` の tests に追加:

```rust
#[test]
fn walk_applies_size_depth_hidden_and_exclude_filters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    std::fs::create_dir_all(root.join("sub/deep")).unwrap();
    std::fs::create_dir_all(root.join(".cache")).unwrap();
    std::fs::create_dir_all(root.join("exports")).unwrap();
    std::fs::create_dir_all(root.join(".duplicates")).unwrap();
    std::fs::write(root.join("small.mp4"), b"x").unwrap();
    std::fs::write(root.join("big.mp4"), vec![0u8; 2048]).unwrap();
    std::fs::write(root.join("sub/mid.mp4"), vec![0u8; 1024]).unwrap();
    std::fs::write(root.join("sub/deep/deep.mp4"), vec![0u8; 1024]).unwrap();
    std::fs::write(root.join(".cache/hidden.mp4"), vec![0u8; 1024]).unwrap();
    std::fs::write(root.join("exports/exported.mp4"), vec![0u8; 1024]).unwrap();
    std::fs::write(root.join(".duplicates/moved.mp4"), vec![0u8; 1024]).unwrap();

    let config = Config {
        min_file_size: Some(512),
        max_file_size: Some(4096),
        excluded_dirs: vec!["exports".into()],
        max_depth: Some(2),
        ..Config::default()
    };
    let found = walk_files(&root, &config);
    let names: Vec<String> = found
        .iter()
        .map(|p| p.strip_prefix(&root).unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["big.mp4".to_string(), "sub\\mid.mp4".to_string()]
        .into_iter().map(|n| n.replace('\\', std::path::MAIN_SEPARATOR_STR)).collect::<Vec<_>>());
}

#[test]
fn quarantine_dir_stays_excluded_even_when_hidden_dirs_are_included() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    std::fs::create_dir_all(root.join(".duplicates")).unwrap();
    std::fs::create_dir_all(root.join(".cache")).unwrap();
    std::fs::write(root.join(".duplicates/a.mp4"), b"a").unwrap();
    std::fs::write(root.join(".cache/b.mp4"), b"b").unwrap();

    let config = Config { include_hidden_dirs: true, ..Config::default() };
    let found = walk_files(&root, &config);
    assert_eq!(found, vec![root.join(".cache/b.mp4")]);
}

#[test]
fn wildcard_patterns_match_full_paths_case_insensitively() {
    assert!(dir_matches_pattern("C:/media/Exports/clip", "exports*"));
    assert!(dir_matches_pattern("C:/media/sub/temp_x", "*temp*"));
    assert!(!dir_matches_pattern("C:/media/sub/clip", "exports"));
}

#[test]
fn hardlinks_fold_to_one_representative_with_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("a.mp4");
    let link = dir.path().join("b.mp4");
    std::fs::write(&original, b"same").unwrap();
    std::fs::hard_link(&original, &link).unwrap();

    let (representatives, aliases) = fold_hardlinks(vec![link.clone(), original.clone()]);
    assert_eq!(representatives, vec![original.clone()]);
    assert_eq!(aliases.get(&original).unwrap(), &vec![link]);
}
```

`src/exact.rs` の tests に追加:

```rust
#[test]
fn hardlinked_copies_are_not_reported_as_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp4");
    let b = dir.path().join("b.mp4");
    std::fs::write(&a, b"same").unwrap();
    std::fs::hard_link(&a, &b).unwrap();

    assert!(find_duplicates_with(dir.path(), &Config::default()).unwrap().is_empty());
    let config = Config { treat_hardlinks_as_one: false, ..Config::default() };
    assert_eq!(find_duplicates_with(dir.path(), &config).unwrap().len(), 1);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test scan:: walk 2>&1; cargo test exact::`
Expected: FAIL(未定義の関数・フィールド)

- [ ] **Step 3: 実装する**

- `walk_files` は `WalkDir` を `filter_entry` で回し、ディレクトリなら「隠し(既定で除外、`.duplicates` は常に除外)」「`max_depth`」「`excluded_dirs` のパターン一致」で枝を刈る。ファイルは `metadata.len()` がサイズ範囲内なら返す。
- `dir_matches_pattern` は `*` を「任意の文字列」に変換する単純なワイルドカード照合。`#[cfg(windows)]` では両辺を小文字化する。
- `fold_hardlinks` は `same_file::Handle::from_path` で identity を求め、`HashMap<Handle, Vec<PathBuf>>` に集約。各グループをソートし先頭を代表にして `BTreeMap<PathBuf, Vec<PathBuf>>` にエイリアスを入れる。identity が取れないパスは単独の代表として残す。
- `scan()` は `walk_files` → `file_kind` → `fold_hardlinks`(設定が true のとき)→ `scan_one`。`ScanOutcome.aliases` にエイリアスを入れる。
- `exact::find_duplicates_with` は `walk_files` で列挙し、`treat_hardlinks_as_one` のとき `fold_hardlinks` してから既存の3段階ハッシュへ流す。既存 `find_duplicates(root)` は `find_duplicates_with(root, &Config::default())`。
- `pdq_scan::scan_pdq` の列挙を `walk_files` に置き換える。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock src/config.rs src/scan.rs src/exact.rs src/pdq_scan.rs
git commit -m "feat(scan): scan-time filters, shared walker and hardlink folding"
```

---

### Task 3: 指紋種別と比較の分岐

**Files:**
- Modify: `src/config.rs`, `src/compare.rs`, `src/scan.rs`
- Test: `src/config.rs`, `src/compare.rs`

**Interfaces:**
- Consumes: Task 1 の `ahash` / `dhash` / `whash`
- Produces:
  - `config.rs`:
    ```rust
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FingerprintKind { #[default] Gray, PHash, PDQ, AHash, DHash, WHash }
    ```
    `Config` に `pub fingerprint: FingerprintKind`(既定 `Gray`)。
  - `fingerprint.rs`: `pub fn hash_for(kind: crate::config::FingerprintKind, gray: &[u8], phash: u64) -> u64`(Gray/PHash は `phash`、AHash/DHash/WHash は各関数、PDQ は 0 を返し呼ばれない)
  - `compare.rs`: `pub fn derived_hashes(set: &SampleSet, kind: FingerprintKind) -> Vec<u64>`

- [ ] **Step 1: 失敗するテストを書く**

`src/compare.rs` の tests に追加:

```rust
#[test]
fn fingerprint_kind_selects_the_comparison() {
    let a = SampleSet { gray: vec![frame(128)], phashes: vec![0] };
    let b = SampleSet { gray: vec![frame(128)], phashes: vec![u64::MAX] };
    // pHash disagrees, gray agrees: the selected kind decides.
    assert_eq!(compare(&a, &b, &Config { fingerprint: FingerprintKind::PHash, ..Config::default() }), None);
    assert!(compare(&a, &b, &Config { fingerprint: FingerprintKind::Gray, ..Config::default() }).is_some());
}

#[test]
fn pdq_kind_is_not_handled_by_the_pair_comparator() {
    let a = SampleSet { gray: vec![frame(1)], phashes: vec![1] };
    let config = Config { fingerprint: FingerprintKind::PDQ, ..Config::default() };
    assert_eq!(compare(&a, &a, &config), None);
}

#[test]
fn ahash_mode_compares_ahash_not_phash() {
    let img = vec![128u8; crate::fingerprint::GRAY_LEN];
    let a = SampleSet { gray: vec![img.clone()], phashes: vec![0] };
    let b = SampleSet { gray: vec![img], phashes: vec![u64::MAX] };
    let config = Config { fingerprint: FingerprintKind::AHash, ..Config::default() };
    assert_eq!(compare(&a, &b, &config), Some(0.0));
}
```

`src/config.rs` の tests に追加:

```rust
#[test]
fn fingerprint_kind_roundtrips_and_defaults_to_gray() {
    assert_eq!(Config::default().fingerprint, FingerprintKind::Gray);
    let config = Config { fingerprint: FingerprintKind::DHash, ..Config::default() };
    let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
    assert_eq!(back.fingerprint, FingerprintKind::DHash);
    // Old settings files without the key still load.
    let old: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(old.fingerprint, FingerprintKind::Gray);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test compare:: config::`
Expected: FAIL(型が未定義)

- [ ] **Step 3: 実装する**

- `compare_direction`: `config.fingerprint != Gray` のときは指紋で分岐する。`PDQ` は `None`。`PHash` は `compare_phash(&a.phashes, ...)`。`AHash|DHash|WHash` は `derived_hashes` で各位置のハッシュを作り `compare_phash` に渡す(クォーラム機構を共用)。`Gray` のときは既存の `combine_grayscale_and_phash` / `use_phashing` ロジックをそのまま使う。
- `derived_hashes`: `set.gray` の各フレームから `hash_for(kind, frame, set.phashes[i])` を作る。`PHash` は `set.phashes.clone()`。
- `scan.rs` の `phash_candidate_pairs` 呼び出しは、`config.fingerprint` が PHash/AHash/DHash/WHash のとき有効指紋のハッシュで木を作り、`Gray` または回転比較(Task 8)が有効なときは削減しない。既存テスト `bk_candidates_are_a_superset_of_quorum_pairs` は PHash モードで緑のまま。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/compare.rs src/scan.rs src/fingerprint.rs
git commit -m "feat(compare): selectable visual fingerprint with runtime dispatch"
```

---

### Task 4: キャッシュ保守CLI

**Files:**
- Modify: `src/main.rs`
- Test: 手動(一時DB)+ `src/cache.rs` の既存テスト

**Interfaces:**
- Consumes: `Cache::open`, `Cache::prune_missing`, `Cache::clear`, `Cache::vacuum`
- Produces: `videoduplicate cache <prune|clear|vacuum> [--db <path>]`

- [ ] **Step 1: usage と分岐のテストを先に書く(失敗確認用の手動コマンド)**

Run: `cargo run -- cache vacuum --db %TEMP%\vd-cache.db`
Expected: FAIL(`cache` は unknown command で usage 表示)

- [ ] **Step 2: 実装する**

`usage()` に `videoduplicate cache <prune|clear|vacuum> [--db <path>]` を追加し、`match command.as_str()` に `"cache"` アームを足す。`--db` は既存の引数ループで解釈済みなので、`Cache::open(&db)` して各メソッドを呼び、結果(削除件数など)を表示する。

- [ ] **Step 3: 動作を確認する**

Run:
```
cargo run -- cache vacuum --db %TEMP%\vd-cache.db
cargo run -- cache prune --db %TEMP%\vd-cache.db
cargo run -- cache clear --db %TEMP%\vd-cache.db
```
Expected: 各コマンドが成功し、最後に `Cleared the cache` のような結果行が出る。`cargo test cache::` も PASS。

- [ ] **Step 4: Commit**

```bash
git add src/main.rs
git commit -m "feat(cli): expose cache prune, clear and vacuum"
```

---

### Task 5: クロスボリューム move

**Files:**
- Modify: `src/quarantine.rs`
- Test: `src/quarantine.rs`

**Interfaces:**
- Consumes: なし
- Produces: `pub fn move_file(from: &Path, to: &Path) -> std::io::Result<()>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn move_file_moves_within_a_volume() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("a.mp4");
    let to = dir.path().join("sub/b.mp4");
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::write(&from, b"data").unwrap();

    move_file(&from, &to).unwrap();
    assert!(!from.exists());
    assert_eq!(std::fs::read(&to).unwrap(), b"data");
}

#[test]
fn copy_fallback_leaves_the_source_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("a.mp4");
    std::fs::write(&from, b"data").unwrap();
    // Destination directory does not exist: the copy must fail cleanly.
    let to = dir.path().join("missing/b.mp4");
    assert!(copy_then_remove(&from, &to).is_err());
    assert!(from.exists(), "the source must survive a failed fallback");
    assert!(!to.exists());
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test quarantine::`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

- `move_file`: `std::fs::rename` を試す。エラーがクロスデバイス(`ErrorKind::CrossesDevices`、または `raw_os_error()` が Windows 17 / Unix 18)のときだけ `copy_then_remove` にフォールバックし、それ以外のエラーはそのまま返す。
- `copy_then_remove`: `std::fs::copy` → コピー先を open して `sync_all` → `std::fs::remove_file`。どこかで失敗したらコピー先を削除してからエラーを返す。
- `move_to_quarantine` と `undo_move` の `std::fs::rename` を `move_file` に置き換える。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test quarantine::`
Expected: PASS(既存の移動・Undoテストも緑)

- [ ] **Step 5: Commit**

```bash
git add src/quarantine.rs
git commit -m "feat(quarantine): fall back to copy+fsync+remove across volumes"
```

---

### Task 6: 操作計画 `actions.rs`(dry-run / ゴミ箱 / 削除)

**Files:**
- Create: `src/actions.rs`
- Modify: `Cargo.toml`(`trash = "5"`), `src/lib.rs`(`pub mod actions;`), `src/quarantine.rs`(必要なら監査ログの公開)
- Test: `src/actions.rs`

**Interfaces:**
- Consumes: `NearDuplicateGroup`, `quarantine::{move_file, move_to_quarantine_if_unchanged}`
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum FileAction { MoveToQuarantine, MoveTo(PathBuf), Trash, Delete }

  #[derive(Debug, Clone, PartialEq)]
  pub struct PlannedAction { pub path: PathBuf, pub action: FileAction, pub size: u64, pub mtime: i64 }

  #[derive(Debug, Clone, Default, PartialEq)]
  pub struct ActionPlan { pub actions: Vec<PlannedAction>, pub reclaimed_bytes: u64 }

  #[derive(Debug, Clone, Default, PartialEq)]
  pub struct ActionReport { pub done: Vec<PathBuf>, pub failed: Vec<(PathBuf, String)>, pub reclaimed_bytes: u64 }

  pub fn plan(
      groups: &[NearDuplicateGroup],
      keepers: &[Option<PathBuf>],
      selected: &HashSet<PathBuf>,
      action: FileAction,
      facts: &HashMap<PathBuf, (u64, i64)>, // path -> (size, mtime)
  ) -> ActionPlan

  pub fn execute(root: &Path, plan: &ActionPlan, dry_run: bool) -> ActionReport
  ```

- [ ] **Step 1: 失敗するテストを書く**

```rust
fn group(paths: &[&str]) -> NearDuplicateGroup {
    NearDuplicateGroup { paths: paths.iter().map(PathBuf::from).collect(), difference: 0.0 }
}

#[test]
fn plan_keeps_the_keeper_and_dedupes_paths() {
    let groups = [group(&["a", "b"]), group(&["b", "c"])];
    let keepers = [Some(PathBuf::from("a")), Some(PathBuf::from("b"))];
    let selected: HashSet<PathBuf> = ["a", "b", "c"].into_iter().map(PathBuf::from).collect();
    let facts = ["a", "b", "c"].into_iter().map(|p| (PathBuf::from(p), (10, 1))).collect();

    let plan = plan(&groups, &keepers, &selected, FileAction::MoveToQuarantine, &facts);
    // a is a keeper, b is a keeper of the second group: only c is planned.
    assert_eq!(plan.actions.iter().map(|a| a.path.clone()).collect::<Vec<_>>(), vec![PathBuf::from("c")]);
    assert_eq!(plan.reclaimed_bytes, 10);
}

#[test]
fn dry_run_touches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mp4");
    std::fs::write(&file, b"data").unwrap();
    let plan = ActionPlan {
        actions: vec![PlannedAction { path: file.clone(), action: FileAction::Delete, size: 4, mtime: 0 }],
        reclaimed_bytes: 4,
    };
    let report = execute(dir.path(), &plan, true);
    assert_eq!(report.done, vec![file.clone()]);
    assert!(file.exists());
}

#[test]
fn delete_removes_and_quarantine_moves() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp4");
    let b = dir.path().join("b.mp4");
    std::fs::write(&a, b"data").unwrap();
    std::fs::write(&b, b"data").unwrap();
    let meta = std::fs::metadata(&a).unwrap();
    let plan = ActionPlan {
        actions: vec![
            PlannedAction { path: a.clone(), action: FileAction::Delete, size: 4, mtime: 0 },
            PlannedAction { path: b.clone(), action: FileAction::MoveToQuarantine, size: 4,
                            mtime: crate::scan::mtime_millis(&meta) },
        ],
        reclaimed_bytes: 8,
    };
    let report = execute(dir.path(), &plan, false);
    assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
    assert!(!a.exists());
    assert!(!b.exists());
    assert!(dir.path().join(".duplicates/b.mp4").exists());
}

#[test]
fn changed_file_is_refused_not_moved() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mp4");
    std::fs::write(&file, b"data").unwrap();
    let plan = ActionPlan {
        actions: vec![PlannedAction { path: file.clone(), action: FileAction::MoveToQuarantine, size: 999, mtime: 0 }],
        reclaimed_bytes: 4,
    };
    let report = execute(dir.path(), &plan, false);
    assert_eq!(report.failed.len(), 1);
    assert!(file.exists());
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test actions::`
Expected: FAIL(モジュール未定義)

- [ ] **Step 3: 実装する**

- `plan`: グループを回り、各グループのキーパー(`keepers[i]`、無ければ先頭)を保護し、`selected` かつキーパーでないパスを `HashSet` で重複排除して `PlannedAction` にする。`facts` に無いパスは `(0, 0)`。パスでソートする。`reclaimed_bytes` は size の合計。
- `execute`: `dry_run` なら実行せず `done` にパスを積むだけ。実体の `MoveToQuarantine` は `move_to_quarantine_if_unchanged(root, path, size, mtime)`、`Trash` は `trash::delete`、`Delete` は `std::fs::remove_file`、`MoveTo(dest)` は `move_file`(親ディレクトリを作成)。エラーは `failed` に集め、1件の失敗で残りを止めない。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test actions::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock src/actions.rs src/lib.rs src/quarantine.rs
git commit -m "feat(actions): dry-run first action plans with trash and delete"
```

---

### Task 7: レポート `report.rs`(JSON / CSV)

**Files:**
- Create: `src/report.rs`
- Modify: `src/lib.rs`(`pub mod report;`)
- Test: `src/report.rs`

**Interfaces:**
- Consumes: `Config`, `ScannedEntry`, `NearDuplicateGroup`, `PartialClipGroup`, `session::{SessionEntry, SessionGroup, SessionPartialGroup}`
- Produces:
  ```rust
  pub const REPORT_VERSION: u32 = 1;
  #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
  pub struct ReportData {
      pub version: u32,
      pub root: String,
      pub generated_at: u64,
      pub config: Config,
      pub entries: Vec<SessionEntry>,
      pub groups: Vec<SessionGroup>,
      pub partial_clips: Vec<SessionPartialGroup>,
  }
  impl ReportData {
      pub fn capture(root: &Path, config: &Config, entries: &[ScannedEntry],
                     groups: &[NearDuplicateGroup], partial_clips: &[PartialClipGroup]) -> Self;
      pub fn write_json(&self, path: &Path) -> std::io::Result<()>;
      pub fn read_json(path: &Path) -> std::io::Result<Self>;
      pub fn write_csv(&self, path: &Path) -> std::io::Result<()>;
  }
  ```
  CSV 列: `group,difference,keeper,path,size,duration`

- [ ] **Step 1: 失敗するテストを書く**

```rust
fn captured() -> ReportData {
    let entries = [crate::scan::ScannedEntry { /* session tests と同じヘルパーで1件 */ .. }];
    // 実装時: session::tests の entry() 相当をローカルに複製して使う
}

#[test]
fn json_roundtrips_with_config_and_version() {
    let report = captured();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.json");
    report.write_json(&path).unwrap();
    assert_eq!(ReportData::read_json(&path).unwrap(), report);
    assert_eq!(report.version, REPORT_VERSION);
}

#[test]
fn csv_quotes_commas_and_marks_the_keeper() {
    let mut report = captured();
    report.groups[0].keeper = Some("C:/media/a,b.mp4".into());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.csv");
    report.write_csv(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("group,difference,keeper,path,size,duration\n"));
    assert!(text.contains("\"C:/media/a,b.mp4\""));
    assert!(text.lines().any(|line| line.contains(",true,")));
}

#[test]
fn future_versions_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.json");
    std::fs::write(&path, r#"{"version":99,"root":"x","generated_at":0,"config":{},"entries":[],"groups":[],"partial_clips":[]}"#).unwrap();
    let err = ReportData::read_json(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test report::`
Expected: FAIL(モジュール未定義)

- [ ] **Step 3: 実装する**

- `capture` は `SessionData::capture` と同じ変換(`session::entry_from_runtime` 等は非公開のため、`SessionData::capture` を呼んでその `entries/groups/partial_clips` を取り出す形でよい)。
- `generated_at` は `SystemTime::now()` の秒。
- `write_json` は親ディレクトリを作り pretty JSON。
- `read_json` は `version > REPORT_VERSION` を `InvalidData` で拒否。
- `write_csv` はグループごとにメンバー行を出し、キーパー行は `keeper=true`。フィールドに `,` `"` `\n` を含むときは `"` で包み `"` を `""` にエスケープする。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test report::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/report.rs src/lib.rs
git commit -m "feat(report): JSON roundtrip and CSV export of scan results"
```

---

### Task 8: 回転耐性と SSIM の方位一致

**Files:**
- Modify: `src/fingerprint.rs`, `src/compare.rs`, `src/scan.rs`
- Test: `src/fingerprint.rs`, `src/compare.rs`

**Interfaces:**
- Consumes: Task 1 の指紋、Task 3 の `FingerprintKind`
- Produces:
  - `fingerprint.rs`: `pub fn rotate_gray(gray: &[u8], side: usize, quarter_turns: u8) -> Vec<u8>`
  - `compare.rs`: `pub fn compare_with_confirmation(a: &SampleSet, b: &SampleSet, config: &Config) -> Option<f32>`
  - `Config` に `pub compare_rotated: bool`(既定 false)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn four_quarter_turns_are_the_identity() {
    let img: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
    assert_eq!(rotate_gray(&img, 32, 4), img);
    assert_eq!(rotate_gray(&img, 32, 0), img);
}

#[test]
fn one_quarter_turn_moves_the_top_row_to_the_right_column() {
    let mut img = vec![0u8; 32 * 32];
    for x in 0..32 { img[x] = 7; } // top row
    let rotated = rotate_gray(&img, 32, 1);
    for y in 0..32 {
        assert_eq!(rotated[y * 32 + 31], 7, "right column at row {y}");
    }
}

#[test]
fn rotated_frames_match_only_when_the_option_is_on() {
    let img: Vec<u8> = (0..1024).map(|i| ((i * 13) % 251) as u8).collect();
    let rotated = rotate_gray(&img, 32, 1);
    let a = SampleSet { phashes: vec![phash(&img)], gray: vec![img] };
    let b = SampleSet { phashes: vec![phash(&rotated)], gray: vec![rotated] };

    assert_eq!(compare_with_confirmation(&a, &b, &Config::default()), None);
    let config = Config { compare_rotated: true, ..Config::default() };
    assert!(compare_with_confirmation(&a, &b, &config).is_some());
}

#[test]
fn ssim_is_confirmed_on_the_matching_orientation() {
    // A rotated copy passes the hash compare but has low unrotated SSIM.
    let img: Vec<u8> = (0..1024).map(|i| ((i * 29) % 251) as u8).collect();
    let rotated = rotate_gray(&img, 32, 1);
    let a = SampleSet { phashes: vec![phash(&img)], gray: vec![img] };
    let b = SampleSet { phashes: vec![phash(&rotated)], gray: vec![rotated] };
    let config = Config { compare_rotated: true, use_ssim_confirmation: true, ssim_threshold: 0.9, ..Config::default() };
    assert!(compare_with_confirmation(&a, &b, &config).is_some(),
        "SSIM must be evaluated on the winning orientation");
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test fingerprint:: compare::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `rotate_gray`: 90°時計回りを `quarter_turns % 4` 回。出力 `out[y * side + x] = src[(side - 1 - x) * side + y]` の形で実装する。
- `compare`: 方位の列挙を内部関数 `orientations(set: &SampleSet, config: &Config) -> Vec<SampleSet>` に切り出す。`compare_rotated=false` なら従来どおり(鏡像設定のみ)、true なら4回転、鏡像も true なら8方位。各方位の `SampleSet` はグレーを回転し pHash を再計算する。
- `compare_with_confirmation`: `compare` と同じ探索で最小差分の方位を求め、`use_ssim_confirmation` が有効なら**その方位のグレー同士**で `mean_ssim` を評価し、閾値未満なら `None`。
- `scan::compare_entries_with` の「compare の後に mean_ssim」を `compare_with_confirmation` に置き換える。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/fingerprint.rs src/compare.rs src/scan.rs
git commit -m "feat(compare): 90/180/270 rotation tolerance with orientation-aware SSIM"
```

---

### Task 9: 並列スキャン

**Files:**
- Modify: `src/config.rs`(`scan_threads: usize`、既定4), `src/cache.rs`(`busy_timeout`), `src/scan.rs`, `src/sample.rs`(`FrameSource: Send + Sync`)
- Test: `src/scan.rs`

**Interfaces:**
- Consumes: `device::effective_parallelism`, Task 2 の `walk_files`
- Produces:
  - `Config::scan_threads: usize`
  - `pub trait FrameSource: Send + Sync`(既存メソッドは変更なし)
  - `Cache::open` が `PRAGMA busy_timeout=5000` を設定する

- [ ] **Step 1: 失敗するテストを書く**

`src/scan.rs` の tests に追加(既存 `FakeSource` は `Cell` を使っているので、まず `AtomicUsize` 版に置き換える):

```rust
#[test]
fn parallel_scan_matches_the_sequential_result() {
    let (dir, mut cache) = temp_cache();
    let media = dir.path().join("media");
    fs::create_dir(&media).unwrap();
    for i in 0..6 {
        write_file(&media.join(format!("v{i}.mp4")), format!("video-{i}").as_bytes());
    }

    let source = FakeSource::new(128);
    let sequential = scan(&media, &Config { scan_threads: 1, ..Config::default() }, &mut cache, &source).unwrap();
    let parallel = scan(&media, &Config { scan_threads: 4, ..Config::default() }, &mut cache, &source).unwrap();

    let paths = |o: &ScanOutcome| o.entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
    assert_eq!(paths(&sequential), paths(&parallel));
    assert_eq!(parallel.entries.len(), 6);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test scan::parallel`
Expected: FAIL(`scan_threads` 未定義、`FakeSource` が `Send + Sync` でない)

- [ ] **Step 3: 実装する**

- `FrameSource` に `Send + Sync` を付ける。全テストフェイク(`impl FrameSource for` を grep)の `Cell` を `AtomicUsize` か `Mutex` に置き換える。
- `Cache` に `path: PathBuf` を保持させ、`pub fn path(&self) -> &Path` を追加する。
- `Cache::open` で `PRAGMA busy_timeout=5000` を設定する。
- `scan()`:
  1. `walk_files` → `file_kind` → `fold_hardlinks` でパス列を作る。
  2. `threads = device::effective_parallelism(root, config.scan_threads)`。1なら従来の逐次ループ。
  3. それ以外は mpsc の仕事キューにパスを流し、N スレッドが各自 `Cache::open(cache.path())` して `scan_one` を実行、結果を `(path, Result<Option<ScannedEntry>, String>)` で返す。
  4. 全結果を集めてパス順にソートし、`ScanOutcome` に詰める(エイリアスも保持)。
- 既存の `FakeSource` のカウンタ断言は原子的カウンタでも同じ意味で動くよう修正する。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS(並列4でも逐次1でも同じ結果)

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/cache.rs src/scan.rs src/sample.rs src/pdq_scan.rs src/partial.rs
git commit -m "feat(scan): device-aware parallel scanning with deterministic merge"
```

---

### Task 10: PDQ パスのキャッシュ非破壊化とエラー収集

**Files:**
- Modify: `src/cache.rs`, `src/pdq_scan.rs`, `src/main.rs`
- Test: `src/cache.rs`, `src/pdq_scan.rs`

**Interfaces:**
- Consumes: なし
- Produces:
  - `cache.rs`: `pub struct PdqFileState { pub path: String, pub size: u64, pub mtime: i64, pub content_hash: Option<String>, pub duration: f64, pub algorithm: u32, pub version: u32, pub thumbnail_count: u32 }` と `get_pdq_file` / `upsert_pdq_file`
  - `pdq_scan.rs`: `pub struct PdqOutcome { pub entries: Vec<PdqEntry>, pub errors: Vec<(PathBuf, String)> }` と `pub fn scan_pdq_collect(root, config, cache, source) -> anyhow::Result<PdqOutcome>`
  - 既存 `scan_pdq` は `scan_pdq_collect(...)` の entries を返すラッパーとして残す

- [ ] **Step 1: 失敗するテストを書く**

`src/pdq_scan.rs` の tests に追加:

```rust
#[test]
fn pdq_scan_does_not_clobber_the_gray_row() {
    // Seed the files row as the gray scan would.
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("media");
    std::fs::create_dir(&media).unwrap();
    let file = media.join("a.mp4");
    std::fs::write(&file, b"video-a").unwrap();
    let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
    let key = file.to_string_lossy().to_string();
    let mut gray_row = /* CachedFile with width Some(320), fp_algorithm = GRAY_PHASH */;
    cache.upsert_file(&gray_row).unwrap();

    scan_pdq(&media, &Config::default(), &mut cache, &FakePdqSource::new()).unwrap();

    let after = cache.get_file(&key).unwrap().unwrap();
    assert_eq!(after.width, Some(320), "PDQ must not overwrite gray attributes");
    assert_eq!(after.fp_algorithm, crate::fingerprint::FINGERPRINT_ALGORITHM_GRAY_PHASH);
}

#[test]
fn one_bad_file_does_not_abort_the_pdq_pass() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("media");
    std::fs::create_dir(&media).unwrap();
    std::fs::write(media.join("bad.mp4"), b"bad").unwrap();
    std::fs::write(media.join("good.mp4"), b"good").unwrap();
    let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
    let mut source = FakePdqSource::new();
    source.fail_path = Some(media.join("bad.mp4"));

    let outcome = scan_pdq_collect(&media, &Config::default(), &mut cache, &source).unwrap();
    assert_eq!(outcome.entries.len(), 1);
    assert_eq!(outcome.errors.len(), 1);
}
```

`src/cache.rs` の tests に追加:

```rust
#[test]
fn pdq_state_roundtrips_and_is_deleted_with_the_file() {
    let (_dir, cache) = temp_cache();
    let state = PdqFileState { path: "a.mp4".into(), size: 10, mtime: 1, content_hash: Some("h".into()),
        duration: 2.0, algorithm: 2, version: 1, thumbnail_count: 3 };
    assert_eq!(cache.get_pdq_file("a.mp4").unwrap(), None);
    cache.upsert_pdq_file(&state).unwrap();
    assert_eq!(cache.get_pdq_file("a.mp4").unwrap(), Some(state));
    cache.delete_file("a.mp4").unwrap();
    assert_eq!(cache.get_pdq_file("a.mp4").unwrap(), None);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test pdq_scan:: cache::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `cache.rs`: `pdq_files` テーブルを SCHEMA に追加(`path` PRIMARY KEY)。`delete_file` と `clear` で一緒に消す。
- `pdq_scan.rs`:
  - 互換性判定と `decide` を `pdq_files` の行に対して行う(`PdqFileState` → 一時 `CachedFile` に写して既存 `decide` を再利用してよい)。
  - サンプル生成後は `upsert_pdq_file` のみ行い、`files` テーブルには書かない。
  - `metadata()`, `probe()`, `gray_frame_512()` のエラーは `errors` に積んで次へ。
  - `scan_pdq` は `scan_pdq_collect` を呼び `Ok(outcome.entries)` を返す。
  - `main.rs` の `pdq` コマンドは `scan_pdq_collect` を使い、errors を stderr に警告として出す。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/cache.rs src/pdq_scan.rs src/main.rs
git commit -m "fix(pdq): keep the gray cache row intact and collect per-file errors"
```

---

### Task 11: CLI 配線(操作 + レポート)

**Files:**
- Modify: `src/main.rs`
- Test: 手動(`samples/` と tempdir)

**Interfaces:**
- Consumes: `actions::{plan, execute, FileAction}`, `report::ReportData`, `Config`
- Produces:
  - `exact <folder> [--action <quarantine|trash|delete>] [--apply]`
  - `find <folder> [--report-json <path>] [--report-csv <path>]`

- [ ] **Step 1: 動作確認コマンド(実装前は失敗する)**

Run: `cargo run -- find samples --report-json %TEMP%\vd-report.json`
Expected: FAIL(unknown option)

- [ ] **Step 2: 実装する**

- 引数ループに `--action`(値を `FileAction` に変換、`move-to` は今回なし)、`--apply`(bool)、`--report-json`、`--report-csv` を追加。
- `exact` アーム: グループごとにキーパー=先頭、選択=残り全員、facts は `fs::metadata` から作り `plan` → `execute(root, &plan, !apply)`。dry-run 時は計画一覧と回収見込みバイト数を表示。
- `find`/`compare` アーム: 最後に `ReportData::capture(...)` を `--report-json`/`--report-csv` に書き出す。

- [ ] **Step 3: 動作を確認する**

Run:
```
cargo run -- find samples --report-json %TEMP%\vd-report.json --report-csv %TEMP%\vd-report.csv
cargo run -- exact samples --action delete
cargo run -- exact samples --action delete --apply
```
Expected: 1つ目は2ファイルが生成され JSON に `"version": 1`。2つ目は削除予定の一覧だけで samples は無傷。3つ目は実行されるので、**samples のコピーを tempdir に作ってから**試すこと。

- [ ] **Step 4: `cargo test` が緑なことを確認する**

- [ ] **Step 5: Commit**

```bash
git add src/main.rs
git commit -m "feat(cli): action and report flags for exact and find"
```

---

### Task 12: GUI 統合(指紋ドロップダウン + 設定行 + アクション + エクスポート + PDQ)

**Files:**
- Modify: `src/bin/gui/app.rs`, `src/bin/gui/settings_ui.rs`
- Test: `src/bin/gui/app.rs`, `src/bin/gui/settings_ui.rs`

**Interfaces:**
- Consumes: Task 3 の `FingerprintKind`、Task 6 の `actions`、Task 7 の `report`、Task 10 の `scan_pdq_collect`
- Produces:
  - `Profile::apply` は直交設定(参照フォルダ、スキャンフィルタ、`scan_threads`、`treat_hardlinks_as_one`)を保持する
  - `settings_ui` の行: "Visual fingerprint", "Rotated compare", "Minimum file size", "Maximum file size", "Excluded folders", "Maximum depth", "Include hidden folders", "Scan threads", "Treat hardlinks as one"
  - `GuiApp` に `cleanup_action: FileAction`、`action_preview: Option<ActionPlan>`、`export_path: String`

- [ ] **Step 1: 失敗するテストを書く**

`app.rs` の tests に追加:

```rust
#[test]
fn profile_switch_preserves_orthogonal_settings() {
    let mut config = Config {
        reference_folders: vec!["D:/masters".into()],
        excluded_dirs: vec!["exports".into()],
        min_file_size: Some(10),
        scan_threads: 1,
        treat_hardlinks_as_one: false,
        ..Config::default()
    };
    Profile::PHash.apply(&mut config);
    assert!(config.use_phashing);
    assert_eq!(config.excluded_dirs, vec!["exports".to_string()]);
    assert_eq!(config.min_file_size, Some(10));
    assert_eq!(config.scan_threads, 1);
    assert!(!config.treat_hardlinks_as_one);
    assert_eq!(config.reference_folders, vec![PathBuf::from("D:/masters")]);
}
```

`settings_ui.rs` の tests に追加:

```rust
#[test]
fn fingerprint_and_filter_rows_are_searchable() {
    let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
    for expected in ["Visual fingerprint", "Rotated compare", "Excluded folders", "Scan threads"] {
        assert!(labels.contains(&expected), "missing {expected}");
    }
    assert!(matches_search("Visual fingerprint", "finger"));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --features gui`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `Profile::apply`: `Config::default()` から作るのをやめ、直交フィールドを `std::mem::take` で退避 → 指紋・比較系だけ設定 → 退避を戻す。
- `settings_ui`: Scan セクションに上記の行を追加。指紋は `egui::ComboBox` で `FingerprintKind` を選び、変更時に `app.start_scan()` + `app.persist_settings()`。
- `app.rs`:
  - `export_path: String`(既定 `report.json`)と「Export JSON」「Export CSV」ボタン(結果があるときだけ有効)。`ReportData::capture` を使う。
  - ツールバーにクリーンアップのドロップダウン(`Move to .duplicates` / `Recycle bin` / `Delete permanently`)。「Preview plan」で `actions::plan` の結果を一覧ウィンドウに表示し、「Execute」で `actions::execute`(`Delete` は確認チェック必須)。実行後は `start_scan()`。
  - 既存の「Move selected」は `MoveToQuarantine` の計画→実行に載せ替え、確認ダイアログ・Undo・監査ログの表示は維持する。
  - PDQ: `start_scan` のワーカーで `config.fingerprint == FingerprintKind::PDQ` のとき `scan_pdq_collect` を実行し、`compare_pdq_entries` の結果を groups に差し替える(通常 groups は捨てる)。errors は status に件数を出す。
- `ScanOutcome.aliases` を結果表の行ツールチップに「N hardlink alias(es)」として表示する。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test --features gui` と `cargo build --features gui --bin videoduplicate-gui`
Expected: PASS と Finished

- [ ] **Step 5: 手動確認**

`target\debug\videoduplicate-gui.exe samples` を起動し、設定で指紋を切り替え、PDQ を選んだときに結果が出ることを確認(スクリーンショットのピクセル解析で確認)。

- [ ] **Step 6: Commit**

```bash
git add src/bin/gui
git commit -m "feat(gui): fingerprint selector, cleanup actions and report export"
```

---

### Task 13: ドキュメント更新

**Files:**
- Modify: `docs/IMPLEMENTATION-LIST.md`(進捗欄)
- Modify: `docs/superpowers/specs/2026-12-17-priority-batch-fingerprint-selection-design.md`(状態を「実装済み」に)

**Interfaces:**
- Consumes: 全タスクの完了
- Produces: なし

- [ ] **Step 1: 進捗を追記する**

`IMPLEMENTATION-LIST.md` の「完了」に M1-5, M1-8, M2-4, M2-10(CLI公開), M2-12, M3-14(並列/進捗の一部), M3-18(ゴミ箱/削除), M4-4(スキャンフィルタ), 指紋選択を追記し、「未完了」から該当行を除く。

- [ ] **Step 2: 最終確認**

Run: `cargo test && cargo test --features gui && cargo build --features gui --bin videoduplicate-gui`
Expected: すべて PASS / Finished

- [ ] **Step 3: Commit**

```bash
git add docs/IMPLEMENTATION-LIST.md docs/superpowers/specs/2026-12-17-priority-batch-fingerprint-selection-design.md
git commit -m "docs: record the priority batch as implemented"
```

---

## Self-Review

**1. Spec coverage:** 回転=T8、スキャンフィルタ=T2、inode折りたたみ=T2、trash/delete+dry-run=T6/T11/T12、並列=T9、JSON/CSV=T7/T11/T12、cache CLI=T4、cross-volume=T5、指紋選択=T1/T3/T12、PDQ合流=T10/T12。設計の全項目にタスクがある。

**2. Step scan:** 各テストは名前と断言を持ち、各実装ステップはシグネチャか具体的な挙動を固定している。TBD はない。

**3. Type consistency:** `FingerprintHash` 系の名前は T1/T3 で `ahash`/`dhash`/`whash`/`hash_for`/`derived_hashes`、T6 は `FileAction`/`PlannedAction`/`ActionPlan`/`ActionReport`、T7 は `ReportData`、T10 は `PdqFileState`/`PdqOutcome`/`scan_pdq_collect` で統一されている。

**4. Review Focus:** 破損ファイル=T10、SSIM方位=T8、inode=T2、move失敗=T5/T6、dry-run/旧データ=T4/T6/T3 の設定テストで固定。

**5. Proportion:** 各タスクは数ステップで、実装本体は書かずシグネチャとテストの断言に留めている。
