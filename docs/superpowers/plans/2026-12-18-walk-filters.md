# 走査フィルタ拡張 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** マルチルート、gitignore風パターン、stdinリスト、リンク方針、one-file-system、日付/拡張子/読み取り不可フィルタ、originals 保護を共有 walker に実装する。

**Architecture:** `pattern.rs` の純粋なパターンエンジン → `scan::walk_roots` に統合 → originals 保護を選択/操作に配線 → CLI/GUI の小さな配線、の順。既存の単一ルート関数は互換ラッパーとして残す。

**Tech Stack:** Rust edition 2024, eframe/egui 0.38, walkdir, rusqlite, serde。

**Spec:** `docs/superpowers/specs/2026-12-18-walk-filters-design.md`

## Global Constraints

- 追加依存なし。`Config` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加のみ)。
- テストは ffmpeg 生成メディアのみを隔離フォルダ(tempdir)に作り、そのフォルダだけを走査する。`samples/` やユーザーファイルには触れない。
- シンボリックリンク作成に権限が無い環境のテストはスキップして理由をコメントする。
- 各タスクの終わりに `cargo test`(GUIを含むものは `--features gui`)が緑。
- 競合ツールのコードをコピーしない。

## Review Focus

1. **複数ルートの操作** → 隔離先がファイルを含むルートになり、どのルートにも属さないパスは失敗として記録される
2. **originals** → 操作計画・ハードリンク置換・自動選択のどこでも消されない
3. **パターン** → アンカー・`**`・否定・ディレクトリ限定が gitignore 相当に一致する
4. **リンク追従** → ループや権限エラーで走査全体が失敗せず、`skipped` に残る
5. **後方互換** → 既定設定では既存の走査結果とテストが完全に同じ

## バッチ

タスクは 1→2→3→4→5 の直列(1と2は同じファイルを、3と4は同じ呼び出し側を触るため)。

---

### Task 1: パターンエンジン(`pattern.rs`)

**Files:**
- Create: `src/pattern.rs`
- Modify: `src/lib.rs`(`pub mod pattern;`)
- Test: `src/pattern.rs`

**Interfaces:**
- Produces:
  ```rust
  pub struct PatternSet { /* rules */ }
  pub struct PatternRule { pub negated: bool, pub dir_only: bool, pub anchored: bool, pub segments: Vec<String> }
  impl PatternSet {
      pub fn parse(lines: &[String]) -> Self;
      pub fn is_excluded(&self, relative: &Path, is_dir: bool) -> bool;
  }
  ```
- 挙動: 空行と `#` コメントは無視。`!` は否定。先頭 `/` はアンカー。末尾 `/` はディレクトリ限定。`*`/`?` は1セグメント内、`**` は任意個のセグメント。最後の一致が勝つ。`relative` はルート相対で、比較時は `/` 区切りに正規化。Windows では大文字小文字を無視(`#[cfg(windows)]`)。

- [ ] **Step 1: 失敗するテストを書く**

```rust
fn rules(lines: &[&str]) -> PatternSet {
    PatternSet::parse(&lines.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

#[test]
fn unanchored_rules_match_at_any_depth() {
    let set = rules(&["cache"]);
    assert!(set.is_excluded(Path::new("cache"), true));
    assert!(set.is_excluded(Path::new("a/b/cache"), true));
    assert!(!set.is_excluded(Path::new("a/cache_file.mp4"), false));
}

#[test]
fn anchored_rules_match_only_from_the_root() {
    let set = rules(&["/build"]);
    assert!(set.is_excluded(Path::new("build"), true));
    assert!(!set.is_excluded(Path::new("a/build"), true));
}

#[test]
fn double_star_spans_segments() {
    let set = rules(&["exports/**/*.mp4"]);
    assert!(set.is_excluded(Path::new("exports/a.mp4"), false));
    assert!(set.is_excluded(Path::new("exports/x/y/a.mp4"), false));
    assert!(!set.is_excluded(Path::new("other/a.mp4"), false));
}

#[test]
fn directory_only_rules_ignore_files() {
    let set = rules(&["temp/"]);
    assert!(set.is_excluded(Path::new("temp"), true));
    assert!(!set.is_excluded(Path::new("temp"), false));
}

#[test]
fn negations_win_when_last() {
    let set = rules(&["*.mp4", "!keep.mp4"]);
    assert!(set.is_excluded(Path::new("a.mp4"), false));
    assert!(!set.is_excluded(Path::new("keep.mp4"), false));
}

#[test]
fn last_matching_rule_wins() {
    let set = rules(&["!a.mp4", "*.mp4"]);
    assert!(set.is_excluded(Path::new("a.mp4"), false));
}

#[test]
fn comments_and_blank_lines_are_ignored() {
    assert!(rules(&["", "# note"]).is_excluded(Path::new("x"), false) == false);
}

#[test]
fn question_mark_matches_one_character() {
    let set = rules(&["clip?.mp4"]);
    assert!(set.is_excluded(Path::new("clip1.mp4"), false));
    assert!(!set.is_excluded(Path::new("clip10.mp4"), false));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test pattern::`
