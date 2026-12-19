# データモデル拡張 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** identity 付きキャッシュ、tombstone、DB全体照合(a)、DBビューア/ignore CLI、フォルダ状態の継承、xattr チェックサムを実装する。

**Architecture:** `cache.rs` のスキーマ拡張と `scan.rs` の同一性ルックアップ → CLI/照合 → フォルダ状態 → xattr の順。すべて既存モジュールの拡張で、新規モジュールは `checksum.rs` だけ。

**Tech Stack:** Rust edition 2024, rusqlite (bundled), same-file, serde, ffmpeg CLI。

**Spec:** `docs/superpowers/specs/2026-12-18-data-model-design.md`

## Global Constraints

- 追加依存なし(`same-file` は既存)。
- `Config` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加のみ)。
- テストは ffmpeg 生成メディアのみを隔離フォルダに作り、そのフォルダだけを走査する。`samples/` やユーザーファイルには触れない。
- xattr の FFI は `#[cfg(unix)]`、値のエンコード/デコードは全OSでテストする。
- 各タスクの終わりに `cargo test`(GUIを含むものは `--features gui`)が緑。
- 競合ツールのコードをコピーしない。

## Review Focus

1. **自己重複** → `--against-db` で同じファイルが new と db の両方に現れて自分自身とグループ化されない
2. **キャッシュ喪失** → identity relink が既存行を失わせたり、並列ワーカーで UNIQUE 競合を起こしてスキャンを失敗させない
3. **誤 tombstone** → 権限/ネットワークエラーは missing にせず、再出現・再スキャンで解除される
4. **参照フォルダ** → GUI で実行時に追加した参照フォルダが、比較・操作保護の両方に即座に効く
5. **xattr** → Windows では常に None で挙動が変わらず、壊れた値は None になる(パニックしない)

## バッチ

タスクは 1→2→3→4→5→6 の直列(`cache.rs`/`scan.rs`/`main.rs` を共有するため並列化しない)。

---

### Task 1: identity 列とルックアップ/relink

**Files:**
- Modify: `src/cache.rs`, `src/scan.rs`
- Test: `src/cache.rs`, `src/scan.rs`

**Interfaces:**
- Produces:
  - `CachedFile.identity: Option<String>`
  - `Cache::get_file_by_identity(&self, identity: &str) -> rusqlite::Result<Option<CachedFile>>`
  - `Cache::set_identity(&self, path: &str, identity: &str) -> rusqlite::Result<()>`
  - `scan::file_identity(path: &Path) -> Option<String>`
- `files` に `identity TEXT` を `has_column` マイグレーションで追加し、`files_by_identity` インデックスを作る。

- [ ] **Step 1: 失敗するテストを書く**

`src/cache.rs`:

```rust
#[test]
fn identity_roundtrips_and_is_queryable() {
    let (_dir, cache) = temp_cache();
    let entry = CachedFile { identity: Some("1:42".into()), ..file("a.mp4", 10, 1, None) };
    cache.upsert_file(&entry).unwrap();
    assert_eq!(cache.get_file_by_identity("1:42").unwrap(), Some(entry));
    assert_eq!(cache.get_file_by_identity("9:9").unwrap(), None);
    cache.set_identity("a.mp4", "2:7").unwrap();
    assert_eq!(cache.get_file("a.mp4").unwrap().unwrap().identity.as_deref(), Some("2:7"));
}
```

`src/scan.rs`:

```rust
#[test]
fn renamed_file_reuses_its_cache_through_identity() {
    let (dir, mut cache) = temp_cache();
    let media = dir.path().join("media");
    fs::create_dir(&media).unwrap();
    let file = media.join("a.mp4");
    write_file(&file, b"video-a");

    let source = FakeSource::new(128);
    scan(&media, &Config::default(), &mut cache, &source).unwrap();
    let frames = source.frame_calls.get();

    let moved = media.join("renamed.mp4");
    fs::rename(&file, &moved).unwrap();
    let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();

    assert_eq!(outcome.entries.len(), 1);
    assert_eq!(outcome.entries[0].path, moved);
    assert_eq!(source.frame_calls.get(), frames, "identity must reuse the cached analysis");
}

#[test]
fn file_identity_is_stable_for_one_file_and_differs_for_another() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp4");
    let b = dir.path().join("b.mp4");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    assert_eq!(file_identity(&a), file_identity(&a));
    assert_ne!(file_identity(&a), file_identity(&b));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test cache::identity scan::renamed scan::file_identity`
