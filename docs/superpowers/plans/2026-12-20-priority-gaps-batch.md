# 優先ギャップ第2波 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 競合調査で残った「優先度高め」の穴(CLI整形・隠しファイル・ペア制約・権限一致・進捗表示・コピー/リネーム・対話式prune・補完/単体コマンド・選択プリセット・増分スタンプ)を実装する。

**Architecture:** 既存の共有コア(main の引数解析と出力、scan の走査・比較・進捗、actions の操作計画、exact の完全重複、settings の GUI 永続化)に小さな関数とフィールドを足す。新しいモジュールや抽象化は作らない。GUI のプリセットだけは kittest で押せる純粋な行関数に分離する。

**Tech Stack:** Rust edition 2024, std のみ(追加依存なし), eframe/egui 0.38(既存), egui_kittest(dev-dependency, 既存)。

**Spec:** `docs/superpowers/specs/2026-12-20-file-ops-cli-design.md`(重複する項目), `docs/COMPETITIVE-ANALYSIS.md`(根拠)

## Global Constraints

- 追加依存なし。`Config` と `GuiSettings` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加のみ)。
- **テストに使う動画・画像は FFmpeg で生成した合成サンプルだけ**。隔離した一時フォルダに作り、そのフォルダだけを走査する。実在の動画・画像は `samples/` に隔離し、テストからは読まない(プライバシー)。この計画のほとんどのテストはテキストファイルと tempdir で足りる。
- 破壊的操作は dry-run 既定・サイズ+mtimeの再検証・グループごとに最低1本保護。
- 既存の既定テキスト出力と既存 CLI 挙動を変えない(新しい表示は opt-in)。
- Windows のパス比較は大小文字を無視する。
- 各タスクの終わりに `cargo test`(GUI を含むものは `cargo test --features gui`)が緑の状態でコミットする。

## Review Focus

1. **出力整形** → 既定表示が完全に不変で、`--one-line` がパス中の改行・タブを壊さない。
2. **隠しファイル除外** → 明示指定したルートファイルは除外せず、隠しディレクトリの既存挙動と混ざらない。
3. **ペア制約** → 制約はグループ化だけを絞り、キーパー・アクション・レポートの意味を変えない。
4. **権限一致** → exact モード以外に影響せず、メタデータ取得失敗時にファイルを落とさない。
5. **CLI 進捗** → 端末以外(stderr がパイプ)では制御文字を一切書かず、`done == total` で改行して行を閉じる。
6. **コピー/リネーム** → dry-run が副作用ゼロ、移動先の遅延出現で上書きしない、コピー元は絶対に失わない。
7. **対話式 prune** → 不正入力でループせず、`q` で即終了し、`--apply` なしでは何も動かさない。
8. **プリセット** → 旧設定 JSON が読み込め、プリセット適用が既存キーパーを壊さない。
9. **スタンプ** → スタンプは成功した走査の後だけ進み、失敗・キャンセルでは動かない。

---

## 対象ファイルと責務

| ファイル | この計画での責務 |
| --- | --- |
| `src/main.rs` | 新フラグ、出力整形、進捗配線、`prune`/`complete`/`equal`/`hash` サブコマンド |
| `src/config.rs` | `exclude_hidden_files`, `same_permissions`, ペア制約フィールド |
| `src/scan.rs` | 隠しファイル判定、`pair_matches_constraints`, `ScanStage::label`, `TerminalProgress`/`progress_line` |
| `src/pattern.rs` | 変更なし(隠しファイルは walk 側で判定) |
| `src/exact.rs` | 権限一致のグループ化 |
| `src/actions.rs` | `CopyTo`/`Rename`、`prune_selection` |
| `src/quarantine.rs` | `copy_file`(fsync 付きコピー) |
| `src/settings.rs` | `SelectionPreset` と `GuiSettings` の新フィールド |
| `src/bin/gui/app.rs` | `presets_row` とハンドラ |
| `src/bin/gui/settings_ui.rs` | プリセット行の登録 |

実行順はタスク番号順。1/5/7/8/10 は `main.rs`、2/3 は `scan.rs` と `config.rs`、6 は `actions.rs` と `quarantine.rs`、9 は GUI。同じ関数を触るタスクは順序を守る。

---

### Task 1: 出力の並び順・整形フラグ

