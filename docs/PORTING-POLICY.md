# VDF → Rust 移植方針

参照元: `JamesBond000000-0/videoduplicatefinder` (C#/.NET, VDF 4.1.x)
結論: **Rustでフル移植可能。Core+CLIから始め、GUI/Webは後回し。**

> プライバシー制約: 重複検出の実動画テストは `samples/` のサンプル動画のみで行う。リポジトリ外の個人動画は絶対に使わない。

---

## 1. C#版の全体像(解析結果)

| 領域 | 規模 | 要点 |
|---|---|---|
| VDF.Core | 75 files / 14.5k lines | 走査・照合・DB・FFmpeg連携の中核 |
| VDF.GUI | 113 files / 16k lines | Avalonia製デスクトップUI |
| VDF.CLI | 12 files / 1.2k lines | headless実行 |
| VDF.Web | 13 files / 1.5k lines | リモート/NAS向けWeb UI |
| テスト | 22k lines | Core.Testsが仕様書として使える |

**走査パイプライン**
1. フォルダ走査(`FileUtils.GetFilesRecursive`、ブラックリスト/除外対応)
2. キャッシュ照合(`ScannedFiles.db` = MemoryPackバイナリ、パスがキー、size→mtime→OsHashの順で無効化判定、移動ファイルは再リンク)
3. ffprobeでメタ情報取得
4. 動画ごとにN箇所(既定`ThumbnailCount=1`、位置は`(i+1)/(n+1)`)をFFmpegで**32×32グレー**に縮小(バイキュービック)
5. 64bit pHash(32×32のDCT低周波8×8、中央値しきい値、LSBファースト)を計算・キャッシュ
6. ペア比較: 再生時間±20% → グレー平均差分(既定96%)と/またはpHashハミング(しきい値2bit、60%一致で合格)
7. グループ化: 代表同士の再比較でマージを検証 → デイジーチェーン分割(過半数ルールで枝分かれ排除)
8. 追加パス(任意): 音声指紋による部分クリップ検出、DINOv2(int8 ONNX)によるAI照合

**FFmpeg連携**: CLIプロセスが既定。ネイティブバインディングはオプトイン(既定false)。ffprobeは常にCLI必須。Windowsではネイティブ経路のクラッシュがプロセス全体を巻き込むため、CLIが安全。

**DBの実像**: SQLiteではなくMemoryPackの単一バイナリ。保存は毎回全書き換え+`File.Move`。GUI/CLI/Web間のプロセス間ロックは無い(最終書き込み勝ち)。

---

## 2. 移植スコープ

**今回のRust版(対象)**
- Coreの走査・照合ロジック
- headless CLI
- 画像ファイル(1フレームとして動画と同じ比較に流す。EXIF撮影日時は未対応)

**対象外(初期)**
- GUI(Avalonia相当)・Web UI・Docker
- 画像のEXIFメタデータ比較
- 言語サービス、旧DB(protobuf)読込、プレビュー生成

**将来オプション**
- 部分クリップ検出(音声)、AI照合(ONNX)、ネイティブFFmpegバックエンド

---

## 3. 維持 / 変更 / 廃止

### 維持する(C#版と同じ挙動を再現)
- サンプル位置 `(i+1)/(n+1)`、32×32グレー、`scale=32:32:flags=bicubic,format=gray`
- 再生時間プリフィルタ(既定±20%)
- グレー比較(平均 |a−b|/256)とpHash比較(64bit、クォーラム60%)、両方式は「どちらか一致」も選択可
- ダークフレーム除外(黒画素80%超は除外)
- キャッシュ検証: パスキー、size→タイムスタンプ→コンテンツハッシュ、32×32フレーム検証、サムネイル数はキャッシュ互換性の一部
- 代表検証 + デイジーチェーン分割
- 音声指紋(11025Hz→4096FFT→12次元クロマ→32bit語/秒)とスライディング窓ハミング比較

### 変更する(より良い設計に置き換え)
| C# | Rust |
|---|---|
| MemoryPack全体書き換えDB | **SQLite (rusqlite, WAL)**。増分書き込み・クラッシュ安全性・複数フロントエンド対応 |
| ロック内で順序依存のグループマージ | ペアを並列収集 → 決定的にグルーピング(代表検証は維持) |
| グローバル可変`Settings` | 不変の`Config`構造体 |
| 手書き`Utf8JsonReader` | `serde_json` |
| 文字列パス+Windows限定比較 | `OsString`ベース、Windowsはケースフォールドキー |
| 読み込みと比較の暗黙の並列度 | rayonの明示的な2プール(メディア読込 / CPU照合) |

### 廃止する(初期リリースでは移植しない)
- MemoryPack形式・旧protobuf DBの読み書き(新DBを使う)
- `Threshhold`など使われていない旧設定
- GUI/Web固有のコード

---

## 4. Rustアーキテクチャ

現状は単一パッケージ(`videoduplicate`: lib + bin)。2つ目のフロントエンドが必要になった時点でworkspace化する(`crates/vd-core`, `crates/vd-cli`, ...)。

```
src/lib.rs          モジュール宣言と公開API
├─ walker           walkdir、拡張子フィルタ、除外・リパースポイント
├─ probe            ffprobe JSON → MediaInfo
├─ sample           FfmpegBackend trait
│                    ├─ CliBackend (ffmpeg/ffprobeプロセス)  [既定]
│                    └─ NativeBackend (ffmpeg-next)          [feature]
├─ fingerprint      32×32グレー保存、pHash(自前DCT)
├─ compare          時間プリフィルタ、グレー差分、ハミング
├─ group            ペア→グループ、代表検証、デイジーチェーン分割
├─ cache            SQLite永続化、再リンク、rescan
└─ config           Config構造体とデフォルト値
```

**FFmpeg方針**: CLI側が既定(C#版と同じ理由: Windowsの安定性・DLL配布不要)。ffprobeは常にCLI。ネイティブは`--features native-ffmpeg`で後から。

---

## 5. クレート選定

| 用途 | クレート |
|---|---|
| ファイル走査 | `walkdir`(`follow_links(false)`) |
| コンテンツハッシュ | `blake3` |
| 並列処理 | `rayon` |
| キャッシュDB | `rusqlite`(bundled, WAL) |
| JSON / 設定 | `serde`, `serde_json`, `toml` |
| CLI | `clap` |
| 進捗 | `indicatif` |
| エラー | `anyhow`, `thiserror` |
| 音声指紋(将来) | `rustfft` + 自前クロマ(既存の`symphonia`) |
| AI照合(将来) | `ort` + `ndarray` |
| サムネイル(将来) | `image` |
| ゴミ箱移動(将来) | Windows `IFileOperation`(windows crate) |

---

## 6. データモデル(SQLite)

```sql
CREATE TABLE meta(key TEXT PRIMARY KEY, value INTEGER);  -- schema_version 等
CREATE TABLE files(
  path TEXT PRIMARY KEY,          -- WindowsはNOCASEインデックス
  folder TEXT NOT NULL,
  size INTEGER NOT NULL,
  ctime_ticks INTEGER,
  mtime_ticks INTEGER,
  flags INTEGER NOT NULL,
  content_hash TEXT,
  media_info BLOB
);
CREATE INDEX files_by_size ON files(size);
CREATE INDEX files_by_hash ON files(content_hash);
CREATE TABLE samples(
  path TEXT NOT NULL,
  position REAL NOT NULL,
  gray BLOB,                      -- 32×32 = 1024 bytes
  phash INTEGER,
  PRIMARY KEY(path, position)
);
```

rescan意味論はC#版を踏襲: ウォーク時は size → タイムスタンプ → コンテンツハッシュの順に判定し、一致すれば解析結果を再利用。`scan`(ウォーク+解析)と`compare`(キャッシュのみ)を分離。

---

## 7. フェーズ計画

| Phase | 内容 | 状態 |
|---|---|---|
| 1 | 完全重複(サイズ→ハッシュ)`cargo run -- samples` | ✅ 完了 |
| 2 | 類似検出v1: サンプル位置、グレー差分、pHash、時間プリフィルタ、グループ化+デイジーチェーン分割 | ✅ 完了 |
| 3 | FFmpegサンプリング(CLI) + キャッシュDB + rescan | ✅ 完了 |
| 4 | 部分クリップ検出(音声指紋+視覚確認) | ✅ 完了 |
| 5 | AI照合(ONNX、feature-gated) | ✅ 完了(通常スキャンへのAI併用配線のみ未接続) |
| 6 | GUI(egui)+ 隔離フォルダへの移動 | ✅ 完了(eguiはコンパイル検証、コアはヘッドレステスト) |

---

## 8. テスト戦略

- **実動画テストは`samples/`のみ**。それ以外の動画は使わない。
- 純ロジック(pHash、ハミング、スライディング窓、デイジーチェーン分割、グループ化)はC#の`VDF.Core.Tests`からメディア不要のケースを移植して仕様として使う。
- pHashは`image_hasher`を使わず自前実装(ビット互換性のため)し、既知ベクトルでテストする。
- TDD: 失敗テスト → 実装 → 全テストGREENを維持。

---

## 9. ライセンス

参照元は **AGPL-3.0**。RustポートもAGPL-3.0を継承する(コードを移植する以上、これは必須)。Web UIを出す場合はAGPLのネットワーク条項に注意。

---

## 10. 未決事項

- 画像ファイル対応をいつ入れるか
- AI照合(モデル ~100MB ダウンロード)を入れるか
- GUIをeframe/eguiにするかTauri(C#版Web UI相当)にするか
