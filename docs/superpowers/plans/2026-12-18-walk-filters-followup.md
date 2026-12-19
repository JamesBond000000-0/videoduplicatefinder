# 走査フィルタ追補 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** リンク同一視オプション、ACL/所有者フィルタ、gitignore完全パリティを実装する。

**Architecture:** `Config` に4フィールドを足し、共有 walker と比較のペアフィルタに配線、GUI設定行を追加。gitignore は `pattern.rs` のパースと照合だけを直す。

**Tech Stack:** Rust edition 2024, eframe/egui 0.38, walkdir, cfg(unix) の MetadataExt。

**Spec:** `docs/superpowers/specs/2026-12-18-walk-filters-followup-design.md`

## Global Constraints

- 追加依存なし。`Config` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ。
- テストは ffmpeg 生成メディアのみを隔離フォルダに作り、そのフォルダだけを走査する。
- 権限関連のテストでリンク作成に権限が無い場合はスキップしてコメントする。
- 各タスクの終わりに `cargo test`(GUIを含むものは `--features gui`)が緑。

## Review Focus

1. **isolate_roots** → グループ化だけに効き、隔離やキーパーの意味は変えない
2. **include_symlinks** → 壊れたリンクで走査が失敗せず、既存の follow_symlinks と混ざらない
3. **権限フィルタ** → 既定ですべて無効(現行挙動不変)、Unix 限定部分は cfg で明示
4. **gitignore** → `doc/frotz` がルート直下のみ、`\!`/`\#` がリテラル、既存パターンの意味は不変
5. **設定UI** → 新フィールドがすべて検索可能な行を持つ

## バッチ

1→2→3 は config.rs / settings_ui.rs を共有するため直列。4 は最後。

---

### Task 1: リンクオプション(`include_symlinks`, `isolate_roots`)

**Files:**
- Modify: `src/config.rs`, `src/scan.rs`, `src/main.rs`, `src/bin/gui/app.rs`, `src/bin/gui/settings_ui.rs`
- Test: `src/config.rs`, `src/scan.rs`, `src/bin/gui/settings_ui.rs`

**Interfaces:**
- Produces:
  - `Config.include_symlinks: bool`(既定 false)、`Config.isolate_roots: bool`(既定 false)
  - `pub fn path_root_index(path: &Path, roots: &[PathBuf]) -> Option<usize>`(scan.rs。最長一致のルート番号)
  - `pub fn pair_allowed_by_root(a: &Path, b: &Path, roots: &[PathBuf]) -> bool`(isolate 無効なら常に true を呼び出し側が選ぶ)

- [ ] **Step 1: 失敗するテストを書く**

`src/scan.rs`:

```rust
#[test]
fn symlinked_files_are_included_only_when_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("media");
    fs::create_dir(&media).unwrap();
    let target = media.join("target.mp4");
    write_file(&target, b"data");
    let link = media.join("link.mp4");
    if std::os::windows::fs::symlink_file(&target, &link).is_err() {
        eprintln!("cannot create symlinks here - skipping");
        return;
    }

    let default_files = walk_files(&media, &Config::default());
    assert_eq!(default_files, vec![target.clone()]);

    let config = Config { include_symlinks: true, ..Config::default() };
    let with_links = walk_files(&media, &config);
    assert!(with_links.contains(&link));
}

#[test]
fn isolate_roots_keeps_pairs_within_one_root() {
    let roots = vec![PathBuf::from("C:/a"), PathBuf::from("C:/b")];
    assert!(!pair_allowed_by_root(Path::new("C:/a/x.mp4"), Path::new("C:/b/y.mp4"), &roots));
    assert!(pair_allowed_by_root(Path::new("C:/a/x.mp4"), Path::new("C:/a/y.mp4"), &roots));
    assert_eq!(path_root_index(Path::new("C:/a/sub/x.mp4"), &roots), Some(0));
    assert_eq!(path_root_index(Path::new("C:/c/x.mp4"), &roots), None);
}
```

`src/bin/gui/settings_ui.rs`:

```rust
#[test]
fn link_rows_are_searchable() {
    let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
    for expected in ["Include symlinked files", "Isolate roots"] {
        assert!(labels.contains(&expected), "missing {expected}");
    }
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test scan::symlinked scan::isolate_roots`、`cargo test --features gui link_rows`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `walk_roots`: エントリがシンボリックリンクのとき `include_symlinks` かつリンク先が通常ファイルなら含める(`metadata()` 失敗は `skipped`)。ディレクトリの追従は既存 `follow_symlinks` のまま。
- `main.rs`/`app.rs`: 比較のペアフィルタに `if config.isolate_roots { pair_allowed_by_root(a, b, &roots) } else { true }` を合成する。
- settings_ui: Filters セクションに2行。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test` と `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/scan.rs src/main.rs src/bin/gui/app.rs src/bin/gui/settings_ui.rs
git commit -m "feat(walk): symlink inclusion and root isolation options"
```

---

### Task 2: 権限フィルタ(`skip_readonly`, `allowed_uids`, `allowed_gids`)

**Files:**
- Modify: `src/config.rs`, `src/scan.rs`, `src/bin/gui/settings_ui.rs`
- Test: `src/scan.rs`, `src/config.rs`

**Interfaces:**
- Produces:
  - `Config.skip_readonly: bool`(既定 false)
  - `Config.allowed_uids: Vec<u32>` / `Config.allowed_gids: Vec<u32>`(既定 空 = すべて。`#[cfg(unix)]` で評価)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn readonly_files_are_skipped_when_configured() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("media");
    fs::create_dir(&media).unwrap();
    let writable = media.join("w.mp4");
    let readonly = media.join("r.mp4");
    write_file(&writable, b"w");
    write_file(&readonly, b"r");
    let mut permissions = fs::metadata(&readonly).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&readonly, permissions.clone()).unwrap();

    let files = walk_files(&media, &Config { skip_readonly: true, ..Config::default() });
    let _ = fs::set_permissions(&readonly, permissions);
    assert_eq!(files, vec![writable]);
}