**Files:**
- Modify: `src/main.rs`
- Test: `src/main.rs` の `mod tests`

**Interfaces:**
- Produces(main.rs): `#[derive(Clone, Copy, Debug, PartialEq, Eq)] enum GroupSort { Group, Size, Time, Name }`
- Produces(main.rs): `fn ordered_groups(groups: &mut [NearDuplicateGroup], sort: GroupSort, reverse: bool, facts: &HashMap<PathBuf, (u64, i64)>)`
- Produces(main.rs): `fn group_lines(group: &NearDuplicateGroup, index: usize, omit_first: bool, one_line: bool) -> Vec<String>`
- Produces(CLI): `--sort <group|size|time|name>`, `--reverse`, `--omit-first`, `--one-line`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn sort_orders_by_size_time_name_and_reverses() {
    let groups = vec![
        NearDuplicateGroup { paths: vec!["c".into()], difference: 0.0 },
        NearDuplicateGroup { paths: vec!["a".into()], difference: 0.0 },
        NearDuplicateGroup { paths: vec!["b".into()], difference: 0.0 },
    ];
    let facts: HashMap<PathBuf, (u64, i64)> = [
        (PathBuf::from("a"), (30, 1)),
        (PathBuf::from("b"), (10, 3)),
        (PathBuf::from("c"), (20, 2)),
    ].into();
    let mut by_size = groups.clone();
    ordered_groups(&mut by_size, GroupSort::Size, false, &facts);
    assert_eq!(by_size[0].paths[0], PathBuf::from("b"));
    let mut reversed = groups.clone();
    ordered_groups(&mut reversed, GroupSort::Name, true, &facts);
    assert_eq!(reversed[0].paths[0], PathBuf::from("c"));
}