Expected: FAIL(フィールド・関数が未定義)

- [ ] **Step 3: 実装する**

- `file_identity`:
  - `#[cfg(unix)]`: `std::os::unix::fs::MetadataExt` の `dev()` と `ino()` から `format!("{dev}:{ino}")`。
  - `#[cfg(windows)]`: `File::open(path)` から `AsRawHandle` を取り、`kernel32` の `GetFileInformationByHandle` を自前宣言(`device.rs` の extern と同じ流儀)して `volume_serial_number` と `file_index_high/low` から `format!("{volume}:{index}")`。
  - 失敗は `None`。
- `scan_one` のルックアップ順: パス → (無ければ) identity → identity 一致行のパスが存在しなければ `relink` → それでも無ければ既存の content hash relink。`relink` の UNIQUE 制約エラーは無視する。
- `upsert_file` は identity を含めて書き、キャッシュ命中時も `set_identity` で既存行に identity を埋める。
- 既存の `CachedFile` リテラルすべてに `identity: None` を追加する。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/cache.rs src/scan.rs
git commit -m "feat(cache): identity-keyed lookup and rename-aware relink"
```

---

### Task 2: tombstone・DBビューア・ignore CLI

**Files:**
- Modify: `src/cache.rs`, `src/main.rs`
- Test: `src/cache.rs`

**Interfaces:**
- Produces:
  - `CachedFile.missing: bool`
  - `pub struct MissingReport { pub marked: usize, pub restored: usize, pub unreachable: usize }`
  - `Cache::mark_missing(&self) -> rusqlite::Result<MissingReport>`
  - `Cache::clear_missing(&self) -> rusqlite::Result<usize>`
  - `Cache::list_files(&self, limit: Option<usize>) -> rusqlite::Result<Vec<CachedFile>>`
  - `Cache::search_files(&self, needle: &str) -> rusqlite::Result<Vec<CachedFile>>`
  - CLI: `cache tombstone [--clear]`, `cache list [--json] [--limit N]`, `cache search <text>`,
    `cache ignored list`, `cache ignored clear`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn tombstone_marks_only_missing_paths_and_upsert_restores() {
    let (dir, cache) = temp_cache();
    let present = dir.path().join("present.mp4");
    let gone = dir.path().join("gone.mp4");
    std::fs::write(&present, b"x").unwrap();
    let present_key = present.to_string_lossy().to_string();
    let gone_key = gone.to_string_lossy().to_string();
    cache.upsert_file(&file(&present_key, 1, 1, None)).unwrap();
    cache.upsert_file(&file(&gone_key, 1, 1, None)).unwrap();

    let report = cache.mark_missing().unwrap();
    assert_eq!(report.marked, 1);
    assert_eq!(report.restored, 1);
    assert!(cache.get_file(&gone_key).unwrap().unwrap().missing);
    assert!(!cache.get_file(&present_key).unwrap().unwrap().missing);

    // A scanned path is present: upsert clears the tombstone.
    cache.upsert_file(&file(&gone_key, 1, 1, None)).unwrap();
    assert!(!cache.get_file(&gone_key).unwrap().unwrap().missing);
}

#[test]
fn clear_missing_restores_every_tombstone() {
    let (_dir, cache) = temp_cache();
    cache.upsert_file(&file("gone.mp4", 1, 1, None)).unwrap();
    cache.mark_missing().unwrap();
    assert_eq!(cache.clear_missing().unwrap(), 1);
    assert!(!cache.get_file("gone.mp4").unwrap().unwrap().missing);
}

#[test]
fn list_and_search_expose_rows() {
    let (_dir, cache) = temp_cache();
    cache.upsert_file(&file("C:/v/clip.mp4", 10, 1, None)).unwrap();
    cache.upsert_file(&file("C:/v/other.mp4", 20, 2, None)).unwrap();
    assert_eq!(cache.list_files(Some(1)).unwrap().len(), 1);
    let found = cache.search_files("clip").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, "C:/v/clip.mp4");
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test cache::tombstone cache::clear_missing cache::list_and_search`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `files` に `missing INTEGER NOT NULL DEFAULT 0` を `has_column` で追加し、`CachedFile.missing: bool` を全リテラルに足す。
- `mark_missing`: 各行のパスに `fs::metadata` を試す。`NotFound` なら 1、成功なら 0、それ以外のエラーは変更せず `unreachable` を増やす。
- `upsert_file` は missing=0 を書く。`set_missing(path, bool)` は内部用。
- `list_files` / `search_files` は `ORDER BY path`。
- `main.rs`: `cache` アームにサブコマンド分岐を足す。`list --json` は `serde_json::json!` で `{path,size,mtime,kind,missing}` の配列を出す(`CachedFile` に Serialize を付けない)。
- `cache ignored list|clear` は既存 `ignored_pairs` / `clear_ignored_pairs` を呼ぶ。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/cache.rs src/main.rs
git commit -m "feat(cache): tombstones, listing, search and ignore-list CLI"
```

---

### Task 3: `entries_from_cache` と `--against-db`

**Files:**
- Modify: `src/scan.rs`, `src/main.rs`
- Test: `src/scan.rs`

**Interfaces:**
- Produces:
  - `pub struct DbEntries { pub entries: Vec<ScannedEntry>, pub skipped_incompatible: usize }`
  - `pub fn entries_from_cache(cache: &Cache, config: &Config) -> rusqlite::Result<DbEntries>`
  - `pub fn against_db_groups(new_entries: &[ScannedEntry], config: &Config, cache: &Cache,
    pair_allowed: impl Fn(&Path, &Path) -> bool) -> rusqlite::Result<Vec<NearDuplicateGroup>>`
  - CLI `find <roots...> --against-db`

- [ ] **Step 1: 失敗するテストを書く**

`src/scan.rs`:

```rust
#[test]
fn against_db_groups_a_new_file_with_a_cached_twin() {
    let (dir, mut cache) = temp_cache();
    let media = dir.path().join("media");
    fs::create_dir(&media).unwrap();
    let old = media.join("old.mp4");
    write_file(&old, b"video-a");

    // Seed the cache as a previous scan of `old` would.
    let source = FakeSource::new(128);
    scan(&media, &Config::default(), &mut cache, &source).unwrap();

    // Same content at a new path, scanned into a fresh in-memory entry set.
    let new_dir = dir.path().join("incoming");
    fs::create_dir(&new_dir).unwrap();
    let new_file = new_dir.join("new.mp4");
    write_file(&new_file, b"video-a");
    let incoming = scan(&new_dir, &Config::default(), &mut cache, &source).unwrap();

    let groups = against_db_groups(&incoming.entries, &Config::default(), &cache, |_, _| true).unwrap();
    let members: Vec<PathBuf> = groups.iter().flat_map(|g| g.paths.clone()).collect();
    assert!(members.contains(&old));
    assert!(members.contains(&new_file));
}