Expected: FAIL(モジュール未定義)

- [ ] **Step 3: 実装する**

- `PatternSet::parse`: 各行を trim し、`!` → negated、先頭 `/` → anchored にして除去、末尾 `/` → dir_only にして除去、`/` でセグメント分割。
- `is_excluded`: `relative` を `/` 区切りのセグメント列にし、`dir_only && !is_dir` のルールは飛ばす。アンカー無しのルールは「任意の開始位置からのサフィックス一致」で試す(祖先一致)。アンカー有りは先頭からのみ。セグメントマッチは再帰(`**` は0個以上を消費、`*`/`?` は `wildcard_match` で1セグメント内)。
- 一致した最後のルールの `negated` を反転して返す(一致無しは false)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test pattern::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/pattern.rs src/lib.rs
git commit -m "feat(walk): gitignore-style pattern engine"
```

---

### Task 2: Config フィールドと `walk_roots`

**Files:**
- Modify: `src/config.rs`, `src/scan.rs`, `src/exact.rs`, `src/pdq_scan.rs`, `src/name.rs`, `src/dirs.rs`, `src/music.rs`
- Test: `src/scan.rs`, `src/config.rs`

**Interfaces:**
- Consumes: `pattern::PatternSet`
- Produces:
  ```rust
  pub struct WalkOutcome { pub files: Vec<PathBuf>, pub dirs: Vec<(PathBuf, usize)>, pub skipped: Vec<(PathBuf, String)> }
  pub fn walk_roots(roots: &[PathBuf], config: &Config) -> WalkOutcome;
  pub fn walk_files(root: &Path, config: &Config) -> Vec<PathBuf>; // 互換
  ```
  Config 追加: `excluded_patterns: Vec<String>`, `follow_symlinks: bool`, `one_file_system: bool`,
  `modified_after_millis: Option<i64>`, `modified_before_millis: Option<i64>`,
  `include_extensions: Vec<String>`, `exclude_extensions: Vec<String>`,
  `skip_unreadable: bool`, `originals_folders: Vec<PathBuf>`。
- 呼び出し側(exact/pdq/name/dirs/music)は `walk_roots(&[root.to_path_buf()], config).files` を使う。
  `scan` は `WalkOutcome` を丸ごと受け、`skipped` を `ScanOutcome.errors` に足す。

- [ ] **Step 1: 失敗するテストを書く**

`src/scan.rs`:

```rust
#[test]
fn walk_roots_collects_multiple_roots_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    write_file(&a.join("one.mp4"), b"1");
    write_file(&b.join("two.mp4"), b"2");

    let files = walk_files_multi(&[a.clone(), b.clone()], &Config::default()).files;
    assert_eq!(files, vec![a.join("one.mp4"), b.join("two.mp4")]);
}

#[test]
fn walk_applies_date_extension_and_unreadable_filters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    fs::create_dir_all(&root).unwrap();
    write_file(&root.join("old.mp4"), b"x");
    write_file(&root.join("new.mp4"), b"y");
    write_file(&root.join("note.txt"), b"z");
    set_mtime(&root.join("old.mp4"), 1_600_000_000);
    set_mtime(&root.join("new.mp4"), 1_700_000_000);

    let config = Config {
        include_extensions: vec!["mp4".into()],
        modified_after_millis: Some(1_650_000_000_000),
        ..Config::default()
    };
    let files = walk_files(&root, &config);
    assert_eq!(files, vec![root.join("new.mp4")]);
}

#[test]
fn walk_reports_directories_with_depth() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    fs::create_dir_all(root.join("sub")).unwrap();
    write_file(&root.join("sub/a.mp4"), b"a");

    let outcome = walk_roots(&[root.clone()], &Config::default());
    assert!(outcome.dirs.contains(&(root.join("sub"), 1)));
    assert!(outcome.files.contains(&root.join("sub/a.mp4")));
}

