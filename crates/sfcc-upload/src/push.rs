use crate::guard::{self, Overwrite};
use crate::logging::{self, Change};
use crate::manifest::{Entry, Manifest, hash_file, manifest_path};
use crate::scan::{Ignore, LocalFile, cartridge_directories, scan};
use crate::webdav::{Availability, Dav, Ready, Rejected};
use anyhow::{Context, Result, bail};
use futures::stream::{self, StreamExt};
use indicatif::{ProgressBar, ProgressStyle};
use sfcc_core::config::Config;
use sfcc_core::state::upload::Conflict;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

const CHUNK_BYTES: u64 = 24 * 1024 * 1024;
const CHUNK_FILES: usize = 400;
const INLINE_PUT_FILES: usize = 8;
const INLINE_PUT_BYTES: u64 = 2 * 1024 * 1024;
const COMPRESSION_LEVEL: i64 = 1;
const PATIENCE: Duration = Duration::from_secs(600);

pub struct Ctx {
    pub config: Config,
    pub dav: Dav,
    pub ignore: Ignore,
    pub manifest_path: PathBuf,
    pub jobs: usize,
    /// Set only by the watcher, to reload storefront tabs after an upload.
    pub browser: Option<crate::reload::Browser>,
}

impl Ctx {
    pub fn new(config: Config, jobs: usize) -> Result<Ctx> {
        let dav = Dav::new(&config)?;
        let ignore = Ignore::load(&config);
        let manifest_path = manifest_path(&config);
        Ok(Ctx {
            config,
            dav,
            ignore,
            manifest_path,
            jobs,
            browser: None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PushOptions {
    pub full: bool,
    pub dry_run: bool,
    pub show_progress: bool,
    pub overwrite: Overwrite,
    /// Verify every file against the sandbox, not just whole cartridge folders.
    pub deep: bool,
}

#[derive(Debug, Default)]
pub struct Stats {
    pub uploaded: usize,
    pub deleted: usize,
    pub bytes: u64,
    pub elapsed: Duration,
    pub held: Vec<Conflict>,
    /// What reached the sandbox this push: a watcher clears these from what it was holding.
    pub sent: Vec<String>,
}

pub async fn push(ctx: &Ctx, options: PushOptions) -> Result<Stats> {
    let mut manifest = Manifest::load(&ctx.manifest_path);
    push_with(ctx, &mut manifest, options).await
}

/// Against a manifest already in memory, such as the watcher's.
pub async fn push_with(ctx: &Ctx, manifest: &mut Manifest, options: PushOptions) -> Result<Stats> {
    let started = Instant::now();
    if options.full {
        let checkout = manifest.cartridges.take();
        *manifest = Manifest {
            cartridges: checkout,
            ..Manifest::default()
        };
    }
    let files = scan(&ctx.config, &ctx.ignore)?;

    // Before the delta, reconcile against the sandbox so a code version that quietly lost files
    // is not read as "already up to date". A full push resends everything anyway, and a dry run
    // stays offline. Reconciling needs the sandbox, so make sure it answers first.
    if !options.full && !options.dry_run {
        ensure_ready(ctx).await?;
        reconcile(ctx, &files, manifest, options.deep).await;
    }

    let mut changed = select_changed(&files, manifest);
    let mut removed = if options.full {
        Vec::new()
    } else {
        select_removed(&files, manifest)
    };

    if changed.is_empty() && removed.is_empty() {
        logging::ok(format!("{} already up to date", ctx.config.code_version));
        return Ok(Stats {
            elapsed: started.elapsed(),
            ..Stats::default()
        });
    }

    let bytes: u64 = changed.iter().map(|file| file.size).sum();
    logging::info(format!(
        "{} file(s) to upload ({}), {} to delete",
        changed.len(),
        human_bytes(bytes),
        removed.len()
    ));

    if options.dry_run {
        let names: Vec<String> = changed.iter().map(|file| file.relative.clone()).collect();
        logging::listing(Change::Uploaded, &names);
        logging::listing(Change::Deleted, &removed);
        return Ok(Stats {
            uploaded: changed.len(),
            deleted: removed.len(),
            bytes,
            elapsed: started.elapsed(),
            held: Vec::new(),
            sent: Vec::new(),
        });
    }

    // A non-full push already made the sandbox ready before reconciling; a full one did not.
    if options.full {
        ensure_ready(ctx).await?;
    }

    let mut held = Vec::new();
    if !options.full {
        let settled = guard::settle(ctx, manifest, changed, removed, options.overwrite).await?;
        (changed, removed, held) = (settled.upserts, settled.removals, settled.held);
    }
    let bytes: u64 = changed.iter().map(|file| file.size).sum();

    if options.full {
        clear_remote_cartridges(ctx).await?;
    }

    forget_files(manifest, &changed);
    let progress = build_progress(changed.len(), options.show_progress);
    let outcome = upload_files(ctx, changed, progress.as_ref()).await;
    if let Some(bar) = progress {
        bar.finish_and_clear();
    }

    let (uploaded_files, failure) = match outcome {
        Ok(uploaded) => (uploaded, None),
        Err(error) => (Uploaded::default(), Some(error)),
    };
    let uploaded = uploaded_files.recorded.len();
    let mut sent: Vec<String> = uploaded_files
        .recorded
        .iter()
        .map(|(relative, _)| relative.clone())
        .collect();
    for (relative, entry) in uploaded_files.recorded {
        manifest.record(relative, entry);
    }
    // Files the sandbox refused for good are left for the user, shown like a conflict - never
    // recorded, so a later save retries them.
    held.extend(uploaded_files.rejected.iter().map(set_aside));
    if !options.full {
        guard::remember(ctx, manifest, &sent).await;
    }

    let mut deleted = 0;
    if failure.is_none() && !removed.is_empty() {
        let result = delete_paths(ctx, &removed).await?;
        logging::changes(Change::Deleted, &result.gone);
        deleted = result.gone.len();
        // What failed stays in the manifest, and is deleted by the next push.
        for path in removed.iter().filter(|path| !result.failed.contains(path)) {
            manifest.forget(path);
        }
        sent.extend(result.gone);
    }

    manifest.save(&ctx.manifest_path)?;

    if let Some(error) = failure {
        return Err(error);
    }

    let stats = Stats {
        uploaded,
        deleted,
        bytes,
        elapsed: started.elapsed(),
        held,
        sent,
    };
    logging::ok(format!(
        "{} uploaded, {} deleted, {} in {:.1}s",
        stats.uploaded,
        stats.deleted,
        human_bytes(stats.bytes),
        stats.elapsed.as_secs_f64()
    ));
    if !stats.held.is_empty() {
        logging::warn(format!(
            "{} file(s) left as the sandbox has them - {}",
            stats.held.len(),
            guard::OVERWRITE_HINT
        ));
    }
    Ok(stats)
}

pub fn select_changed(files: &[LocalFile], manifest: &Manifest) -> Vec<LocalFile> {
    files
        .iter()
        .filter(|file| !manifest.is_unchanged(&file.relative, file.size, file.modified_millis))
        .filter(|file| match hash_file(&file.absolute) {
            Ok(hash) => !manifest.matches_hash(&file.relative, hash),
            Err(_) => true,
        })
        .cloned()
        .collect()
}

/// Forgets files about to be sent, so a transfer failing halfway leaves them
/// unknown: otherwise a file uploaded, then edited back to its recorded content,
/// passes for unchanged and the sandbox keeps the version in between.
pub fn forget_files(manifest: &mut Manifest, files: &[LocalFile]) {
    for file in files {
        manifest.forget(&file.relative);
    }
}

pub fn select_removed(files: &[LocalFile], manifest: &Manifest) -> Vec<String> {
    let present: std::collections::HashSet<&str> =
        files.iter().map(|file| file.relative.as_str()).collect();
    manifest
        .files
        .keys()
        .filter(|key| !present.contains(key.as_str()))
        .cloned()
        .collect()
}

/// The outcome of an upload: what went up, and what the sandbox refused for good (4xx). A rejected
/// file is not an error - the caller sets it aside rather than queueing it forever.
#[derive(Default)]
pub struct Uploaded {
    pub recorded: Vec<(String, Entry)>,
    pub rejected: Vec<Rejected>,
}

pub async fn upload_files(
    ctx: &Ctx,
    files: Vec<LocalFile>,
    progress: Option<&ProgressBar>,
) -> Result<Uploaded> {
    if files.is_empty() {
        return Ok(Uploaded::default());
    }

    let total_bytes: u64 = files.iter().map(|file| file.size).sum();
    if files.len() <= INLINE_PUT_FILES && total_bytes <= INLINE_PUT_BYTES {
        return upload_individually(ctx, files, progress).await;
    }

    // The zip path sends binary the sandbox's content filters do not inspect, so it has no
    // per-file rejections - only whole-chunk transport failures.
    let chunks = split_into_chunks(files);
    let results = stream::iter(chunks.into_iter().enumerate())
        .map(|(index, chunk)| async move { upload_chunk(ctx, chunk, index).await })
        .buffer_unordered(ctx.jobs)
        .collect::<Vec<_>>()
        .await;

    let mut recorded = Vec::new();
    let mut failure = None;
    for result in results {
        match result {
            Ok(entries) => {
                if let Some(bar) = progress {
                    bar.inc(entries.len() as u64);
                }
                recorded.extend(entries);
            }
            Err(error) => failure = Some(error),
        }
    }

    match failure {
        Some(error) if recorded.is_empty() => Err(error),
        Some(error) => {
            logging::error(format!("{error:#}"));
            Ok(Uploaded {
                recorded,
                rejected: Vec::new(),
            })
        }
        None => Ok(Uploaded {
            recorded,
            rejected: Vec::new(),
        }),
    }
}

/// The 4xx rejection inside an error, if that is why an upload failed.
fn rejection(error: &anyhow::Error) -> Option<&Rejected> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<Rejected>())
}

/// A refused file as a conflict the TUI shows, its reason set so it reads as a rejection, not
/// another writer's change.
pub(crate) fn set_aside(reject: &Rejected) -> Conflict {
    Conflict {
        path: reject.path.clone(),
        sandbox_at: None,
        reason: Some(format!("sandbox refused it: HTTP {}", reject.status)),
    }
}

pub struct Deleted {
    pub gone: Vec<String>,
    pub failed: Vec<String>,
}

/// Deletes the outermost of the given paths.
pub async fn delete_paths(ctx: &Ctx, paths: &[String]) -> Result<Deleted> {
    let roots = outermost(paths);
    let results: Vec<(String, Result<bool>)> = stream::iter(roots)
        .map(|path| async move {
            let result = ctx.dav.delete(&path).await;
            (path, result)
        })
        .buffer_unordered(ctx.jobs)
        .collect()
        .await;

    let mut deleted = Deleted {
        gone: Vec::new(),
        failed: Vec::new(),
    };
    for (path, result) in results {
        match result {
            Ok(true) => deleted.gone.push(path),
            Ok(false) => {}
            Err(error) => {
                logging::error(format!("{error:#}"));
                deleted.failed.push(path);
            }
        }
    }
    deleted.gone.sort();
    Ok(deleted)
}

fn outermost(paths: &[String]) -> Vec<String> {
    let mut sorted: Vec<String> = paths.to_vec();
    sorted.sort();

    let mut roots: Vec<String> = Vec::with_capacity(sorted.len());
    for path in sorted {
        let nested = roots
            .last()
            .is_some_and(|root| path.starts_with(&format!("{root}/")));
        if !nested {
            roots.push(path);
        }
    }
    roots
}

async fn upload_individually(
    ctx: &Ctx,
    files: Vec<LocalFile>,
    progress: Option<&ProgressBar>,
) -> Result<Uploaded> {
    // One file the sandbox refuses (a `.bak` gets 403) must not hold back the rest - a 4xx is set
    // aside as rejected; a transient error still fails the batch so it is retried.
    let mut recorded = Vec::new();
    let mut rejected = Vec::new();
    let mut failure = None;
    for file in files {
        match upload_one(ctx, &file).await {
            Ok(hash) => recorded.push((
                file.relative,
                Entry {
                    hash,
                    size: file.size,
                    modified_millis: file.modified_millis,
                    ..Entry::default()
                },
            )),
            Err(error) => match rejection(&error) {
                Some(reject) => {
                    logging::warn(format!("{reject} - left for you, it will retry on save"));
                    rejected.push(reject.clone());
                }
                None => failure = Some(error),
            },
        }
        if let Some(bar) = progress {
            bar.inc(1);
        }
    }

    match failure {
        Some(error) if recorded.is_empty() && rejected.is_empty() => Err(error),
        Some(error) => {
            logging::error(format!("{error:#}"));
            Ok(Uploaded { recorded, rejected })
        }
        None => Ok(Uploaded { recorded, rejected }),
    }
}

async fn upload_one(ctx: &Ctx, file: &LocalFile) -> Result<u64> {
    let body = std::fs::read(&file.absolute)
        .with_context(|| format!("cannot read {}", file.absolute.display()))?;
    let hash = xxhash_rust::xxh3::xxh3_64(&body);

    if let Some((parent, _)) = file.relative.rsplit_once('/') {
        ctx.dav.ensure_directory(parent).await?;
    }
    ctx.dav.put(&file.relative, body).await?;
    Ok(hash)
}

async fn upload_chunk(
    ctx: &Ctx,
    chunk: Vec<LocalFile>,
    index: usize,
) -> Result<Vec<(String, Entry)>> {
    let (archive, recorded) = tokio::task::spawn_blocking(move || build_archive(chunk))
        .await
        .context("the archive task panicked")??;

    let name = format!("sfcc-upload-{}-{index}.zip", std::process::id());
    ctx.dav.put(&name, archive).await?;
    ctx.dav.unzip(&name).await?;
    if let Err(error) = ctx.dav.delete(&name).await {
        logging::warn(format!(
            "could not remove the temporary archive {name}: {error:#}"
        ));
    }
    Ok(recorded)
}

type Archive = (Vec<u8>, Vec<(String, Entry)>);

fn build_archive(files: Vec<LocalFile>) -> Result<Archive> {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(COMPRESSION_LEVEL))
        .large_file(false);

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let mut recorded = Vec::with_capacity(files.len());

    for file in files {
        let contents = std::fs::read(&file.absolute)
            .with_context(|| format!("cannot read {}", file.absolute.display()))?;
        let hash = xxhash_rust::xxh3::xxh3_64(&contents);

        writer
            .start_file(&file.relative, options)
            .with_context(|| format!("cannot add {} to the archive", file.relative))?;
        writer
            .write_all(&contents)
            .with_context(|| format!("cannot write {} into the archive", file.relative))?;

        recorded.push((
            file.relative,
            Entry {
                hash,
                size: file.size,
                modified_millis: file.modified_millis,
                ..Entry::default()
            },
        ));
    }

    let archive = writer
        .finish()
        .context("cannot close the archive")?
        .into_inner();
    Ok((archive, recorded))
}

fn split_into_chunks(files: Vec<LocalFile>) -> Vec<Vec<LocalFile>> {
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0_u64;

    for file in files {
        current_bytes += file.size;
        current.push(file);
        if current_bytes >= CHUNK_BYTES || current.len() >= CHUNK_FILES {
            chunks.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

async fn clear_remote_cartridges(ctx: &Ctx) -> Result<()> {
    let names: Vec<String> = cartridge_directories(&ctx.config)?
        .iter()
        .filter_map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();

    logging::info(format!(
        "clearing {} cartridge folder(s) on the sandbox",
        names.len()
    ));
    let result = delete_paths(ctx, &names).await?;
    logging::changes(Change::Deleted, &result.gone);
    if !result.failed.is_empty() {
        bail!(
            "could not clear {} cartridge folder(s)",
            result.failed.len()
        );
    }
    Ok(())
}

/// Waits for the sandbox to answer, creating the code version when it is missing, and bails with
/// a plain-language reason when it is not running. Shared by the full and non-full push paths.
async fn ensure_ready(ctx: &Ctx) -> Result<()> {
    match ctx.dav.availability().await {
        Availability::Ready => {}
        Availability::Unavailable(reason) => {
            if let Some(why) = crate::sandbox::not_running(&ctx.config).await {
                bail!("sandbox unavailable ({reason}) - {why}");
            }
            ctx.dav.wait_until_ready(Some(PATIENCE)).await?;
        }
        _ => ctx.dav.wait_until_ready(Some(PATIENCE)).await?,
    }
    ctx.dav.mkcol(ctx.dav.base_url()).await
}

/// Forgets the manifest entries the sandbox no longer backs, so the delta re-queues them. Best
/// effort: a sandbox it cannot read leaves the local state untouched rather than failing the push.
async fn reconcile(ctx: &Ctx, files: &[LocalFile], manifest: &mut Manifest, deep: bool) {
    match crate::reconcile::against_sandbox(ctx, files, manifest, deep).await {
        Ok(0) => {}
        Ok(count) => logging::info(format!(
            "{count} file(s) missing or changed on the sandbox - re-uploading"
        )),
        Err(error) => logging::warn(format!(
            "could not verify the sandbox, using local state: {error:#}"
        )),
    }
}

fn build_progress(total: usize, enabled: bool) -> Option<ProgressBar> {
    if !enabled {
        return None;
    }
    let bar = ProgressBar::new(total as u64);
    if let Ok(style) =
        ProgressStyle::with_template("  {bar:32} {pos}/{len} files {elapsed_precise}")
    {
        bar.set_style(style.progress_chars("=> "));
    }
    Some(bar)
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_of(size: u64) -> LocalFile {
        LocalFile {
            relative: format!("cartridge/file-{size}.js"),
            absolute: PathBuf::from("."),
            size,
            modified_millis: 0,
        }
    }

    #[test]
    fn deleting_a_folder_does_not_also_delete_its_contents() {
        let paths = vec![
            "app/cartridge/tmp/a.js".to_string(),
            "app/cartridge/tmp".to_string(),
            "app/cartridge/tmp/deep/b.js".to_string(),
            "app/cartridge/tmpx/c.js".to_string(),
            "other/file.js".to_string(),
        ];
        assert_eq!(
            outermost(&paths),
            vec![
                "app/cartridge/tmp",
                "app/cartridge/tmpx/c.js",
                "other/file.js"
            ]
        );
    }

    #[test]
    fn a_file_whose_transfer_failed_is_sent_again_at_its_old_content() {
        let path = std::env::temp_dir().join(format!("sfcc-upload-{}.js", std::process::id()));
        std::fs::write(&path, "recorded").unwrap();
        let file = crate::scan::describe(&path, path.parent().unwrap()).unwrap();

        let mut manifest = Manifest::default();
        manifest.record(
            file.relative.clone(),
            Entry {
                hash: hash_file(&path).unwrap(),
                size: file.size,
                modified_millis: file.modified_millis - 1,
                ..Entry::default()
            },
        );
        assert!(select_changed(std::slice::from_ref(&file), &manifest).is_empty());

        forget_files(&mut manifest, std::slice::from_ref(&file));
        let changed = select_changed(std::slice::from_ref(&file), &manifest);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(changed.len(), 1);
    }

    #[test]
    fn formats_sizes_for_humans() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn closes_a_chunk_when_the_byte_budget_is_reached() {
        let chunks = split_into_chunks(vec![file_of(CHUNK_BYTES), file_of(10), file_of(20)]);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 1);
        assert_eq!(chunks[1].len(), 2);
    }

    #[test]
    fn closes_a_chunk_when_the_file_budget_is_reached() {
        let files: Vec<LocalFile> = (0..CHUNK_FILES + 3)
            .map(|index| file_of(index as u64))
            .collect();
        let chunks = split_into_chunks(files);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), CHUNK_FILES);
    }
}