#[test]
fn against_db_skips_incompatible_cached_rows() {
    let (_dir, cache) = temp_cache();
    cache.upsert_file(&CachedFile { fp_algorithm: 99, fp_version: 99, ..cached_file("a.mp4") }).unwrap();
    let db = entries_from_cache(&cache, &Config::default()).unwrap();
    assert!(db.entries.is_empty());
    assert_eq!(db.skipped_incompatible, 1);
}
```

(`cached_file(path)` はテスト用の最小 `CachedFile` ヘルパー。無ければ `file()` を使う。)

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test against_db entries_from_cache`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `entries_from_cache`: missing=0 の全行を読み、各サンプルを `cache.get_samples` から復元し、`is_compatible(FINGERPRINT_ALGORITHM_GRAY_PHASH, FINGERPRINT_VERSION, expected_positions)` と位置一致を満たさない行は `skipped_incompatible` に数えて捨てる。`ScannedEntry` を組み立てる(kind/duration/メディア属性は `CachedFile` から)。
- `against_db_groups`: DB エントリを取得し、`new_entries` のパス配下・同一 identity のものを除外する。`new_entries + db` を結合し、`compare_entries_with` に「少なくとも片方が新規」の条件を足したペアフィルタを渡す。新規パスを1つ以上含むグループだけを返す。
- `main.rs`: `--against-db` フラグ。`find` の compare 後に `against_db_groups` を呼び、DBメンバーには `[db]` を付けて表示する。ignore ペアとフォルダ状態のフィルタは Task 4 の後で全 `find` に効く(このタスクでは既存のペア条件をそのまま渡す)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/scan.rs src/main.rs
git commit -m "feat(match): database-wide matching of newly scanned files"
```

---

### Task 4: フォルダ状態の継承

**Files:**
- Modify: `src/config.rs`, `src/selection.rs`, `src/scan.rs`, `src/bin/gui/app.rs`, `src/main.rs`
- Test: `src/selection.rs`, `src/config.rs`, `src/scan.rs`

**Interfaces:**
- Produces:
  ```rust
  pub enum FolderState { Normal, Reference, Excluded }
  pub struct FolderStateEntry { pub path: PathBuf, pub state: FolderState }
  // Config
  pub folder_states: Vec<FolderStateEntry>,
  ```
  `selection::folder_state_of(path: &Path, states: &[FolderStateEntry], reference_folders: &[PathBuf]) -> FolderState`
  最長一致が勝ち、`reference_folders` は問い合わせ時に Reference として合成する。

- [ ] **Step 1: 失敗するテストを書く**

`src/selection.rs`:

```rust
#[test]
fn longest_folder_state_wins_and_normal_overrides() {
    let states = vec![
        FolderStateEntry { path: PathBuf::from("C:/library"), state: FolderState::Reference },
        FolderStateEntry { path: PathBuf::from("C:/library/drafts"), state: FolderState::Normal },
    ];
    assert_eq!(folder_state_of(Path::new("C:/library/a.mp4"), &states, &[]), FolderState::Reference);
    assert_eq!(folder_state_of(Path::new("C:/library/drafts/a.mp4"), &states, &[]), FolderState::Normal);
    assert_eq!(folder_state_of(Path::new("C:/elsewhere/a.mp4"), &states, &[]), FolderState::Normal);
}