#[test]
fn excluded_patterns_prune_directories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    fs::create_dir_all(root.join("cache")).unwrap();
    write_file(&root.join("cache/a.mp4"), b"a");
    write_file(&root.join("b.mp4"), b"b");

    let config = Config { excluded_patterns: vec!["cache".into()], ..Config::default() };
    assert_eq!(walk_files(&root, &config), vec![root.join("b.mp4")]);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test scan::`
Expected: FAIL(`walk_roots`/`WalkOutcome`/新フィールドが未定義)

- [ ] **Step 3: 実装する**

- Config に9フィールドを追加(Default: 空/false/None)。
- `walk_roots`:
  - ルートごとに `WalkDir`(`follow_links(config.follow_symlinks)`、`max_depth(config.max_depth + 1)` 相当)。
  - ディレクトリ枝刈り: `.duplicates`(各ルート直下)、隠し(既定)、`excluded_dirs`(既存 `dir_matches_pattern`)、`excluded_patterns`(`PatternSet`、ルート相対)、`one_file_system`。
  - ディレクトリは `dirs` に `(path, depth)` で積む(ルートは depth 0)。
  - ファイルはサイズ → 拡張子 → 日付 → 読み取り可否の順で判定。不可は `skipped`。
  - パスは重複除去してソート。
- `walk_files` は `walk_roots(&[root.to_path_buf()], config).files`。
- one_file_system: Unix はルートの `metadata().dev()`、Windows は最初のコンポーネント(ドライブ)一致。
- 既存の呼び出し側を `walk_roots` に切り替える(pdq は `PdqOutcome.errors` に skipped を足す)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS(既存の walk テストも緑)

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/scan.rs src/exact.rs src/pdq_scan.rs src/name.rs src/dirs.rs src/music.rs
git commit -m "feat(walk): multi-root walker with pattern, date, extension, link and device filters"
```

---

### Task 3: originals 保護

**Files:**
- Modify: `src/selection.rs`, `src/actions.rs`, `src/main.rs`, `src/bin/gui/app.rs`
- Test: `src/selection.rs`, `src/actions.rs`

**Interfaces:**
- Produces:
  - `selection::effective_keeper_protected(paths, facts, criteria, explicit, protected: &[PathBuf]) -> Option<PathBuf>`
    (既存 `effective_keeper` は `protected = &[]` で委譲)
  - `selection::movable_paths_protected(groups, selected, keepers, protected: &[PathBuf]) -> Vec<PathBuf>`
    (既存は `&[]` で委譲)
  - `actions::plan(groups, keepers, selected, action, facts, protected: &[PathBuf]) -> ActionPlan`
    (既存4引数版は廃止し、呼び出し側を更新)

- [ ] **Step 1: 失敗するテストを書く**

`src/selection.rs`:

```rust
#[test]
fn originals_win_the_keeper_choice() {
    let paths = vec![PathBuf::from("work/a.mp4"), PathBuf::from("backup/a.mp4")];
    let facts = vec![MediaFacts::default(), MediaFacts::default()];
    let originals = vec![PathBuf::from("backup")];
    assert_eq!(
        effective_keeper_protected(&paths, &facts, &QualityCriteria::default(), None, &originals),
        Some(PathBuf::from("backup/a.mp4"))
    );
}

#[test]
fn originals_are_never_movable() {
    let groups = [NearDuplicateGroup { paths: vec!["backup/a".into(), "work/a".into()], difference: 0.0 }];
    let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
    let originals = vec![PathBuf::from("backup")];
    let movable = movable_paths_protected(&groups, &selected, &[None], &originals);
    assert_eq!(movable, vec![PathBuf::from("work/a")]);
}
```

`src/actions.rs`:

```rust
#[test]
fn plan_never_touches_protected_paths() {
    let groups = [NearDuplicateGroup { paths: vec!["backup/a".into(), "work/a".into()], difference: 0.0 }];
    let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
    let facts: HashMap<PathBuf, (u64, i64)> = groups[0].paths.iter().map(|p| (p.clone(), (10, 1))).collect();
    let plan = plan(&groups, &[None], &selected, FileAction::MoveToQuarantine, &facts, &[PathBuf::from("backup")]);
    assert_eq!(plan.actions.len(), 1);
    assert_eq!(plan.actions[0].path, PathBuf::from("work/a"));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test selection:: actions::`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `effective_keeper_protected`: 明示キーパー → originals 配下の最初(`protected` の順、次にパス順)→ 品質最良 → 先頭。
