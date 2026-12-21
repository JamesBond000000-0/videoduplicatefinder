# 競合ギャップ第1波 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 競合調査で残った10項目を、既存の共有コア(scan / actions / cache / report / selection)に小さなインターフェースを足して実装する。

**Architecture:** 新しいモジュールは作らず、既存モジュールの責務を保つ。CLI と egui GUI は同じライブラリ関数を呼ぶ。破壊的操作は既存の `plan`/`execute` の安全契約(サイズ+mtime再検証、キーパー保護、dry-run既定)を通す。

**Tech Stack:** Rust edition 2024, rusqlite, serde_json, eframe/egui 0.38, cfg(unix)/cfg(windows) の手書き FFI(追加クレートなし)。

**Spec:** `docs/superpowers/specs/2026-12-20-file-ops-cli-design.md`(重複項目の設計), `docs/COMPETITIVE-ANALYSIS.md`(全体の根拠)

## Global Constraints

- 追加依存なし(テスト専用の `egui_kittest` のみ許可。既に `Cargo.toml` の dev-dependencies に追加済み)。`Config` と `GuiSettings` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加のみ)。
- **テストに使う動画・画像は FFmpeg で生成した合成サンプルだけ**。隔離した一時フォルダに作り、そのフォルダだけを走査する。実在の動画・画像は `samples/` に隔離し、テストからは読まない(プライバシー)。
- 破壊的操作は dry-run 既定・サイズ+mtime/inode の再検証・グループごとに最低1本保護。
- 既存の既定テキスト出力と既存 CLI 挙動を変えない(新機能は opt-in)。
- Windows のパス比較は大小文字を無視する。
- GUI のテストは `egui_kittest::Harness` で描画し、AccessKit 経由でウィジェットを探して操作する(`widgets.rs` の `kittest_reads_the_rendered_path_label` が既存例)。ピクセル比較は `wgpu`/`snapshot` 機能が必要なのでやらない。
- 各タスクの終わりに `cargo test`(GUI を含むものは `cargo test --features gui`)が緑の状態でコミットする。
- リンク作成の権限が無い環境(Windows の非開発者モードなど)では、テストをスキップして理由を出力する。

## Review Focus

1. **リンク置換の失敗** → Windows の権限不足や reflink 非対応 FS で、重複ファイルが消えたまま・壊れたままにならない。
2. **一時停止フラグの残留** → スキャン終了・キャンセル後にフラグが残り、次のスキャンが永久に止まらない。
3. **同一性リリンク** → 新旧両方のキャッシュ行があるとき、別ファイルの指紋を誤って返さない。
4. **グループ無視の部分集合判定** → 移動済みパスや Windows の大小文字で、グループを誤って隠さない。
5. **包含パターン** → ディレクトリを枝刈りして0件になったり、明示指定したファイルを落とさない。
6. **レポート駆動アクション** → 変更済み・消えたファイルに手を出さない。
7. **評価のパス表現** → 真値とレポートのセパレータ/大小文字の差でスコアが不当に0にならない。

## 対象ファイルと責務

| ファイル | この計画での責務 |
| --- | --- |
| `src/exact.rs` | パラノイド比較(`files_equal`, `split_by_content`) |
| `src/quarantine.rs` | シンボリックリンク置換、reflink 置換 |
| `src/bin/gui/app.rs` | リンク要求の共通化、停止/再開、ルート別進捗、無視グループ管理、キーパー戦略の適用 |
| `src/bin/gui/results_view.rs` | グループメニューのリンクボタン |
| `src/bin/gui/settings_ui.rs` | 包含パターン行、無視グループ行 |
| `src/cache.rs` | 依存テーブルのリリンク、無視グループ表と操作 |
| `src/group.rs` | 無視グループの判定・フィルタ |
| `src/scan.rs` | `ScanControl::pause`、`RootProgress`、包含フィルタ、`wait_while_paused` |
| `src/pdq_scan.rs` | 新フィールドへの追従 |
| `src/config.rs` | `paranoid`, `included_patterns` |
| `src/pattern.rs` | `PatternSet::is_empty` |
| `src/selection.rs` | `KeepStrategy`, `MemberInfo`, `auto_keepers` |
| `src/settings.rs` | キーパー戦略と自動適用の永続化 |
| `src/report.rs` | 出力フォーマット |
| `src/actions.rs` | レポートからの操作計画 |
| `src/eval.rs` | 真値を含む AP/nDCG、`evaluate`、真値パース |
| `src/main.rs` | 新しい CLI フラグとサブコマンド |

実行順は下のタスク番号順。2→3、7→8、9→10、12→13 は同じファイルを触るので順序を守る。他は独立。

---

### Task 1: パラノイド・バイト比較

**Files:**
- Modify: `src/exact.rs`, `src/config.rs`, `src/main.rs`
- Test: `src/exact.rs` の `mod tests`

**Interfaces:**
- Produces: `pub fn files_equal(a: &Path, b: &Path) -> std::io::Result<bool>`
- Produces: `Config::paranoid: bool`(既定 `false`)
- Produces(private): `fn split_by_content(paths: Vec<PathBuf>) -> Vec<Vec<PathBuf>>`(各グループ昇順、グループは先頭パス順)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn files_equal_compares_bytes_not_just_size() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    let c = dir.path().join("c.bin");
    std::fs::write(&a, b"abcd").unwrap();
    std::fs::write(&b, b"abcd").unwrap();
    std::fs::write(&c, b"abce").unwrap();
    assert!(files_equal(&a, &b).unwrap());
    assert!(!files_equal(&a, &c).unwrap());
    assert!(files_equal(&a, &dir.path().join("missing.bin")).is_err());
}