#[test]
fn reference_folders_are_merged_at_query_time() {
    let runtime = vec![PathBuf::from("C:/masters")];
    assert_eq!(folder_state_of(Path::new("C:/masters/a.mp4"), &[], &runtime), FolderState::Reference);
}
```

`src/scan.rs`:

```rust
#[test]
fn excluded_folder_states_prune_the_walk() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    fs::create_dir_all(root.join("private")).unwrap();
    write_file(&root.join("private/a.mp4"), b"a");
    write_file(&root.join("b.mp4"), b"b");
    let config = Config {
        folder_states: vec![FolderStateEntry { path: root.join("private"), state: FolderState::Excluded }],
        ..Config::default()
    };
    assert_eq!(walk_files(&root, &config), vec![root.join("b.mp4")]);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test folder_state excluded_folder`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `FolderState`/`FolderStateEntry` に `serde(default)` を含む派生を付ける。`Config.folder_states` の既定は空。`FolderState` の既定は Normal。
- `folder_state_of`: `states` と `reference_folders`(Referenceとして)のうち、パスの祖先で最も長いものを選ぶ。
- `walk_roots`: ディレクトリを `Excluded` 状態なら枝刈り。
- `pair_allowed_by_reference`: `folder_state_of` を使い、両方 Reference のときだけ false。
- `without_reference_actions`(GUI): `folder_state_of == Reference` を保護。
- `main.rs`: `find` に ignore ペアと参照フォルダのフィルタを配線する(キャッシュの ignored_pairs を読み、`pair_allowed_by_reference` を適用)。
- GUI の参照チップは `reference_folders` のまま(問い合わせ時合成のため即時反映)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test` と `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/selection.rs src/scan.rs src/bin/gui/app.rs src/main.rs
git commit -m "feat(folders): inherited Reference/Excluded folder states"
```

---

### Task 5: xattr チェックサム(Unix)

**Files:**
- Create: `src/checksum.rs`
- Modify: `src/lib.rs`, `src/scan.rs`
- Test: `src/checksum.rs`, `src/scan.rs`

