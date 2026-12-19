# Minor残課題 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 最終レビューで残ったMinorのうち、キャッシュID・CLI注記・Profile保持・lint詳細度・junction検出・ペアループ効率を直す。

**Architecture:** `src/` の純ロジックを小さく直し、GUIは `Profile::apply` の保持則だけ。新規モジュールは無い。各タスクは独立にテスト緑にできる。

**Tech Stack:** Rust edition 2024, eframe/egui 0.38, SQLite, ffmpeg CLI。

**Spec:** `docs/superpowers/specs/2026-12-18-detection-algorithms-design.md`(決定事項と最終レビューのMinor)

## Global Constraints

- 追加依存なし。`Config` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ。
- `cargo test` と `cargo test --features gui` が各タスクの終わりに緑。
- 実メディアのテストは生成コーパスのみ・隔離フォルダのみ(`tests/common`)。
- 競合ツールのコードをコピーしない。

## Review Focus

1. **モデル仕様の変更** → 埋め込みキャッシュの `model_id` が変わり、古い埋め込みを再利用しない
2. **Profile切替** → 比較と無関係な設定(壊れたメディア検証・AI類似・解像度・ハッシュ幅・プリセット)が消えない
3. **壊れた junction** → 管理者権限なしのテスト手順で検出され、作れない環境ではスキップする
4. **LintItem の後方互換** → 新フィールド追加で既存リテラル・CLI表示が壊れない
5. **ペアループのメモ化** → 出力グループがリファクタ前と完全に一致する

---

### Task A: 指紋キャッシュID・PDQ注記・Profile保持

**Files:**
- Modify: `src/ai_onnx.rs`(`model_id`)
- Modify: `src/main.rs`(`pdq` アームの注記)
- Modify: `src/bin/gui/app.rs`(`Profile::apply`)
- Test: 各ファイルの `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `pub fn model_id_for(stem: &str, spec: &AiModelSpec) -> String`(`<stem>-<8 hex>`。ハッシュは `serde_json::to_string(spec)` の blake3 先頭8桁)
  - `OnnxEmbedder::model_id(&self) -> String` は `model_id_for(file_stem, &self.spec)` を返す
  - `fn ai_not_used_note(config: &Config) -> Option<&'static str>`(main.rs。`fingerprint == PDQ && enable_ai_similarity` のとき `Some("AI similarity is not used with the PDQ fingerprint")`)
  - `Profile::apply` は `use_phashing` / `combine_grayscale_and_phash` / `enable_partial_clip_detection` / `fingerprint` の4つだけを書き換える

- [ ] **Step 1: 失敗するテストを書く**

`src/ai_onnx.rs`(`#[cfg(feature = "onnx")]` の tests):

```rust
#[test]
fn model_id_changes_with_the_spec() {
    let base = AiModelSpec::default();
    let changed = AiModelSpec { mean: [0.5, 0.5, 0.5], ..AiModelSpec::default() };
    assert_ne!(model_id_for("dinov2", &base), model_id_for("dinov2", &changed));
    assert_eq!(model_id_for("dinov2", &base), model_id_for("dinov2", &AiModelSpec::default()));
    assert!(model_id_for("dinov2", &base).starts_with("dinov2-"));
}
```

`src/main.rs`:

```rust
#[test]
fn ai_note_is_shown_only_for_pdq_with_ai() {
    let pdq_ai = Config { fingerprint: FingerprintKind::PDQ, enable_ai_similarity: true, ..Config::default() };
    assert_eq!(ai_not_used_note(&pdq_ai), Some("AI similarity is not used with the PDQ fingerprint"));
    let pdq = Config { fingerprint: FingerprintKind::PDQ, ..Config::default() };
    assert_eq!(ai_not_used_note(&pdq), None);
    let ai = Config { enable_ai_similarity: true, ..Config::default() };
    assert_eq!(ai_not_used_note(&ai), None);
}
```

`src/bin/gui/app.rs` の tests(既存 `profile_switch_preserves_orthogonal_settings` を拡張):

```rust
#[test]
fn profile_switch_keeps_non_comparison_settings() {
    let mut config = Config {
        verify_media_decode: true,
        enable_ai_similarity: true,
        comparison_side: 16,
        hash_side: 16,
        tolerance_preset: Some(TolerancePreset::Strict),
        ..Config::default()
    };
    Profile::PartialClips.apply(&mut config);
    assert!(config.enable_partial_clip_detection);
    assert!(config.verify_media_decode);
    assert!(config.enable_ai_similarity);
    assert_eq!(config.comparison_side, 16);
    assert_eq!(config.hash_side, 16);
    assert_eq!(config.tolerance_preset, Some(TolerancePreset::Strict));
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test ai_onnx:: ; cargo test --bin videoduplicate ai_note ; cargo test --features gui profile_switch`
Expected: FAIL(`model_id_for` 未定義、`ai_not_used_note` 未定義、保持されない設定がある)

- [ ] **Step 3: 実装する**