#[test]
fn split_by_content_separates_same_size_different_bytes() {
    let dir = tempfile::tempdir().unwrap();
    for (name, data) in [("a", b"one"), ("b", b"one"), ("c", b"two"), ("d", b"two")] {
        std::fs::write(dir.path().join(name), data).unwrap();
    }
    let paths = ["a", "b", "c", "d"].map(|n| dir.path().join(n)).to_vec();
    let groups = split_by_content(paths);
    assert_eq!(groups.len(), 2);
    assert!(groups.iter().all(|group| group.len() == 2));
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib exact::tests::files_equal_compares_bytes_not_just_size exact::tests::split_by_content_separates_same_size_different_bytes`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`files_equal`: 両方の metadata の長さが違えば `Ok(false)`。両方開いて 64 KiB バッファ2枚で読み、チャンクごとに比較。`split_by_content`: 先頭を基準に `files_equal` で同一なものを集め、残りを再帰的に分割(`Err` は「違う」扱い)。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib exact::tests`
Expected: PASS

- [ ] **Step 5: 走査に配線し、走査テストを足す**

`find_duplicates_with` の `by_hash` ループ内で、`config.paranoid` のとき `split_by_content(files)` の各サブグループ(2件以上)を `DuplicateGroup` にする。既存の `groups_byte_identical_videos_only` と同じ形で `Config { paranoid: true, ..Config::default() }` のテストを追加。

- [ ] **Step 6: CLI に `--paranoid` を足す**

`main.rs` の引数ループに `"--paranoid" => config.paranoid = true,`、`usage()` に `--paranoid         byte-compare files that share a hash before grouping` を追加。

- [ ] **Step 7: 検証してコミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/exact.rs src/config.rs src/main.rs
git commit -m "feat(exact): paranoid byte comparison before grouping"
```

---

### Task 2: リンク置換の共通化とシンボリックリンク

**Files:**
- Modify: `src/quarantine.rs`, `src/bin/gui/app.rs`, `src/bin/gui/results_view.rs`
- Test: `src/quarantine.rs` の `mod tests`, `src/bin/gui/app.rs` の `mod tests`

**Interfaces:**
- Produces: `pub fn replace_with_symlink(keeper: &Path, duplicate: &Path) -> std::io::Result<()>`
- Produces(app.rs): `enum LinkKind { Hardlink, Symlink }`, `struct LinkRequest { kind: LinkKind, keeper: PathBuf, member: PathBuf }`
- Produces(app.rs): `pending_link: Option<LinkRequest>`, `fn execute_link(&mut self, request: LinkRequest)`, `fn link_allowed(keeper: &Path, member: &Path, originals: &[PathBuf], force: bool) -> bool`(既存 `hardlink_allowed` の改名)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn symlink_replace_points_the_duplicate_at_the_keeper() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = dir.path().join("keeper.mp4");
    let dupe = dir.path().join("dupe.mp4");
    std::fs::write(&keeper, b"data").unwrap();
    std::fs::write(&dupe, b"data").unwrap();
    if let Err(err) = replace_with_symlink(&keeper, &dupe) {
        eprintln!("cannot create symlinks here ({err}) - skipping");
        return;
    }
    let meta = std::fs::symlink_metadata(&dupe).unwrap();
    assert!(meta.file_type().is_symlink());
    assert_eq!(std::fs::read(&dupe).unwrap(), b"data");
    assert_eq!(std::fs::read(&keeper).unwrap(), b"data");
}

#[test]
fn symlink_replace_refuses_mismatched_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = dir.path().join("keeper.mp4");
    let dupe = dir.path().join("dupe.mp4");
    std::fs::write(&keeper, b"data").unwrap();
    std::fs::write(&dupe, b"data").unwrap();
    let mut permissions = std::fs::metadata(&keeper).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&keeper, permissions).unwrap();
    let err = replace_with_symlink(&keeper, &dupe).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(!std::fs::symlink_metadata(&dupe).unwrap().file_type().is_symlink());
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib quarantine::tests::symlink_replace`
Expected: FAIL(未定義)

- [ ] **Step 3: `replace_with_symlink` を実装する**

`hardlink_replace` と同じ手順: `canonicalize` → 同一パスなら `Ok(())` → `permissions_equal` で拒否 → 一時名 `.{name}.vdf-symlink-tmp` に `std::os::unix::fs::symlink` / `std::os::windows::fs::symlink_file` でリンク作成 → 元を削除(失敗したら一時リンクも削除)→ `rename`。非 unix/windows は `Unsupported`。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib quarantine::tests`
Expected: PASS(Windows で権限が無い場合はスキップ表示)

- [ ] **Step 5: GUI のハードリンク専用フローを共通化する**

`hardlink_allowed` を `link_allowed` に改名(テストも更新)。`pending_hardlink` を `pending_link: Option<LinkRequest>` に置き換え、確認ウィンドウと `execute_hardlink` を `execute_link` に統合する。`execute_link` は `Hardlink` なら `force_hardlink` を force に渡し、`Symlink` は常に force=false。originals 配下の拒否メッセージは kind のラベルを使う。

- [ ] **Step 6: グループメニューにボタンを足す**

`GroupActions` の `hardlink` を `link: Option<(LinkKind, PathBuf, PathBuf)>` に変え、各メンバー行に「Replace with hardlink to keeper」と「Replace with symlink to keeper」を並べる。

- [ ] **Step 7: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/quarantine.rs src/bin/gui/app.rs src/bin/gui/results_view.rs
git commit -m "feat(gui): symlink replacement and shared link flow"
```

---

### Task 3: reflink/CoW 置換

**Files:**
- Modify: `src/quarantine.rs`, `src/bin/gui/app.rs`, `src/bin/gui/results_view.rs`
- Test: `src/quarantine.rs` の `mod tests`

**Interfaces:**
- Produces: `pub fn reflink_replace(keeper: &Path, duplicate: &Path) -> std::io::Result<()>`
- Produces(app.rs): `LinkKind::Reflink`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn reflink_never_corrupts_the_duplicate_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = dir.path().join("keeper.mp4");
    let dupe = dir.path().join("dupe.mp4");
    std::fs::write(&keeper, b"keeper-data").unwrap();
    std::fs::write(&dupe, b"keeper-data").unwrap();
    match reflink_replace(&keeper, &dupe) {
        Ok(()) => assert_eq!(std::fs::read(&dupe).unwrap(), b"keeper-data"),
        Err(err) => {
            eprintln!("reflink unsupported here ({err}) - skipping");
            assert_eq!(std::fs::read(&dupe).unwrap(), b"keeper-data");
        }
    }
    assert_eq!(std::fs::read(&keeper).unwrap(), b"keeper-data");
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib quarantine::tests::reflink`
Expected: FAIL(未定義)

- [ ] **Step 3: プラットフォーム別 FFI を実装する**

Linux/Android(`#[cfg(any(target_os = "linux", target_os = "android"))]`):

```rust
const FICLONE: std::ffi::c_ulong = 0x4004_9409;
unsafe extern "C" { fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int; }
// ioctl(target_fd, FICLONE, source_fd)
```

Windows(`#[cfg(windows)]`):

```rust
#[repr(C)]
struct DuplicateExtentsData {
    file_handle: *mut std::ffi::c_void,
    source_file_offset: i64,
    target_file_offset: i64,
    byte_count: i64,
}
// CTL_CODE(FILE_DEVICE_FILE_SYSTEM=9, 209, METHOD_BUFFERED=0, FILE_WRITE_DATA=2)
const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x0009_8344;
unsafe extern "system" {
    fn DeviceIoControl(device: *mut std::ffi::c_void, code: u32, in_buffer: *mut std::ffi::c_void,
        in_size: u32, out_buffer: *mut std::ffi::c_void, out_size: u32,
        returned: *mut u32, overlapped: *mut std::ffi::c_void) -> i32;
}
// source と target を開き、target に対して byte_count = source の長さで呼ぶ。
// 0 が返れば last_os_error() を返す(非対応FSは ERROR_INVALID_FUNCTION など)。
```

`reflink_replace`: 両方 `canonicalize` → 同一なら `Ok(())` → keeper を読み取りで、duplicate を read+write で開く → 上記を呼ぶ。非対応プラットフォームは `ErrorKind::Unsupported`。失敗時に内容を書き換えないのは FICLONE / duplicate-extents が全か無かの操作だからで、テストで確認する。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib quarantine::tests`
Expected: PASS(NTFS ではスキップ表示)

- [ ] **Step 5: GUI に配線する**

`LinkKind::Reflink` を追加し、`execute_link` で `reflink_replace` を呼ぶ(originals の保護も権限チェックも不要: CoW なので書き込みは共有されない)。メンバー行に「Replace with reflink to keeper」ボタンを足す。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/quarantine.rs src/bin/gui/app.rs src/bin/gui/results_view.rs
git commit -m "feat: reflink/CoW replacement with platform FFI"
```

---

### Task 4: 同一性キー・キャッシュの依存行リリンク

**Files:**
- Modify: `src/cache.rs`
- Test: `src/cache.rs` の `mod tests`

**Interfaces:**
- Consumes: 既存 `Cache::relink(from: &str, to: &str)`(シグネチャ不変)
- Produces(振る舞い): `relink` が `files` に加えて `samples`, `ai_embeddings`, `pdq_samples`, `pdq_files`, `music_files`, `thumbnails` も同一トランザクションで移す。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn relink_moves_every_analysis_table() {
    let (_dir, mut cache) = temp_cache();
    let old = "C:/media/old.mp4";
    let new = "C:/media/new.mp4";
    cache.upsert_file(&file(old, 10, 20, Some("h"))).unwrap();
    cache.put_samples(old, &[sample(0.5, 1, 7)]).unwrap();
    cache.put_ai_embeddings(old, "model", 1, 2, &[(0.5, vec![1i8, 2])]).unwrap();
    cache.upsert_pdq_file(&PdqFileState {
        path: old.into(), size: 1, mtime: 2, content_hash: None,
        duration: 3.0, algorithm: 1, version: 1, thumbnail_count: 1,
    }).unwrap();
    cache.put_pdq_samples(old, &[(0.5, [1; 4])]).unwrap();
    cache.upsert_music_file(&music_state(old)).unwrap();
    let key = ThumbKey { path: old.into(), mtime: 2, size: 1, at_seconds_millis: 500 };
    cache.put_thumbnail(&key, &CachedThumbnail { width: 1, height: 1, rgba: vec![0; 4] }).unwrap();

    cache.relink(old, new).unwrap();

    assert!(cache.get_file(old).unwrap().is_none());
    assert_eq!(cache.get_samples(new).unwrap(), vec![sample(0.5, 1, 7)]);
    assert_eq!(cache.get_ai_embeddings(new, "model", 1, 2).unwrap().len(), 1);
    assert!(cache.get_pdq_file(new).unwrap().is_some());
    assert_eq!(cache.get_pdq_samples(new).unwrap().len(), 1);
    assert!(cache.get_music_file(new).unwrap().is_some());
    assert!(cache.get_thumbnail(&ThumbKey { path: new.into(), ..key }).unwrap().is_some());
}
```

`temp_cache()` / `file()` / `sample()` / `music_state()` は既存テストのヘルパを再利用し、PDQ とサムネイルは上のとおり構造体を直接組み立てる。

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib cache::tests::relink_moves_every_analysis_table`
Expected: FAIL(pdq/music/thumbnail が旧パスに残る)

- [ ] **Step 3: `relink` を拡張する**

`files` は既存の `UPDATE`。依存テーブルは衝突時に行を失わないよう、すべて次の形にする:

```sql
INSERT OR IGNORE INTO <table>(<columns>) SELECT ?2, <other columns> FROM <table> WHERE path = ?1;
DELETE FROM <table> WHERE path = ?1;
```

`ai_embeddings` は `(path, model_id, position)`、`pdq_samples` は `(path, position, rotation)`、`thumbnails` は `(path, mtime, size, at_seconds)` が主キーなので、この形なら既存の移行先行を上書きしない。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib cache::tests`
Expected: PASS

- [ ] **Step 5: コミット**

```bash
git add src/cache.rs
git commit -m "fix(cache): carry every analysis table through identity relink"
```

---

### Task 5: 一時停止/再開

**Files:**
- Modify: `src/scan.rs`, `src/pdq_scan.rs`, `src/main.rs`, `src/bin/gui/app.rs`
- Test: `src/scan.rs` の `mod tests`

**Interfaces:**
- Produces: `ScanControl::pause: Option<&'a AtomicBool>`
- Produces: `pub fn wait_while_paused(cancel: Option<&AtomicBool>, pause: Option<&AtomicBool>) -> bool`(再開したら `true`、キャンセルされたら `false`)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn wait_while_paused_blocks_until_resumed() {
    let pause = AtomicBool::new(true);
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(80));
            pause.store(false, Ordering::SeqCst);
        });
        let start = std::time::Instant::now();
        assert!(wait_while_paused(Some(&cancel), Some(&pause)));
        assert!(start.elapsed() >= std::time::Duration::from_millis(50));
    });
}