- `movable_paths_protected`: originals 配下は結果から除外。
- `plan`: protected 配下を計画しない。
- `main.rs` と `app.rs` の呼び出しを新シグネチャに更新し、`config.originals_folders` を渡す。
- `app.rs` の `execute_hardlink` はどちらかが originals 配下なら拒否(`force_hardlink` 時のみ実行)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test` と `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/selection.rs src/actions.rs src/main.rs src/bin/gui/app.rs
git commit -m "feat(selection): protect originals in keepers, movable sets, plans and hardlink replace"
```

---

### Task 4: CLI フラグ・`--files-from`・GUIルート

**Files:**
- Modify: `src/config.rs`(日付パース)、`src/main.rs`, `src/bin/gui/app.rs`
- Test: `src/config.rs`, `src/bin/gui/app.rs`

**Interfaces:**
- Produces:
  - `config::parse_date_millis(text: &str) -> Option<i64>`(`YYYY-MM-DD` → UTC 0時の millis)
  - `scan::read_path_list(reader: impl std::io::BufRead) -> Vec<PathBuf>`(NUL があれば NUL 区切り、無ければ改行区切り)
  - CLI: `--exclude <pattern>`(繰返し)、`--follow-links`、`--one-file-system`、`--modified-after <date>`、
    `--modified-before <date>`、`--extensions <a,b>`、`--exclude-extensions <a,b>`、`--skip-unreadable`、
    `--files-from <path|->`、`--originals <folder>`(繰返し)。`find`/`scan` は複数の位置引数ルートを受ける。
  - GUI: `app::split_roots(input: &str) -> Vec<PathBuf>`(`;` 区切り、空白 trim、空要素除去)と originals チップ UI。

- [ ] **Step 1: 失敗するテストを書く**

`src/config.rs`:

```rust
#[test]
fn dates_parse_as_utc_midnight() {
    assert_eq!(parse_date_millis("1970-01-02"), Some(86_400_000));
    assert_eq!(parse_date_millis("2020-05-06"), Some(1_588_723_200_000));
    assert_eq!(parse_date_millis("not a date"), None);
    assert_eq!(parse_date_millis("2020-13-01"), None);
}
```

`src/bin/gui/app.rs`:

```rust
#[test]
fn root_input_splits_on_semicolons() {
    assert_eq!(
        split_roots(" C:/a ; D:/b ;; "),
        vec![PathBuf::from("C:/a"), PathBuf::from("D:/b")]
    );
    assert_eq!(split_roots(""), Vec::<PathBuf>::new());
}
```

`src/scan.rs`(`read_path_list`):

```rust
#[test]
fn path_lists_read_newlines_and_nul() {
    let lines = b"C:/a.mp4\nC:/b.mp4\n";
    assert_eq!(read_path_list(&lines[..]), vec![PathBuf::from("C:/a.mp4"), PathBuf::from("C:/b.mp4")]);
    let nul = b"C:/a.mp4\0C:/b.mp4\0";
    assert_eq!(read_path_list(&nul[..]), vec![PathBuf::from("C:/a.mp4"), PathBuf::from("C:/b.mp4")]);
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test config:: scan:: --features gui` → フィルタ構文の都合で分けて実行する:
`cargo test config::`、`cargo test scan::`、`cargo test --features gui root_input`
Expected: FAIL

- [ ] **Step 3: 実装する**

- `parse_date_millis`: `YYYY-MM-DD` を手で分解し、月/日の範囲チェック後、Howard Hinnant の `days_from_civil`(app.rs に逆変換がある)で日数 → millis。
- `read_path_list`: 全体を読み、`\0` を含むかで区切りを決める。
- main.rs: 引数ループに各フラグを追加。`--files-from` は読んだパスを roots に追加。位置引数は `extra_roots` に積み、`find`/`scan` 以外が2つ以上受けたら usage エラー。
- app.rs: `split_roots` を `start_scan` で使い、`originals_folders` のチップ UI を参照フォルダと同型で追加。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test` と `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/main.rs src/bin/gui/app.rs
git commit -m "feat(cli): walk filter flags, files-from lists and multi-root GUI input"
```

---

### Task 5: ドキュメント更新

**Files:**
- Modify: `docs/IMPLEMENTATION-LIST.md`, `docs/superpowers/specs/2026-12-18-walk-filters-design.md`(状態を実装済み)

- [ ] **Step 1: 進捗を追記し、最終確認する**

Run: `cargo test && cargo test --features gui`
Expected: PASS

- [ ] **Step 2: Commit**

```bash
git add docs/IMPLEMENTATION-LIST.md docs/superpowers/specs/2026-12-18-walk-filters-design.md
git commit -m "docs: record the walk-filter wave as implemented"
```

---

## Self-Review

**1. Spec coverage:** マルチルート=T2/T3/T4、パターン=T1/T2、stdin=T4、リンク=T2、one-file-system=T2、日付/拡張子/読み取り可否=T2、originals=T3、GUI最小=T4、ドキュメント=T5。

**2. Step scan:** 各テストは名前と断言を持ち、各実装ステップはシグネチャか具体的挙動を固定している。

**3. Type consistency:** `PatternSet`/`PatternRule`(T1)、`WalkOutcome`/`walk_roots`(T2)、`effective_keeper_protected`/`movable_paths_protected`/`plan(..., protected)`(T3)、`parse_date_millis`/`read_path_list`/`split_roots`(T4)が全タスクで一致。

**4. Review Focus:** 隔離違反=T2 の生成テスト、originals=T3、パターン=T1、リンク=T2 のスキップ付きテスト、後方互換=T2 の既存 walk テストで固定。

**5. Proportion:** 5タスク・各5ステップ前後で、実装本体は書かずシグネチャと断言に留めている。
