use std::path::PathBuf;
use std::process::ExitCode;

use videoduplicate::cache::Cache;
use videoduplicate::config::Config;
use videoduplicate::exact::find_duplicates;
use videoduplicate::replication::replication_report;
use videoduplicate::sample::CliFfmpeg;
use videoduplicate::scan::{compare_entries, find_partial_clips, scan};
use videoduplicate::session::SessionData;

fn usage() -> ! {
    eprintln!(
        "usage: videoduplicate <exact|scan|compare|find> <folder> [options]\n\
         \n\
         commands:\n\
           exact    byte-identical duplicates only\n\
           scan     probe + sample media and fill the cache\n\
           compare  group cached entries by similarity\n\
           find     scan, then compare\n\
         \n\
         options:\n\
           --db <path>        cache database (default: videoduplicate.db)\n\
           --percent <n>      similarity threshold (default: 96)\n\
           --thumbnails <n>   samples per video (default: 1)\n\
           --phash            compare by perceptual hash instead of grayscale\n\
           --combined         accept grayscale OR perceptual hash matches\n\
           --no-images        skip image files\n\
           --partial          enable partial-clip detection (audio fingerprint)\n\
           --no-visual-confirm  skip visual confirmation of partial clips\n\
           --ai-partial       enable AI dense partial detection (needs --features onnx)\n\
           --ai-model <path>  ONNX model (default: models/dinov2-small-int8.onnx)\n\
           --save-session <path>  write the results as a restorable JSON session\n\
           --keep <n>         report over/under-replicated groups at n copies\n\
         \n\
         videoduplicate show-session <file.json>   print a saved session\n\
         videoduplicate pdq <folder>               near-duplicates via 256-bit PDQ hashes (not cached)\n\
         videoduplicate cache <prune|clear|vacuum> [--db <path>]   maintain the cache database"
    );
    std::process::exit(2);
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| usage());
    let root = PathBuf::from(args.next().unwrap_or_else(|| usage()));

    let mut db = PathBuf::from("videoduplicate.db");
    let mut ai_model = PathBuf::from("models/dinov2-small-int8.onnx");
    let mut save_session: Option<PathBuf> = None;
    let mut keep: Option<usize> = None;
    let mut config = Config::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => db = args.next().unwrap_or_else(|| usage()).into(),
            "--percent" => {
                config.percent = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--thumbnails" => {
                config.thumbnail_count = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--phash" => config.use_phashing = true,
            "--combined" => config.combine_grayscale_and_phash = true,
            "--no-images" => config.include_images = false,
            "--partial" => config.enable_partial_clip_detection = true,
            "--no-visual-confirm" => config.partial_clip_require_visual_match = false,
            "--ai-partial" => config.enable_ai_partial_detection = true,
            "--ai-model" => ai_model = args.next().unwrap_or_else(|| usage()).into(),
            "--save-session" => save_session = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--keep" => {
                keep = Some(
                    args.next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            other => {
                eprintln!("unknown option: {other}");
                usage();
            }
        }
    }

    match command.as_str() {
        "exact" => {
            match find_duplicates(&root) {
                Ok(groups) if groups.is_empty() => {
                    println!("No exact duplicates found in {}", root.display());
                }
                Ok(groups) => {
                    println!("{} exact duplicate group(s) in {}:", groups.len(), root.display());
                    for group in groups {
                        println!("\n[{}]", &group.hash[..12]);
                        for file in &group.files {
                            println!("  {}", file.display());
                        }
                    }
                }
                Err(err) => {
                    eprintln!("Error scanning {}: {err}", root.display());
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "show-session" => {
            match SessionData::load(&root) {
                Ok(session) => {
                    println!(
                        "Session for {} ({} entries, {} groups)",
                        session.root,
                        session.entries.len(),
                        session.groups.len()
                    );
                    for (index, group) in session.groups().iter().enumerate() {
                        println!(
                            "\n[group {}] difference {:.2}%",
                            index + 1,
                            group.difference * 100.0
                        );
                        for path in &group.paths {
                            println!("  {}", path.display());
                        }
                    }
                }
                Err(err) => {
                    eprintln!("Cannot load session {}: {err}", root.display());
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "pdq" => {
            let source = CliFfmpeg::default();
            let mut cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            match videoduplicate::pdq_scan::scan_pdq_collect(&root, &config, &mut cache, &source) {
                Ok(outcome) => {
                    for (path, message) in &outcome.errors {
                        eprintln!("warning: PDQ scan skipped {}: {message}", path.display());
                    }
                    let entries = outcome.entries;
                    let groups = videoduplicate::pdq_scan::compare_pdq_entries(&entries, &config);
                    println!("{} media file(s) analyzed with PDQ", entries.len());
                    if groups.is_empty() {
                        println!("No PDQ near-duplicates found in {}", root.display());
                    } else {
                        println!(
                            "{} PDQ near-duplicate group(s) in {}:",
                            groups.len(),
                            root.display()
                        );
                        for (index, group) in groups.iter().enumerate() {
                            println!(
                                "\n[group {}] best difference {:.2}%",
                                index + 1,
                                group.difference * 100.0
                            );
                            for path in &group.paths {
                                println!("  {}", path.display());
                            }
                        }
                    }
                }
                Err(err) => {
                    eprintln!("PDQ scan error: {err:#}");
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "cache" => {
            let cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            let action = root.to_string_lossy();
            let result = match action.as_ref() {
                "prune" => cache.prune_missing().map(|removed| {
                    println!("Removed {removed} stale entries");
                }),
                "clear" => cache.clear().map(|()| println!("Cleared the cache")),
                "vacuum" => cache.vacuum().map(|()| println!("Vacuumed the cache")),
                other => {
                    eprintln!("unknown cache command: {other}");
                    usage();
                }
            };
            if let Err(err) = result {
                eprintln!("Cache {action} failed for {}: {err}", db.display());
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        "scan" | "compare" | "find" => {
            let mut cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            let source = CliFfmpeg::default();
            let outcome = match scan(&root, &config, &mut cache, &source) {
                Ok(outcome) => outcome,
                Err(err) => {
                    eprintln!("Error scanning {}: {err:#}", root.display());
                    return ExitCode::FAILURE;
                }
            };
            for (path, error) in &outcome.errors {
                eprintln!("warning: skipped {}: {error}", path.display());
            }
            println!(
                "{} media file(s) analyzed in {}",
                outcome.entries.len(),
                root.display()
            );
            if command != "scan" {
                let groups = compare_entries(&outcome.entries, &config);
                let partial_groups = if config.enable_partial_clip_detection {
                    find_partial_clips(&outcome.entries, &config, &source)
                } else {
                    Vec::new()
                };
                if groups.is_empty() {
                    println!("No near-duplicates found in {}", root.display());
                } else {
                    println!("{} near-duplicate group(s) in {}:", groups.len(), root.display());
                    for (index, group) in groups.iter().enumerate() {
                        println!(
                            "\n[group {}] best difference {:.2}%",
                            index + 1,
                            group.difference * 100.0
                        );
                        for path in &group.paths {
                            println!("  {}", path.display());
                        }
                    }
                }
                if config.enable_partial_clip_detection {
                    if partial_groups.is_empty() {
                        println!("\nNo partial clips found in {}", root.display());
                    } else {
                        println!("\n{} partial clip group(s):", partial_groups.len());
                        for group in &partial_groups {
                            println!("\n[source] {}", group.source.display());
                            for clip in &group.clips {
                                println!(
                                    "  {}  offset {:.0}s  similarity {:.1}%",
                                    clip.path.display(),
                                    clip.offset_seconds,
                                    clip.similarity * 100.0
                                );
                            }
                        }
                    }
                }
                if config.enable_ai_partial_detection {
                    #[cfg(feature = "onnx")]
                    {
                        match videoduplicate::ai_onnx::OnnxEmbedder::new(&ai_model) {
                            Ok(mut embedder) => {
                                match videoduplicate::ai_onnx::find_ai_partial_clips(
                                    &outcome.entries,
                                    &config,
                                    &source,
                                    &mut embedder,
                                ) {
                                    Ok(groups) if groups.is_empty() => {
                                        println!("\nNo AI partial clips found in {}", root.display())
                                    }
                                    Ok(groups) => {
                                        println!("\n{} AI partial clip group(s):", groups.len());
                                        for group in &groups {
                                            println!("\n[AI source] {}", group.source.display());
                                            for clip in &group.clips {
                                                println!(
                                                    "  {}  offset {:.0}s  similarity {:.1}%",
                                                    clip.path.display(),
                                                    clip.offset_seconds,
                                                    clip.similarity * 100.0
                                                );
                                            }
                                        }
                                    }
                                    Err(err) => eprintln!("AI partial detection failed: {err:#}"),
                                }
                            }
                            Err(err) => eprintln!(
                                "Cannot load AI model {}: {err:#}",
                                ai_model.display()
                            ),
                        }
                    }
                    #[cfg(not(feature = "onnx"))]
                    eprintln!(
                        "AI partial detection requires building with --features onnx (model would be {})",
                        ai_model.display()
                    );
                }
                if let Some(path) = &save_session {
                    let session =
                        SessionData::capture(&root, &outcome.entries, &groups, &partial_groups);
                    match session.save(path) {
                        Ok(()) => println!("\nSession saved to {}", path.display()),
                        Err(err) => eprintln!("Cannot save session: {err}"),
                    }
                }
                if let Some(keep) = keep {
                    let entry_paths: Vec<PathBuf> =
                        outcome.entries.iter().map(|entry| entry.path.clone()).collect();
                    let report = replication_report(&entry_paths, &groups, keep);
                    println!(
                        "\nReplication (keep {keep}): {} extra copy(ies), {} under-replicated group(s), {} unique file(s)",
                        report.extra_copies.len(),
                        report.under_replicated.len(),
                        report.unique.len()
                    );
                    for path in &report.extra_copies {
                        println!("  extra: {}", path.display());
                    }
                }
            }
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
