# Phase 2–3 作業計画

方針: `docs/PORTING-POLICY.md` に従う。TDD(失敗テスト→実装→GREEN)。実動画テストは `samples/` のみ。

## Phase 2: 類似検出 v1(純ロジック)✅

- [x] `fingerprint`: サンプル位置(浮動小数の累積)、グレー差分、マスク付き差分、暗フレーム判定
- [x] `fingerprint::phash`: 32×32 → 64bit pHash(C#版と同一の2パスDCT・同一ビット順)
- [x] `config`: 既定値と再生時間許容差
- [x] `compare`: グレー比較 / pHash比較(クォーラム) / 併用モード
- [x] `group`: ペア → 連結成分 → デイジーチェーン分割(過半数プルーニング)
- [x] パリティテスト(VDF.Core.Tests の仕様を移植)

## Phase 3: FFmpegサンプリング + SQLiteキャッシュ + rescan ✅

- [x] `probe`: ffprobe JSON → MediaInfo(serde)
- [x] `sample`: FFmpeg CLIで32×32グレーフレーム抽出(バックエンドtrait)
- [x] `cache`: SQLite(rusqlite)の files/samples テーブル
- [x] `cache`: 無効化判定 size → mtime → コンテンツハッシュ、再リンク
- [x] `scan`: ウォーク → probe → sample → cache 保存
- [x] `compare`: キャッシュから類似グループ出力
- [x] CLI: `exact` / `scan` / `compare` / `find` サブコマンド
- [x] 統合テスト(samplesのみ)+ 実データ実行

## Phase 4: 部分クリップ検出 ✅

- [x] `audio`: Chromaprint風パイプライン(radix-2 FFT / クロマ / 5タップFIR / L2正規化 / 32bit語 / 秒単位の多数決)
- [x] `partial`: スライディング窓ハミング比較、クリップ割り当て、視覚確認
- [x] `scan`/CLI統合(`--partial`)、SQLiteに音声指紋列を追加
- [x] 統合テスト(samplesのみ: subclip / long_clip を検出)

## Phase 5: AI照合 ✅

- [x] `ai`: int8量子化、コサイン類似度、符号シグネチャ、符号LSH bound、密フレームのオフセット整合照合、位置平均の類似度
- [x] `onnx` feature: `ort` + DINOv2-small ONNX(224×224 RGB → 384次元埋め込み)
- [x] 密キーフレームRGBサンプリング(ffmpeg)、暗フレーム・重複フレームの除外
- [x] 統合テスト: 実ONNXモデルで long_clip → long_original を検出
- [ ] 通常類似スキャンへのAI併用配線(類似度ロジックは実装・テスト済み、パイプライン未接続)

モデルは `models/dinov2-small-int8.onnx`(同梱しない。Xenova/dinov2-small の `onnx/model_quantized.onnx`)。

## Phase 6: GUI(egui)+ 隔離移動 ✅

- [x] `quarantine`: `<root>/.duplicates/` への安全な移動(ルート外パス拒否、名前衝突の連番、二重隔離拒否)
- [x] `scan`: 隠しドットディレクトリ(隔離フォルダ)を走査対象から除外
- [x] `videoduplicate-gui`(eframe/egui): フォルダ入力、バックグラウンドスキャン、グループ表示、選択チェックボックス、隔離移動、部分クリップ表示
- [x] GUIは `--features gui` でコンパイル検証済み(この環境ではウィンドウ操作は検証不可)
- 起動: `cargo run --features gui --bin videoduplicate-gui -- <folder>`

## 完了結果

- `cargo test`: 142ユニット + 3統合テスト 全GREEN
- `cargo test --features onnx`: AI部分一致テストを含めてGREEN(モデルがある場合)
- `cargo run -- find samples` の結果:
  - 類似グループ1件: `exact_copy.mp4` / `original.mp4` / `reencoded.mp4` / `resized.mp4`
  - `unrelated.mp4` は非検出、`subclip.mp4` は再生時間ゲート(10s vs 4s)で除外
- `--partial`: `subclip.mp4`(offset約4s)と `long_clip.mp4` を部分クリップとして検出
- 画像は1フレームとして動画と同じ比較に流す(`--no-images` で無効化)