#[test]
fn one_line_escapes_separators_and_omits_the_first_member() {
    let group = NearDuplicateGroup {
        paths: vec!["a.mp4".into(), "b\tc.mp4".into()],
        difference: 0.0,
    };
    assert_eq!(group_lines(&group, 0, false, true), vec!["a.mp4\tb\\tc.mp4"]);
    assert_eq!(group_lines(&group, 0, true, false), vec!["b\tc.mp4"]);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --bin videoduplicate sort_orders one_line_escapes`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`ordered_groups` は `sort_by` でキーを決める: `Size` はグループ内サイズ合計、`Time` は最大 mtime、`Name` は先頭パス、`Group` は元の順。`facts` に無いパスは `(0, 0)`。`reverse` は比較器の反転。`group_lines` は `--omit-first` で先頭を落とし、`one_line` はタブ区切りで各パスの `\t`/`\n`/`\\` をエスケープした1行を返す。既存の表示ループをこの関数経由に置き換える(既定は `Group`, 逆順なし, 省略なし, 複数行で現状と同一)。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --bin videoduplicate`
Expected: PASS

- [ ] **Step 5: CLI に4フラグを足す**

引数ループで `sort` を `GroupSort` にパース(不正値は `usage()`)、`reverse`/`omit_first`/`one_line` を bool で持つ。`usage()` に4行追加。facts は `outcome.entries` から `(size, mtime)` を作る。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/main.rs
git commit -m "feat(cli): output sort and formatting flags"
```

---

### Task 2: 隠しファイル除外

**Files:**
- Modify: `src/config.rs`, `src/scan.rs`, `src/main.rs`
- Test: `src/scan.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::exclude_hidden_files: bool`(既定 `false`)
- Produces(CLI): `--exclude-hidden-files`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn hidden_files_are_dropped_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".hidden.mp4"), b"x").unwrap();
    std::fs::write(dir.path().join("shown.mp4"), b"x").unwrap();
    let kept = walk_files(dir.path(), &Config::default());
    assert!(kept.iter().any(|path| path.ends_with(".hidden.mp4")));
    let config = Config { exclude_hidden_files: true, ..Config::default() };
    let dropped = walk_files(dir.path(), &config);
    assert!(!dropped.iter().any(|path| path.ends_with(".hidden.mp4")));
    assert!(dropped.iter().any(|path| path.ends_with("shown.mp4")));
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib scan::tests::hidden_files`
Expected: FAIL(フィールドが無い)

- [ ] **Step 3: 実装する**

`walk_roots` のファイル分岐で、`config.exclude_hidden_files && entry.file_name().to_string_lossy().starts_with('.')` なら `continue`。明示ファイルルートの分岐(`root.is_file()`)は既存コメントどおり選択フィルタをバイパスするので変えない。`Config::default` とCLIフラグ、`usage()` を更新。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib scan::tests`
Expected: PASS

- [ ] **Step 5: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/config.rs src/scan.rs src/main.rs
git commit -m "feat(walk): opt-in hidden-file exclusion"
```

---

### Task 3: ペア制約フィルタ

**Files:**
- Modify: `src/config.rs`, `src/scan.rs`, `src/main.rs`, `src/bin/gui/app.rs`
- Test: `src/scan.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::pair_same_name: bool`, `Config::pair_different_name: bool`, `Config::pair_same_dirname: bool`, `Config::pair_mtime_window_millis: Option<i64>`(すべて既定 `false`/`None`)
- Produces: `pub fn pair_matches_constraints(a: &Path, b: &Path, config: &Config) -> bool`
- Produces(CLI): `--same-name`, `--different-name`, `--same-dirname`, `--mtime-window <seconds>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn pair_constraints_check_names_folders_and_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("x/clip.mp4");
    let b = dir.path().join("y/clip.mp4");
    let c = dir.path().join("x/other.mp4");
    for path in [&a, &b, &c] { std::fs::create_dir_all(path.parent().unwrap()).unwrap(); std::fs::write(path, b"x").unwrap(); }
    assert!(pair_matches_constraints(&a, &b, &Config { pair_same_name: true, ..Config::default() }));
    assert!(!pair_matches_constraints(&a, &c, &Config { pair_same_name: true, ..Config::default() }));
    assert!(pair_matches_constraints(&a, &c, &Config { pair_different_name: true, ..Config::default() }));
    assert!(pair_matches_constraints(&a, &b, &Config { pair_same_dirname: true, ..Config::default() }) == false);
    assert!(pair_matches_constraints(&a, &c, &Config { pair_same_dirname: true, ..Config::default() }));
    assert!(pair_matches_constraints(&a, &b, &Config { pair_mtime_window_millis: Some(60_000), ..Config::default() }));
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib scan::tests::pair_constraints`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`file_name()`/`parent()` を比較し、`pair_mtime_window_millis` があるときだけ両パスの `metadata()?.modified()` を読んで差を比べる(読めないファイルは制約を課さない)。CLI では `pair_allowed` クロージャに `&& pair_matches_constraints(a, b, &config)` を足し、GUI の `pair_filter` も同じ(config を引数に足す)。`usage()` を更新。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: コミット**

```bash
git add src/config.rs src/scan.rs src/main.rs src/bin/gui/app.rs
git commit -m "feat(compare): opt-in pair constraints"
```

---

### Task 4: 権限一致の完全重複グループ化

**Files:**
- Modify: `src/config.rs`, `src/exact.rs`, `src/main.rs`
- Test: `src/exact.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::same_permissions: bool`(既定 `false`、exact モード限定)
- Produces(exact.rs): `fn permission_key(metadata: &std::fs::Metadata) -> String`
- Produces(CLI): `--same-permissions`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn same_permissions_splits_identical_content() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp4");
    let b = dir.path().join("b.mp4");
    std::fs::write(&a, b"same").unwrap();
    std::fs::write(&b, b"same").unwrap();
    let mut permissions = std::fs::metadata(&b).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&b, permissions).unwrap();

    let loose = find_duplicates_with(dir.path(), &Config::default()).unwrap();
    assert_eq!(loose.len(), 1);
    let strict = find_duplicates_with(dir.path(), &Config { same_permissions: true, ..Config::default() }).unwrap();
    assert!(strict.is_empty(), "different permissions must not group");
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib exact::tests::same_permissions`
Expected: FAIL(フィールドが無い)

- [ ] **Step 3: 実装する**

`permission_key` は readonly を全OSで、Unix では mode の下位9bit・uid・gid も含める(`quarantine::permissions_equal` と同じ材料)。`find_duplicates_with` の `by_hash` の後、`config.same_permissions` のときだけ `(hash, permission_key)` で再分割する。グループ内のどれか1つでも metadata が読めなければ、そのグループは分割せず丸ごと残す(ファイルを落とさない)。CLIフラグと `usage()` を更新。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib exact::tests`
Expected: PASS