**Interfaces:**
- Produces:
  - `pub const XATTR_NAME: &str = "user.videoduplicate.checksum";`
  - `pub fn encode_checksum(size: u64, mtime: i64, hash: &str) -> Vec<u8>`
  - `pub fn decode_checksum(value: &[u8]) -> Option<(u64, i64, String)>`
  - `#[cfg(unix)] pub fn read_checksum(path: &Path) -> Option<(u64, i64, String)>`
  - `#[cfg(unix)] pub fn write_checksum(path: &Path, size: u64, mtime: i64, hash: &str) -> bool`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn checksum_values_roundtrip_and_reject_garbage() {
    let encoded = encode_checksum(1234, 5678, "abc123");
    assert_eq!(decode_checksum(&encoded), Some((1234, 5678, "abc123".to_string())));
    assert_eq!(decode_checksum(b"garbage"), None);
    assert_eq!(decode_checksum(b"1:2"), None);
    assert_eq!(decode_checksum(b"1:2:nothex!"), None);
}

#[cfg(unix)]
#[test]
fn unix_xattr_roundtrips_on_a_tempfile() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mp4");
    std::fs::write(&file, b"x").unwrap();
    assert_eq!(read_checksum(&file), None);
    assert!(write_checksum(&file, 1, 2, "deadbeef"));
    assert_eq!(read_checksum(&file), Some((1, 2, "deadbeef".to_string())));
}
```

`src/scan.rs` に「xattr のハッシュが size/mtime と一致すれば content_hash の再計算を省略する」ことをテストする(Unix限定、`#[cfg(unix)]`):

```rust
#[cfg(unix)]
#[test]
fn checksum_xattr_short_circuits_content_hashing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mp4");
    write_file(&file, b"video-a");
    let meta = fs::metadata(&file).unwrap();
    let hash = content_hash(&file).unwrap();
    crate::checksum::write_checksum(&file, meta.len(), mtime_millis(&meta), &hash);
    assert_eq!(content_hash_cached(&file).unwrap(), hash);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test checksum::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `enc:` 形式は `"{size}:{mtime}:{hash}"`(hash は16進のみ)。`decode` は3分割・数値パース・hash が `[0-9a-f]` のみ、を検証して None を返す。
- `#[cfg(unix)]`: `extern "C" { fn getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, size: usize) -> isize; fn setxattr(...) -> i32; }` を最小宣言し、`CString` のパスと名前で呼ぶ。失敗は None/false。
- `scan.rs`: `content_hash_cached(path)` を追加し、`read_checksum` が size/mtime と一致すればそのハッシュを返す。無ければ `content_hash` してから `write_checksum` する。`scan_one` と `sample_one` の content hash 呼び出しを置き換える。
- Windows では `content_hash_cached` は常に `content_hash` と同じ(挙動不変)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/checksum.rs src/lib.rs src/scan.rs
git commit -m "feat(cache): xattr checksum short-circuit on unix"
```

---

### Task 6: ドキュメント更新

**Files:**
- Modify: `docs/IMPLEMENTATION-LIST.md`, `docs/superpowers/specs/2026-12-18-data-model-design.md`(状態を実装済みに)

- [ ] **Step 1: 進捗を追記し、最終確認する**

Run: `cargo test && cargo test --features gui`
Expected: PASS

- [ ] **Step 2: Commit**

```bash
git add docs/IMPLEMENTATION-LIST.md docs/superpowers/specs/2026-12-18-data-model-design.md
git commit -m "docs: record the data-model wave as implemented"
```

---

## Self-Review

**1. Spec coverage:** identity=T1、tombstone/ビューア/ignore=T2、DB照合=T3、フォルダ状態=T4、xattr=T5、ドキュメント=T6。

**2. Step scan:** 各テストは名前と断言を持ち、各実装ステップはシグネチャか具体的挙動を固定している。

**3. Type consistency:** `file_identity`/`get_file_by_identity`/`set_identity`(T1)、`MissingReport`/`mark_missing`/`list_files`/`search_files`(T2)、`DbEntries`/`entries_from_cache`/`against_db_groups`(T3)、`FolderState`/`FolderStateEntry`/`folder_state_of`(T4)、`encode_checksum`/`decode_checksum`/`read_checksum`/`write_checksum`/`content_hash_cached`(T5)が全タスクで一致。

**4. Review Focus:** 自己重複=T3 の除外ロジック、キャッシュ喪失=T1 の rename テスト+relink、誤 tombstone=T2 の mark_missing、参照フォルダ=T4 の実行時合成、xattr=T5 の Windows 不変+不正値 None で固定。

**5. Proportion:** 6タスク・各5ステップで、実装本体は書かずシグネチャと断言に留めている。