- `ai_onnx.rs`: `model_id_for` を追加し、`model_id()` をそれに委譲する(`spec` を `OnnxEmbedder` のフィールドに保存していることを確認。無ければ保存する)。
- `main.rs`: `pdq` アームの先頭で `if let Some(note) = ai_not_used_note(&config) { println!("{note}"); }`。
- `app.rs`: `apply` を「現在の `Config` を複製 → 4フィールドだけ設定」に変える(参照フォルダ等の退避は不要になる)。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test` と `cargo test --features gui`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/ai_onnx.rs src/main.rs src/bin/gui/app.rs
git commit -m "fix: hash the full model spec into the cache id, note PDQ+AI, preserve non-comparison settings on profile switch"
```

---

### Task B: LintItem の詳細・junction 検出・ペアループのメモ化

**Files:**
- Modify: `src/lint.rs`, `src/main.rs`(lint の表示)
- Modify: `src/name.rs`, `src/music.rs`(ペアループ)
- Test: 各ファイルの `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `LintItem { pub kind: LintKind, pub path: PathBuf, pub detail: String }`
  - `detail` の値: `EmptyFile` → `"0 bytes"`、`EmptyDir` → `"no entries"`、`BrokenSymlink` → `"target: <read_link の表示(読めなければ 'unreadable')>"`、`NonStrippedBinary` → セクション名(例 `".symtab"`)、`BadUidGid` → `"uid <n> gid <n>"`。
  - `find_name_duplicates` と `find_music_duplicates` は、パスごとの正規化/トークン/指紋を1回だけ計算し、ペアスコアを `HashMap<(usize, usize), Option<f32>>` でメモ化する(出力は不変)。

- [ ] **Step 1: 失敗するテストを書く**

`src/lint.rs`:

```rust
#[test]
fn lint_items_carry_a_detail() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("empty.txt"), b"").unwrap();
    let items = lint(dir.path(), &LintConfig::default());
    let empty = items.iter().find(|i| i.kind == LintKind::EmptyFile).unwrap();
    assert_eq!(empty.detail, "0 bytes");
}

#[cfg(windows)]
#[test]
fn dangling_junction_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let link = dir.path().join("link");
    std::fs::create_dir(&target).unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .status()
        .unwrap();
    if !status.success() {
        eprintln!("cannot create a junction here - skipping");
        return;
    }
    std::fs::remove_dir(&target).unwrap();
    let items = lint(dir.path(), &LintConfig::default());
    assert!(items.iter().any(|i| i.kind == LintKind::BrokenSymlink && i.path == link));
}
```

`src/name.rs`(メモ化で結果が変わらないことを固定):

```rust
#[test]
fn duplicate_scan_is_unchanged_by_precomputation() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("My Movie 2020.mp4"), vec![0u8; 100]).unwrap();
    std::fs::write(dir.path().join("2020 My Movie.mp4"), vec![0u8; 100]).unwrap();
    std::fs::write(dir.path().join("Other.mp4"), vec![0u8; 100]).unwrap();
    let groups = find_name_duplicates(dir.path(), &Config::default());
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].paths.len(), 2);
}
```

`src/music.rs`: `pair_is_similar` を直接テスト(内容モードで同一指紋は一致・無関係は不一致)。メモ化は出力不変のため既存の統合テストで担保する。

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test lint:: name:: music::`
Expected: FAIL(`detail` 未定義、junction 未検出)

- [ ] **Step 3: 実装する**

- `lint.rs`: `LintItem` に `detail` を足し、各判定で値を埋める。壊れたリンク判定は「`file_type().is_symlink()` または(`#[cfg(windows)]` `file_attributes() & 0x400 != 0`)かつ `fs::metadata(path).is_err()`」に拡張する(junction はディレクトリ扱いで reparse point になるため)。既存の全 `LintItem` リテラルに `detail` を足す。
- `main.rs`: lint の一覧行に `detail` を併記する(`path - detail (Kind)`)。
- `name.rs`: パス列の「正規化名+トークン集合」を先に `Vec<(String, Vec<String>)>` に作り、ペアループではそれを使う。
- `music.rs`: `MusicEntry` ごとのタグ文字列比較と指紋スライスを事前に整え、`pair_is_similar` の結果を `HashMap<(usize, usize), Option<f32>>` にメモ化して `connected_components` と `daisy_chain_split` で共用する。

- [ ] **Step 4: テストが通ることを確認する**

Run: `cargo test`
Expected: PASS(既存の name/music テストも同一結果)

- [ ] **Step 5: Commit**

```bash
git add src/lint.rs src/main.rs src/name.rs src/music.rs
git commit -m "fix(lint): item details and dangling junction detection; perf: memoize name and music pair scores"
```

---

## Self-Review

**1. Spec coverage:** 最終レビューのMinor 7件のうち、force hardlink UI と hash_side UI は波4(GUI設定全項目)に送る。残り(model_id, Profile保持, junction, ペアループ, pdq注記, LintItem.detail)は Task A/B で覆う。

**2. Step scan:** 各テストは名前と断言を持ち、各実装ステップは具体的な挙動を固定している。TBD はない。

**3. Type consistency:** `model_id_for`(T-A)、`ai_not_used_note`(T-A)、`LintItem.detail`(T-B)を後続ステップで同じ名前で使う。

**4. Review Focus:** モデル仕様変更=A の `model_id_changes_with_the_spec`、Profile保持=A の新テスト、junction=B の Windows テスト、LintItem互換=B の detail テスト+既存リテラル更新、ペアループ=B の出力不変テストで固定。

**5. Proportion:** 2タスク・各5ステップで、実装本体は書かずシグネチャと断言に留めている。