- [ ] **Step 5: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/config.rs src/exact.rs src/main.rs
git commit -m "feat(exact): opt-in permission-equal grouping"
```

---

### Task 5: CLI の進捗/ETA

**Files:**
- Modify: `src/scan.rs`, `src/main.rs`, `src/pdq_scan.rs`, `src/bin/gui/app.rs`
- Test: `src/scan.rs` の `mod tests`

**Interfaces:**
- Produces: `impl ScanStage { pub fn label(self) -> &'static str }`
- Produces: `pub fn progress_line(progress: ScanProgress, elapsed: std::time::Duration) -> String`
- Produces: `pub struct TerminalProgress { start: std::time::Instant, enabled: bool }` と `TerminalProgress::new(enabled: bool)`, `update(&mut self, progress: ScanProgress)`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn progress_line_shows_counts_stage_and_eta() {
    let line = progress_line(
        ScanProgress { done: 50, total: 100, stage: ScanStage::Sampling, root: None },
        std::time::Duration::from_secs(10),
    );
    assert!(line.contains("50/100"));
    assert!(line.contains("Scanning"));
    assert!(line.contains("eta 10s"), "{line}");
    let empty = progress_line(ScanProgress { done: 0, total: 0, stage: ScanStage::Pdq, root: None }, std::time::Duration::ZERO);
    assert!(empty.contains("0/0"));
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib scan::tests::progress_line`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`ScanStage::label` に現在 `app.rs::stage_label` が持つ文字列を移し、`stage_label` は `stage.label()` を返すだけにする。`progress_line` は `done/total label eta Ns`(done 0 なら eta 0、`done == total` なら eta 0)。`TerminalProgress::update` は `enabled` のときだけ `eprint!("\r{line}")` し、`done == total` で `eprintln!()`。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib scan::tests`
Expected: PASS

- [ ] **Step 5: main に配線する**

`use std::io::IsTerminal;` を足し、`find`/`scan`/`pdq` の走査で `let progress = std::sync::Mutex::new(TerminalProgress::new(std::io::stderr().is_terminal()));`、`on_progress` クロージャで lock して `update` する(`ScanControl` は `Sync` を要求するため)。`ScanControl` に入れて `scan_roots_with_control` / `scan_pdq_collect_with_control` を呼ぶ(キャンセルは `None`)。パイプ時は何も書かれない。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/scan.rs src/main.rs src/pdq_scan.rs src/bin/gui/app.rs
git commit -m "feat(cli): terminal progress with ETA"
```

---

### Task 6: コピーとリネームのアクション

**Files:**
- Modify: `src/actions.rs`, `src/quarantine.rs`, `src/main.rs`
- Test: `src/actions.rs`, `src/quarantine.rs` の `mod tests`

**Interfaces:**
- Produces: `FileAction::CopyTo(PathBuf)`, `FileAction::Rename`
- Produces: `pub fn copy_file(from: &Path, to: &Path) -> std::io::Result<()>`(quarantine.rs。fsync してから戻る)
- Produces(CLI): `--action copy-to:<dir>`, `--action rename`
- Produces(actions.rs): `fn ensure_destination_free(path: &Path) -> Result<(), String>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn copy_to_keeps_the_source_and_reserves_names() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("one/clip.mp4");
    let second = dir.path().join("two/clip.mp4");
    let keeper_a = dir.path().join("one/keeper.mp4");
    let keeper_b = dir.path().join("two/keeper.mp4");
    for path in [&first, &second, &keeper_a, &keeper_b] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(&first, b"one").unwrap();
    std::fs::write(&second, b"two").unwrap();
    std::fs::write(&keeper_a, b"keep").unwrap();
    std::fs::write(&keeper_b, b"keep").unwrap();
    let groups = [
        NearDuplicateGroup { paths: vec![keeper_a.clone(), first.clone()], difference: 0.0 },
        NearDuplicateGroup { paths: vec![keeper_b.clone(), second.clone()], difference: 0.0 },
    ];
    let keepers = [Some(keeper_a), Some(keeper_b)];
    let selected: HashSet<PathBuf> = [first.clone(), second.clone()].into();
    let facts: HashMap<PathBuf, (u64, i64)> = [(first.clone(), (3, 0)), (second.clone(), (3, 0))].into();

    let out = dir.path().join("out");
    let plan = plan(&groups, &keepers, &selected, FileAction::CopyTo(out.clone()), &facts, &[]);

    assert!(!out.exists());
    let report = execute(dir.path(), &plan, false);
    assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
    assert!(first.exists() && second.exists(), "copy never removes the source");
    assert_eq!(std::fs::read_to_string(out.join("clip.mp4")).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(out.join("clip (1).mp4")).unwrap(), "two");
}

#[test]
fn rename_moves_within_the_folder_without_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.mp4");
    let keeper = dir.path().join("keeper.mp4");
    std::fs::write(&file, b"x").unwrap();
    std::fs::write(&keeper, b"keep").unwrap();
    std::fs::write(dir.path().join("clip (1).mp4"), b"taken").unwrap();
    let group = NearDuplicateGroup { paths: vec![keeper.clone(), file.clone()], difference: 0.0 };
    let selected: HashSet<PathBuf> = [file.clone()].into();

    let plan = plan(&[group], &[Some(keeper)], &selected, FileAction::Rename, &HashMap::new(), &[]);
    let report = execute(dir.path(), &plan, false);

    assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
    assert!(dir.path().join("clip (2).mp4").exists());
    assert_eq!(std::fs::read(dir.path().join("clip (1).mp4")).unwrap(), b"taken");
    assert!(!file.exists());
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib actions::tests::copy_to actions::tests::rename`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`plan` の `MoveTo` 展開を `fn per_file_destination(dir, path, taken) -> PathBuf` に切り出し、`CopyTo` も同じ展開を使う。`Rename` は同一ディレクトリで `stem (n).ext` の空き名(`taken` と実在ファイルの両方)を確保する。`copy_file` は `std::fs::copy` → 書き込みハンドルを open して `sync_all`。`apply` は `CopyTo`/`Rename` でも `ensure_destination_free` を通し(`MoveTo` の既存チェックもこのヘルパに置き換える)、`CopyTo` はコピー後に元を消さない。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib actions::tests quarantine::tests`
Expected: PASS

- [ ] **Step 5: CLI に `copy-to:` と `rename` を足す**

`parse_action` を拡張し、`copy-to:<dir>` は `CopyTo`、`rename` は `Rename`。`usage()` を更新。`exact --action` と `apply` の両方で同じパーサを使う。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/actions.rs src/quarantine.rs src/main.rs
git commit -m "feat(actions): copy-to and rename actions"
```

---

### Task 7: 対話式 prune

**Files:**
- Modify: `src/actions.rs`, `src/main.rs`
- Test: `src/actions.rs` の `mod tests`

**Interfaces:**
- Produces: `#[derive(Clone, Debug, PartialEq, Eq)] pub enum PruneChoice { Keep, Move(Vec<usize>), Skip, Quit, Invalid }`
- Produces: `pub fn parse_prune_line(line: &str, members: usize) -> PruneChoice`(1始まりの番号を0始まりに変換、範囲外は `Invalid`)
- Produces: `pub fn prune_selection(groups: &[NearDuplicateGroup], input: &mut impl std::io::BufRead, out: &mut impl std::io::Write) -> std::io::Result<Vec<PathBuf>>`
- Produces(CLI): `videoduplicate prune <roots...> [--partial] [--apply]`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn prune_lines_parse_choices() {
    assert_eq!(parse_prune_line("", 3), PruneChoice::Keep);
    assert_eq!(parse_prune_line("k", 3), PruneChoice::Keep);
    assert_eq!(parse_prune_line("s", 3), PruneChoice::Skip);
    assert_eq!(parse_prune_line("q", 3), PruneChoice::Quit);
    assert_eq!(parse_prune_line("m 2", 3), PruneChoice::Move(vec![1]));
    assert_eq!(parse_prune_line("m 1 3", 3), PruneChoice::Move(vec![0, 2]));
    assert_eq!(parse_prune_line("m 9", 3), PruneChoice::Invalid);
    assert_eq!(parse_prune_line("x", 3), PruneChoice::Invalid);
}

#[test]
fn prune_selection_reads_a_script_and_quits() {
    let groups = [group(&["a", "b", "c"]), group(&["d", "e"])];
    let mut input = std::io::Cursor::new("m 2\ns\nq\n");
    let mut out = Vec::new();
    let chosen = prune_selection(&groups, &mut input, &mut out).unwrap();
    assert_eq!(chosen, vec![PathBuf::from("b")]);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib actions::tests::prune`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`prune_selection` はグループごとに番号付きメンバーと `[k]eep [m]ove [s]kip [q]uit` を書き、1行読む。`Invalid` は再プロンプト、`Quit` は即終了、`Move` は選ばれたパスを結果に積む。EOF は終了扱い。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib actions::tests`
Expected: PASS

- [ ] **Step 5: CLI サブコマンドを足す**

`prune <roots...> [--partial] [--apply]`: 既存の find パイプライン(scan → compare、必要なら partial)でグループを作り、`prune_selection(stdin, stderr)` を実行。選ばれたパスを既存 `plan`(キーパー保護付き・quarantine)に積み、`--apply` のときだけ最後に `[y/N]` を読んで `execute_in_roots`。既定は計画表示のみ。`usage()` を更新。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/actions.rs src/main.rs
git commit -m "feat(cli): guided prune"
```

---

### Task 8: シェル補完と `equal` / `hash` 単体コマンド

**Files:**
- Modify: `src/main.rs`
- Test: `src/main.rs` の `mod tests`

**Interfaces:**
- Produces(main.rs): `fn completion_script(shell: &str) -> Option<&'static str>`
- Produces(main.rs): `fn equal_code(a: &Path, b: &Path) -> u8`(0 = 同一、1 = 違う・エラー)
- Produces(CLI): `videoduplicate complete <bash|zsh|powershell>`, `videoduplicate equal <a> <b>`, `videoduplicate hash <file>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn completions_name_every_subcommand() {
    for shell in ["bash", "zsh", "powershell"] {
        let script = completion_script(shell).unwrap();
        for command in ["exact", "find", "scan", "music", "names", "dirs", "lint", "pdq", "cache", "apply", "eval", "prune", "equal", "hash", "complete"] {
            assert!(script.contains(command), "{shell} misses {command}");
        }
    }
    assert_eq!(completion_script("fish"), None);
}

#[test]
fn equal_reports_identical_and_different_files() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp4");
    let b = dir.path().join("b.mp4");
    let c = dir.path().join("c.mp4");
    std::fs::write(&a, b"same").unwrap();
    std::fs::write(&b, b"same").unwrap();
    std::fs::write(&c, b"diff").unwrap();
    assert_eq!(equal_code(&a, &b), 0);
    assert_eq!(equal_code(&a, &c), 1);
    assert_eq!(equal_code(&a, &dir.path().join("missing")), 1);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --bin videoduplicate completions_name equal_reports`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

補完はサブコマンド名を列挙する静的な最小スクリプト(`complete -W "..." videoduplicate` / `compdef` / `Register-ArgumentCompleter`)を返す。`equal_code` はサイズ不一致で即1、一致なら `exact::full_hash` を比較。`hash` は `exact::full_hash` を表示。各サブコマンドを `main` の match に足し、`usage()` を更新。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --bin videoduplicate`
Expected: PASS

- [ ] **Step 5: コミット**

```bash
git add src/main.rs
git commit -m "feat(cli): completions, equal and hash commands"
```

---

### Task 9: 名前付き選択プリセット

**Files:**
- Modify: `src/settings.rs`, `src/bin/gui/app.rs`
- Test: `src/settings.rs`, `src/bin/gui/app.rs` の `mod tests`

**Interfaces:**
- Produces(settings.rs): `pub struct SelectionPreset { pub name: String, pub strategy: KeepStrategy, pub quality_order: Vec<QualityCriterion>, pub quality_disabled: Vec<QualityCriterion> }`
- Produces: `GuiSettings::selection_presets: Vec<SelectionPreset>`, `GuiSettings::active_preset: Option<String>`
- Produces(app.rs): `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub(crate) enum PresetCommand { None, Apply, Save, Delete }`, `pub(crate) fn presets_row(ui: &mut egui::Ui, presets: &[SelectionPreset], active: &mut Option<String>, name: &mut String) -> PresetCommand`
- Produces(app.rs): `pub(crate) fn apply_selection_preset(&mut self, preset: &SelectionPreset)`

- [ ] **Step 1: 失敗するテストを書く**

`settings.rs`: `selection_presets` と `active_preset` を持つ `GuiSettings` の保存→読込の往復、および旧 JSON(フィールド無し)が既定値で読めること。

`app.rs` の kittest:

```rust
#[test]
fn kittest_clicks_preset_apply_and_save() {
    use egui_kittest::kittest::Queryable;

    let presets = vec![SelectionPreset {
        name: "small".into(),
        strategy: KeepStrategy::Smallest,
        quality_order: QualityCriteria::default().order,
        quality_disabled: Vec::new(),
    }];
    let mut active = Some("small".to_string());
    let mut name = String::new();
    let mut command = std::cell::Cell::new(PresetCommand::None);
    let mut harness = egui_kittest::Harness::new_ui(|ui| {
        command.set(presets_row(ui, &presets, &mut active, &mut name));
    });
    harness.step();
    harness.get_by_label("Apply preset").click();
    harness.step();
    assert_eq!(command.get(), PresetCommand::Apply);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --features gui --bin videoduplicate-gui kittest_clicks_preset`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`GuiSettings` に `#[serde(default)]` の2フィールドを追加(構造体は既に `#[serde(default)]`)。`presets_row` はプリセットの ComboBox、名前の TextEdit、「Apply preset」「Save preset」「Delete preset」ボタンを持ち、押されたものだけを返す(副作用なし)。`apply_selection_preset` は strategy と品質基準を設定して `apply_keep_strategy` を呼ぶ(既存キーパーのマージ規則はそのまま)。`Save` は `active` の名前で現在の strategy+criteria を `settings.selection_presets` に上書き保存、`Delete` は削除。ツールバーの戦略行の隣に `presets_row` を置き、コマンドを処理する。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: コミット**

```bash
git add src/settings.rs src/bin/gui/app.rs
git commit -m "feat(gui): named selection presets"
```

---

### Task 10: 増分スキャン・スタンプ

**Files:**
- Modify: `src/main.rs`
- Test: `src/main.rs` の `mod tests`

**Interfaces:**
- Produces(main.rs): `fn stamp_millis(path: &Path) -> Option<i64>`
- Produces(main.rs): `fn touch_stamp(path: &Path) -> std::io::Result<()>`
- Produces(CLI): `--stamp <file>`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn stamp_reads_its_mtime_and_touches_forward() {
    let dir = tempfile::tempdir().unwrap();
    let stamp = dir.path().join("last-scan.stamp");
    assert_eq!(stamp_millis(&stamp), None);
    touch_stamp(&stamp).unwrap();
    let first = stamp_millis(&stamp).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    touch_stamp(&stamp).unwrap();
    assert!(stamp_millis(&stamp).unwrap() >= first);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --bin videoduplicate stamp_reads`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`stamp_millis` は `metadata().modified()` を epoch ミリ秒に変換(無ければ `None`)。`touch_stamp` は `std::fs::write(path, b"")`(存在すれば truncate で mtime 更新、無ければ作成)。`--stamp <file>` を引数ループに追加し、走査前に `config.modified_after_millis = stamp_millis(file).or(config.modified_after_millis)`。`find`/`scan`/`pdq` が正常終了したときにだけ `touch_stamp` する(キャンセル・失敗では触らない)。`usage()` を更新。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --bin videoduplicate`
Expected: PASS

- [ ] **Step 5: コミット**

```bash
git add src/main.rs
git commit -m "feat(cli): incremental scan stamp"
```

---

## この計画でやらないこと

- **多言語 UI**: egui の既定フォントに CJK が無く、日本語表示にはフォント同梱(バイナリサイズ増)と全文字列のカタログ化が必要。別プロジェクトとして切り出す。
- **スマート move(ルート相対パスの再現)**: 平坦な `move-to` + 連番で実用上足りるので見送り。必要になったら `PlanContext` を導入する。
- **削除時のバイト再比較**: パラノイド比較はスキャン時に実装済みで、削除直前はサイズ+mtime の TOCTTOU 再検証がある。近重複の削除はバイト一致しないので意味が無い。
- **選択式言語(expression language)**: プリセット+戦略で足りる。必要になったら別計画。
- **ファイル単位の TUI コマンド言語**: GUI のキーボード操作で代替。