#[cfg(unix)]
#[test]
fn uid_filter_keeps_only_allowed_owners() {
    // The current user's uid passes; an impossible one does not.
    let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(".").unwrap());
    let config = Config { allowed_uids: vec![uid], ..Config::default() };
    assert!(walk_files(Path::new("."), &config).len() > 0);
    let config = Config { allowed_uids: vec![u32::MAX - 1], ..Config::default() };
    assert!(walk_files(Path::new("."), &config).is_empty());
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test scan::readonly scan::uid_filter`
Expected: FAIL

- [ ] **Step 3: 実装する**

- walker のファイル判定の最後に `skip_readonly`(`metadata.permissions().readonly()`)。
- `#[cfg(unix)]` で `allowed_uids`/`allowed_gids` が空でなければ `MetadataExt::{uid, gid}` を判定(不一致は除外)。
- settings_ui の Filters セクションに3行(CSV 数値は `parse_csv_list` + `parse::<u32>`)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test` と `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/scan.rs src/bin/gui/settings_ui.rs
git commit -m "feat(walk): readonly and owner-based permission filters"
```

---

### Task 3: gitignore 完全パリティ

**Files:**
- Modify: `src/pattern.rs`
- Test: `src/pattern.rs`

**Interfaces:**
- 変更: `PatternSet::parse` のアンカー判定とエスケープ展開。`is_excluded` の意味は不変。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn interior_slash_anchors_the_pattern() {
    let set = rules(&["doc/frotz"]);
    assert!(set.is_excluded(Path::new("doc/frotz"), true));
    assert!(!set.is_excluded(Path::new("a/doc/frotz"), true));
}

#[test]
fn leading_bang_and_hash_can_be_escaped() {
    assert!(rules(&[r"\!important"]).is_excluded(Path::new("!important"), false));
    assert!(rules(&[r"\#temp"]).is_excluded(Path::new("#temp"), false));
    // An unescaped '#' is still a comment and '!' still negates.
    assert!(!rules(&["#comment"]).is_excluded(Path::new("#comment"), false));
}

#[test]
fn escaped_spaces_are_literal() {
    assert!(rules(&[r"name\ with space"]).is_excluded(Path::new("name with space"), false));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test pattern::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `parse`: 行頭 `\#`/`\!` はエスケープを外してリテラル扱い。エスケープを外した後の `/` の有無で `anchored = 先頭が '/' || セグメント数 > 1` を決める(先頭の `/` は従来どおり除去)。
- セグメント内の `\<x>` は `wildcard_match` の前にリテラル `x` として扱う(エスケープされた `*`/`?` はワイルドカードにしない)。
- Windows は非エスケープの `\` を `/` に正規化する。
- 既存テスト(`wildcard_patterns_match_full_paths_case_insensitively` は `#[cfg(windows)]`)が緑のまま。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test pattern::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/pattern.rs
git commit -m "feat(pattern): gitignore anchoring and backslash escapes"
```

---

### Task 4: ドキュメント更新

**Files:**
- Modify: `docs/IMPLEMENTATION-LIST.md`, `docs/superpowers/specs/2026-12-18-walk-filters-followup-design.md`(状態)

- [ ] **Step 1: 進捗を追記し、最終確認する**

Run: `cargo test && cargo test --features gui`
Expected: PASS

- [ ] **Step 2: Commit**

```bash
git add docs/IMPLEMENTATION-LIST.md docs/superpowers/specs/2026-12-18-walk-filters-followup-design.md
git commit -m "docs: record the walk-filter follow-up as implemented"
```

---

## Self-Review

**1. Spec coverage:** リンク=T1、権限=T2、gitignore=T3、ドキュメント=T4。すべて設計のゴールに対応。

**2. Step scan:** 各テストは名前と断言を持ち、各実装ステップは具体的な挙動を固定している。

**3. Type consistency:** `path_root_index`/`pair_allowed_by_root`(T1)、`skip_readonly`/`allowed_uids`/`allowed_gids`(T2)が後続で同じ名前。

**4. Review Focus:** isolate=T1、symlink=T1、権限=T2、gitignore=T3、設定行=T1/T2 のラベルテストで固定。

**5. Proportion:** 4タスク・各5ステップで、実装本体は書かず断言に留めている。