#[test]
fn wait_while_paused_returns_false_when_cancelled() {
    let pause = AtomicBool::new(true);
    let cancel = AtomicBool::new(true);
    assert!(!wait_while_paused(Some(&cancel), Some(&pause)));
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib scan::tests::wait_while_paused`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装して全チェックポイントに配線する**

```rust
pub fn wait_while_paused(cancel: Option<&AtomicBool>, pause: Option<&AtomicBool>) -> bool {
    while pause.is_some_and(|token| token.load(Ordering::SeqCst)) {
        if cancelled(cancel) { return false; }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    !cancelled(cancel)
}
```

`scan_roots_with_control` の逐次ループと `scan_paths_parallel` のワーカー(ジョブ取得前)、`scan_pdq_collect_with_control` のループ先頭で、キャンセル確認の直後に呼ぶ。`ScanControl` の全リテラル(main / app / scan / pdq_scan のテスト)に `pause: None` を足す(コンパイラが列挙する)。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib scan::tests::wait_while_paused`
Expected: PASS

- [ ] **Step 5: GUI に停止/再開ボタンを足す**

`GuiApp` に `pause_flag: Option<Arc<AtomicBool>>` と `paused: bool` を足す。`start_scan` で `pause` を作って `ScanControl` に渡し、`finish_scan` で両方リセット。ツールバーの Cancel の隣に、`paused` なら「Resume」、そうでなければ「Pause」を出し、クリックでフラグとラベルを切り替える。ワーカーは各パスの切れ目(PDQ、部分一致、AI の前後)でも `wait_while_paused` を呼び、`false` ならキャンセル扱いにする。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/scan.rs src/pdq_scan.rs src/main.rs src/bin/gui/app.rs
git commit -m "feat(scan): pause and resume through ScanControl"
```

---

### Task 6: ルート別進捗

**Files:**
- Modify: `src/scan.rs`, `src/pdq_scan.rs`, `src/bin/gui/app.rs`
- Test: `src/scan.rs` の `mod tests`

**Interfaces:**
- Produces: `pub struct RootProgress { pub index: usize, pub done: usize, pub total: usize }`
- Produces: `ScanProgress::root: Option<RootProgress>`(サンプリング段のみ埋まる。他段は `None`)
- Produces(app.rs): `ScanMessage::Progress { done, total, stage, root: Option<RootProgress> }`、`GuiApp::root_progress: BTreeMap<usize, RootProgress>`
- Produces(app.rs): `pub(crate) fn root_progress_rows(ui: &mut egui::Ui, roots: &[PathBuf], progress: &BTreeMap<usize, RootProgress>)`(行は `"{name} {done}/{total}"` のラベル+小さなバー)

- [ ] **Step 1: 失敗するテストを書く**

`scan.rs`: テスト名は `root_progress_counts_each_root_separately`。2つのサブフォルダ(それぞれ2ファイルと1ファイル)を作り、`scan_roots_with_control` を `on_progress` 付きで実行して収集したレポートから、各ルートの最終 `(done, total)` が `(2,2)` と `(1,1)` になることを確認する。既存テストの `FakeSource` を再利用する。

`app.rs` の `mod tests`:

```rust
#[test]
fn kittest_renders_one_row_per_root() {
    use egui_kittest::kittest::Queryable;

    let roots = vec![PathBuf::from("videos"), PathBuf::from("backup")];
    let progress = BTreeMap::from([
        (0, RootProgress { index: 0, done: 2, total: 2 }),
        (1, RootProgress { index: 1, done: 1, total: 3 }),
    ]);
    let mut harness = egui_kittest::Harness::new_ui(|ui| {
        root_progress_rows(ui, &roots, &progress);
    });
    harness.run();
    assert!(harness.query_by_label("videos 2/2").is_some());
    assert!(harness.query_by_label("backup 1/3").is_some());
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib scan::tests::root_progress`
Expected: FAIL(`root` フィールドが無い)

- [ ] **Step 3: 実装する**

`ProgressReporter` の状態を1つの `Mutex<ProgressState { done: usize, root_done: Vec<usize> }>` にまとめ、`file_finished(&self, path: &Path)` で `path_root_index(path, roots)` を引いて該当ルートのカウンタを進め、`ScanProgress { done, total, stage, root: Some(RootProgress { index, done, total: root_totals[index] }) }` を通知する。`root_totals` は走査対象確定後に一度だけ数える。ルート外のパスは `root: None`。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib scan::tests`
Expected: PASS

- [ ] **Step 5: GUI にルート別行を足す**

`poll_scan` で `root` を `root_progress` に反映し、ツールバーの全体バーの下で `root_progress_rows` を描画する。`start_scan` / `finish_scan` でクリアする。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/scan.rs src/pdq_scan.rs src/bin/gui/app.rs
git commit -m "feat(gui): per-root scan progress"
```

---

### Task 7: グループ単位ブラックリスト(保存・比較・CLI)

**Files:**
- Modify: `src/cache.rs`, `src/group.rs`, `src/main.rs`, `src/bin/gui/app.rs`
- Test: `src/cache.rs`, `src/group.rs` の `mod tests`

**Interfaces:**
- Produces: `pub fn group_ignored(paths: &[PathBuf], ignored: &[Vec<String>]) -> bool`
- Produces: `pub fn filter_ignored_groups(groups: Vec<NearDuplicateGroup>, ignored: &[Vec<String>]) -> Vec<NearDuplicateGroup>`
- Produces: `Cache::ignore_group(&self, paths: &[String]) -> rusqlite::Result<()>`, `Cache::ignored_groups(&self) -> rusqlite::Result<Vec<Vec<String>>>`, `Cache::clear_ignored_groups(&self)`, `Cache::prune_ignored_groups(&self) -> rusqlite::Result<usize>`

- [ ] **Step 1: 失敗するテストを書く**

`group.rs`:

```rust
#[test]
fn a_group_is_ignored_only_when_one_entry_contains_all_its_paths() {
    let ignored = vec![vec!["a".to_string(), "b".to_string()]];
    assert!(group_ignored(&[PathBuf::from("a"), PathBuf::from("b")], &ignored));
    assert!(group_ignored(&[PathBuf::from("a")], &ignored));
    assert!(!group_ignored(&[PathBuf::from("a"), PathBuf::from("c")], &ignored));
    assert!(!group_ignored(&[PathBuf::from("a")], &[]));
}
```

`cache.rs`: テスト名は `ignored_groups_roundtrip_and_prune`。`ignore_group(&["b", "a"])` → `ignored_groups() == vec![vec!["a", "b"]]`。`clear_ignored_groups` で空。`prune_ignored_groups` は存在しないパスを含むエントリだけ消し、存在するものは残す(tempdir の実ファイル)。

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib group::tests::a_group_is_ignored_only cache::tests::ignored_groups`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`SCHEMA` に `CREATE TABLE IF NOT EXISTS ignored_groups(paths TEXT PRIMARY KEY);` を追加。保存時に `.sort()` した JSON 配列を入れる。`group_ignored` は各エントリについて「グループの全パスがそのエントリに含まれる」かを判定(Windows は小文字化して比較)。`filter_ignored_groups` は `retain` で同じ判定を使う。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib group::tests cache::tests`
Expected: PASS

- [ ] **Step 5: CLI と GUI に配線する**

- `main.rs`: グループ確定直後(通常比較と `--against-db` の両方)で `filter_ignored_groups(groups, &cache.ignored_groups()?)` を適用。`cache` サブコマンドに `ignored-groups <list|clear|prune>` を追加して `usage()` を更新。
- `app.rs`: `ignore_group` がペア全展開ではなく `cache.ignore_group(&paths)` を1回呼ぶよう変更。スキャン後のグループにも同じフィルタを適用。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/cache.rs src/group.rs src/main.rs src/bin/gui/app.rs
git commit -m "feat: group-level ignore list with subset matching"
```

---

### Task 8: グループブラックリスト管理 UI

**Files:**
- Modify: `src/bin/gui/app.rs`, `src/bin/gui/settings_ui.rs`
- Test: `src/bin/gui/app.rs` の `mod tests`

**Interfaces:**
- Produces(app.rs): `ignored_groups_view: Option<Vec<Vec<String>>>`, `fn refresh_ignored_groups(&mut self)`, `fn handle_ignored_groups_command(&mut self, command: IgnoredGroupsCommand)`
- Produces(app.rs): `pub(crate) fn ignored_group_summary(entry: &[String]) -> String`
- Produces(app.rs): `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub(crate) enum IgnoredGroupsCommand { None, Clear, Prune }`
- Produces(app.rs): `pub(crate) fn ignored_groups_section(ui: &mut egui::Ui, entries: &[Vec<String>]) -> IgnoredGroupsCommand`(UI と副作用を分ける)

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn ignored_group_summary_names_the_files() {
    assert_eq!(ignored_group_summary(&["a.mp4".into()]), "a.mp4");
    assert_eq!(ignored_group_summary(&["a.mp4".into(), "b.mp4".into()]), "a.mp4, b.mp4");
    assert_eq!(ignored_group_summary(&["a.mp4".into(), "b.mp4".into(), "c.mp4".into()]), "a.mp4, b.mp4, +1 more");
}

#[test]
fn kittest_clicks_the_ignored_group_buttons() {
    use egui_kittest::kittest::Queryable;

    let entries = vec![vec!["a.mp4".to_string(), "b.mp4".to_string()]];
    let command = std::cell::Cell::new(IgnoredGroupsCommand::None);
    let mut harness = egui_kittest::Harness::new_ui(|ui| {
        command.set(ignored_groups_section(ui, &entries));
    });
    harness.run();
    assert!(harness.query_by_label("a.mp4, b.mp4").is_some());
    harness.get_by_label("Clear all").click();
    harness.run();
    assert_eq!(command.get(), IgnoredGroupsCommand::Clear);
    harness.get_by_label("Prune missing").click();
    harness.run();
    assert_eq!(command.get(), IgnoredGroupsCommand::Prune);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --features gui --bin videoduplicate-gui ignored_group`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`ignored_group_summary` は先頭2件を結合し、残りがあれば `, +N more`。`ignored_groups_section(ui, entries)` は各エントリの summary をラベル表示し、「Clear all」「Prune missing」ボタンで対応する `IgnoredGroupsCommand` を返す。`GuiApp::handle_ignored_groups_command` が `clear_ignored_groups` / `prune_ignored_groups` を実行し、view を更新して `start_scan()` する。`Settings` 行「Ignored groups」を `settings_ui.rs` の Advanced セクションに追加し、`ignored_groups_section` を呼ぶ。セクションは初回表示時に `refresh_ignored_groups`(cache を開いて `ignored_groups()` を `ignored_groups_view` に保存)する。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --features gui --bin videoduplicate-gui`
Expected: PASS

- [ ] **Step 5: コミット**

```bash
git add src/bin/gui/app.rs src/bin/gui/settings_ui.rs
git commit -m "feat(gui): ignored-group manager"
```

---

### Task 9: キーパー自動選択ストラテジ

**Files:**
- Modify: `src/selection.rs`
- Test: `src/selection.rs` の `mod tests`

**Interfaces:**
- Produces: `pub struct MemberInfo { pub size: u64, pub media: MediaFacts }`
- Produces: `pub enum KeepStrategy { Best, Smallest, Oldest, Newest }`(`Serialize`, `Deserialize`, `label()` 付き)
- Produces: `pub fn auto_keepers(groups: &[NearDuplicateGroup], members: &HashMap<PathBuf, MemberInfo>, criteria: &QualityCriteria, strategy: KeepStrategy) -> Vec<Option<PathBuf>>`

- [ ] **Step 1: 失敗するテストを書く**

3メンバーのグループで、サイズ `[30, 10, 20]`、解像度 `[720p, 1080p, 480p]`、mtime `[300, 100, 200]` を用意し、`Best` → 1080p のパス、`Smallest` → サイズ10、`Oldest` → mtime 100、`Newest` → mtime 300 を返すことを確認。情報の無いパスは `None` になることも確認。

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib selection::tests::auto_keepers`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`Best` は既知メンバーだけの `facts` で `criteria.best_index` を取って元のインデックスに戻す、`Smallest` はサイズ最小、`Oldest`/`Newest` は `media.modified_millis` の最小/最大(同値はグループ順で先着)。`members` に無いパスは候補にしない(全員不明なら `None`)。`modified_millis` が `None` のメンバーは日付系では最下位。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib selection::tests`
Expected: PASS

- [ ] **Step 5: コミット**

```bash
git add src/selection.rs
git commit -m "feat(selection): keeper strategies"
```

---

### Task 10: 選択プリセット UI と自動適用

**Files:**
- Modify: `src/settings.rs`, `src/bin/gui/app.rs`, `src/bin/gui/settings_ui.rs`
- Test: `src/settings.rs`, `src/bin/gui/app.rs` の `mod tests`

**Interfaces:**
- Produces: `GuiSettings::keep_strategy: Option<KeepStrategy>`, `GuiSettings::auto_apply_keep: bool`
- Produces(app.rs): `fn member_infos(entries: &[ScannedEntry]) -> HashMap<PathBuf, MemberInfo>`, `pub(crate) fn apply_keep_strategy(&mut self, strategy: KeepStrategy)`
- Produces(app.rs): `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub(crate) enum KeepRowResponse { None, Apply }`, `pub(crate) fn keep_strategy_row(ui: &mut egui::Ui, strategy: &mut KeepStrategy, auto_apply: &mut bool) -> KeepRowResponse`

- [ ] **Step 1: 失敗するテストを書く**

`settings.rs`: 新フィールドを持つ `GuiSettings` を保存して読み直す往復テスト。旧 JSON(フィールド無し)が既定値で読めることも確認。

`app.rs` の `mod tests`:

```rust
#[test]
fn kittest_clicks_apply_and_auto_apply() {
    use egui_kittest::kittest::Queryable;

    let mut strategy = KeepStrategy::Best;
    let mut auto_apply = false;
    let mut applied = false;
    let mut harness = egui_kittest::Harness::new_ui(|ui| {
        applied = keep_strategy_row(ui, &mut strategy, &mut auto_apply) == KeepRowResponse::Apply;
    });
    harness.run();
    harness.get_by_label("Auto-apply").click();
    harness.get_by_label("Apply").click();
    harness.run();
    drop(harness);
    assert!(auto_apply);
    assert!(applied);
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib settings::tests`
Expected: FAIL(フィールドが無い)

- [ ] **Step 3: 永続化と適用ロジックを実装する**

`apply_keep_strategy`: `refresh_keeper_memo()` → `snapshot_selection()` → `member_infos(&self.entries)` と `auto_keepers(&self.groups, &infos, &criteria, strategy)` → `self.keepers` を更新 → `self.selected = select_all_but(&self.groups, self.keeper_memo.effective())` の前に `keeper_memo.invalidate()` して再解決。criteria は GUI の品質基準(`self.quality_criteria()`)を既存コードと同じ経路で取る。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib settings::tests`
Expected: PASS

- [ ] **Step 5: UI と自動適用を配線する**

ツールバーの Profile の隣で `keep_strategy_row` を描画する(`ComboBox` Best / Smallest / Oldest / Newest、`checkbox("Auto-apply", ...)`、「Apply」ボタン。`Apply` が押されたら `apply_keep_strategy` を呼ぶ)。`poll_scan` が結果を置き換えた直後に、`auto_apply_keep` かつ `keep_strategy` があれば `apply_keep_strategy` を呼ぶ(再スキャンはしない)。`persist_settings()` は既存の経路で保存する。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/settings.rs src/bin/gui/app.rs src/bin/gui/settings_ui.rs
git commit -m "feat(gui): keeper strategy presets with auto-apply"
```

---

### Task 11: 包含パターンとサイズ/深さの CLI 公開

**Files:**
- Modify: `src/config.rs`, `src/pattern.rs`, `src/scan.rs`, `src/main.rs`, `src/bin/gui/settings_ui.rs`
- Test: `src/scan.rs`, `src/pattern.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::included_patterns: Vec<String>`(既定空)
- Produces: `PatternSet::is_empty(&self) -> bool`
- Produces(CLI): `--include <pattern>`(繰り返し可), `--min-size <bytes>`, `--max-size <bytes>`, `--max-depth <n>`

- [ ] **Step 1: 失敗するテストを書く**

`pattern.rs`: `PatternSet::default().is_empty()` と `PatternSet::parse(&["*.mp4".into()]).is_empty() == false`。

`scan.rs`: テスト名は `included_patterns_keep_only_matching_files`。tempdir に `keep/a.mp4`, `keep/b.txt`, `drop/c.mp4` を置き、`Config { included_patterns: vec!["*.mp4".into()], .. }` で `walk_files` すると `a.mp4` と `c.mp4` だけ残ることを確認。さらにルートを明示ファイル `b.txt` にすると包含に関係なく残ることも確認。

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib scan::tests::included_patterns pattern::tests`
Expected: FAIL(フィールドが無い)

- [ ] **Step 3: 実装する**

`walk_roots` で `let included = PatternSet::parse(&config.included_patterns);` を作り、ファイル判定の最後(日付フィルタの後)に:

```rust
if !included.is_empty()
    && !included.is_excluded(path.strip_prefix(root).unwrap_or(&path), false)
{
    continue;
}
```

ディレクトリは包含では枝刈りしない(中のファイルが一致し得るため)。明示ファイルルートは既存コメントどおり選択フィルタをバイパスする。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib scan::tests pattern::tests`
Expected: PASS

- [ ] **Step 5: CLI と GUI に公開する**

`main.rs` の引数ループに4フラグを追加(数値は `parse::<u64>()` / `parse::<usize>()`、失敗時は `eprintln!` して `usage()`)。`usage()` を更新。`settings_ui.rs` の Filters セクションに「Included patterns」行(`excluded_patterns_row` と同じ形のテキスト編集)を追加。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test --features gui`
Expected: PASS

```bash
git add src/config.rs src/pattern.rs src/scan.rs src/main.rs src/bin/gui/settings_ui.rs
git commit -m "feat(walk): include patterns and CLI size/depth flags"
```

---

### Task 12: レポート出力フォーマット

**Files:**
- Modify: `src/report.rs`, `src/main.rs`
- Test: `src/report.rs` の `mod tests`

**Interfaces:**
- Produces: `pub enum ReportFormat { Text, Json, Csv, Fdupes, Summary }`(`parse(name: &str) -> Option<Self>`, `label()`)
- Produces: `ReportData::write_format(&self, path: &Path, format: ReportFormat) -> std::io::Result<()>`
- Produces: `ReportData::write_fdupes(&self, path: &Path) -> std::io::Result<()>`, `ReportData::write_summary(&self, path: &Path) -> std::io::Result<()>`
- Produces(CLI): `--report <path>` と `--format <text|json|csv|fdupes|summary>`

- [ ] **Step 1: 失敗するテストを書く**

`captured()` レポート(1グループ・2ファイル)に対して:
- `write_fdupes`: グループ間が空行、メンバーは1行1パス。
- `write_summary`: `groups: 1\nfiles: 2\npartial_clips: 1\nbroken: 0\n`(グループ数、メンバー総数、部分クリップ数、壊れメディア数)。
- `write_format(..., ReportFormat::Json)` が `write_json` と同じ内容。
- `ReportFormat::parse("fdupes") == Some(ReportFormat::Fdupes)`、`parse("xml") == None`。

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib report::tests`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`Text` は `[group N] best difference X%` + メンバー行(キーパーに ` (keeper)`)+末尾に件数。`Summary` は上記4行。`Fdupes` は空行区切り。`Json`/`Csv` は既存 writer に委譲。`write_format` は `match` で振り分け、親ディレクトリ作成は既存 `write_json` と同じ挙動に揃える。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib report::tests`
Expected: PASS

- [ ] **Step 5: CLI に配線する**

`--report <path>` と `--format <name>` を追加。既存の `--report-json` / `--report-csv` はそのまま残し、書き込みブロックで「report があれば `write_format`、json/csv も従来どおり」を処理する。`usage()` を更新。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/report.rs src/main.rs
git commit -m "feat(report): text/fdupes/summary output formats"
```

---

### Task 13: レポート駆動アクション(`apply`)

**Files:**
- Modify: `src/actions.rs`, `src/report.rs`, `src/main.rs`
- Test: `src/actions.rs`, `src/report.rs` の `mod tests`

**Interfaces:**
- Produces: `ReportData::near_groups(&self) -> Vec<NearDuplicateGroup>`(パス昇順、`difference` 保持)
- Produces: `pub fn plan_from_report(report: &ReportData, action: FileAction, facts: &HashMap<PathBuf, (u64, i64)>) -> ActionPlan`
- Produces(CLI): `videoduplicate apply <report.json> <quarantine|trash|delete|move-to:<dir>> [--apply]`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn report_plan_keeps_each_groups_keeper() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp4");
    let b = dir.path().join("b.mp4");
    let c = dir.path().join("c.mp4");
    for path in [&a, &b, &c] { std::fs::write(path, b"x").unwrap(); }
    let mut report = /* ReportData::capture(...) with one group [a,b,c] */;
    report.groups[0].keeper = Some(b.to_string_lossy().into_owned());
    let facts = /* metadata of a,b,c */;
    let plan = plan_from_report(&report, FileAction::Delete, &facts);
    let planned: Vec<PathBuf> = plan.actions.iter().map(|a| a.path.clone()).collect();
    assert_eq!(planned, vec![a.clone(), c.clone()]);
    // dry-run leaves them, apply deletes only the planned ones
    let dry = execute(dir.path(), &plan, true);
    assert_eq!(dry.done.len(), 2);
    assert!(a.exists() && b.exists() && c.exists());
    let applied = execute(dir.path(), &plan, false);
    assert!(applied.failed.is_empty());
    assert!(b.exists() && !a.exists() && !c.exists());
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib actions::tests::report_plan`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`report.groups` を `ReportData::near_groups()` で `NearDuplicateGroup` に変換(このヘルパ自体も `report.rs` でテストする: 2グループ・パス昇順・difference 保持)。keeper は `SessionGroup::keeper`(メンバーでなければ先頭)、選択は「各グループのキーパー以外」、保護は `report.config.originals_folders`、facts は呼び出し元が渡す。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib actions::tests`
Expected: PASS

- [ ] **Step 5: CLI サブコマンドを足す**

`main.rs` に `"apply"` アームを追加: レポートを `ReportData::read_json` で読み、facts をディスクの metadata から作り、`plan_from_report` → 既存の dry-run/apply 表示と同じ流れで `execute_in_roots`。ルートは `report.roots`、空なら `report.root`、それも空なら最初のパスの親。`parse_action` を拡張して `move-to:<dir>` を許す。`usage()` を更新。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/actions.rs src/report.rs src/main.rs
git commit -m "feat(cli): apply actions from a saved report"
```

---

### Task 14: 評価ハーネス CLI

**Files:**
- Modify: `src/eval.rs`, `src/main.rs`
- Test: `src/eval.rs` の `mod tests`

**Interfaces:**
- Consumes: `ReportData::near_groups()`(Task 13)
- Produces: `pub fn average_precision_at(ranked_relevant: &[bool], total_relevant: usize) -> f32`
- Produces: `pub fn ndcg_at_k_ideal(ranked_relevance: &[u32], k: usize, total_relevant: usize) -> f32`
- Produces: `pub struct EvalScores { pub jaccard: f32, pub average_precision: f32, pub ndcg_at_k: f32, pub detected_groups: usize, pub truth_groups: usize }`
- Produces: `pub fn evaluate(detected: &[NearDuplicateGroup], truth: &BTreeSet<BTreeSet<PathBuf>>, k: usize) -> EvalScores`
- Produces: `pub fn parse_truth(json: &str) -> Result<BTreeSet<BTreeSet<PathBuf>>, serde_json::Error>`
- Produces(CLI): `videoduplicate eval <report.json> --truth <truth.json> [--k <n>]`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn ap_counts_truth_groups_that_were_never_detected() {
    assert!((average_precision_at(&[true], 2) - 0.5).abs() < 1e-6);
    assert_eq!(average_precision_at(&[], 0), 0.0);
}

#[test]
fn ndcg_uses_the_full_truth_for_the_ideal_ranking() {
    assert!((ndcg_at_k_ideal(&[1], 10, 1) - 1.0).abs() < 1e-6);
    assert!(ndcg_at_k_ideal(&[1], 10, 2) < 0.7);
}

#[test]
fn truth_parses_as_sets_of_paths() {
    let truth = parse_truth(r#"[["b.mp4","a.mp4"],["c.mp4"]]"#).unwrap();
    assert_eq!(truth.len(), 2);
    assert!(truth.contains(&BTreeSet::from([PathBuf::from("a.mp4"), PathBuf::from("b.mp4")])));
    assert!(parse_truth("not json").is_err());
}
```

`evaluate` は合成グループで、完全一致だけが関連と数えられ、`jaccard` が既存 `jaccard` と一致することを確認する。

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib eval::tests`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`average_precision_at` は既存 `average_precision` の分母だけを `total_relevant` にする。`ndcg_at_k_ideal` は IDCG を `min(k, total_relevant)` 個の grade 1 で計算する。`evaluate` は検出グループを `difference` 昇順(同値はパス順)に並べ、真値との完全一致を関連、grade を 1/0 として両指標と Jaccard を返す。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib eval::tests`
Expected: PASS

- [ ] **Step 5: CLI に配線する**

`main.rs` に `"eval"` アームを追加: レポートを読み、`--truth` の JSON を `parse_truth` に通し、`report.near_groups()` を `evaluate(..., k.unwrap_or(10))` に渡す。結果を:

```
groups detected: {detected}, truth: {truth}
Jaccard: {:.3}
AP: {:.3}
nDCG@{k}: {:.3}
```

の形で表示。`usage()` を更新。

- [ ] **Step 6: 検証してコミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/eval.rs src/main.rs
git commit -m "feat(cli): evaluation harness command"
```

---

## この計画でやらないこと

`docs/superpowers/specs/2026-12-20-file-ops-cli-design.md` が挙げるが今回の10項目に含まれないもの: CopyTo / Rename / スマート move、CLI 進捗/ETA、対話式 prune、シェル補完、`equal`/`hash` 単体コマンド、replication の一級モード化。チャンク単位のハッシュキャッシュ(fclones 型)も、フレーム指紋中心のこのツールでは利得が小さいので見送る。
