//! The delta trusts the manifest for "what the sandbox already has", but the manifest only
//! records this checkout's own uploads - it never sees the sandbox lose files (a hibernation or
//! refresh wiping the code version, a server-side delete, a bulk upload that logged success but
//! did not land). When that happens the delta finds no diff and `push` reports "already up to
//! date" against a stale sandbox. Reconciling forgets the manifest entries whose remote copy is
//! gone (or differs), so `select_changed` re-queues exactly those files - not the whole tree.

use anyhow::Result;
use futures::stream::{self, StreamExt};
use std::collections::BTreeSet;

use crate::guard;
use crate::manifest::Manifest;
use crate::push::Ctx;
use crate::scan::LocalFile;

/// Forgets whatever the sandbox no longer has. `deep` compares every file; otherwise only whole
/// cartridge folders are checked for wholesale loss. Returns how many entries were forgotten.
pub async fn against_sandbox(
    ctx: &Ctx,
    files: &[LocalFile],
    manifest: &mut Manifest,
    deep: bool,
) -> Result<usize> {
    match deep {
        true => deep_reconcile(ctx, files, manifest).await,
        false => Ok(cheap(ctx, files, manifest).await),
    }
}

/// The distinct cartridge folders this scan covers, taken from each file's first path segment.
fn scanned_cartridges(files: &[LocalFile]) -> BTreeSet<&str> {
    files
        .iter()
        .filter_map(|file| file.relative.split('/').next())
        .collect()
}

/// The cartridge folders present in this scan that the manifest believes are synced.
fn claimed_cartridges(files: &[LocalFile], manifest: &Manifest) -> Vec<String> {
    scanned_cartridges(files)
        .into_iter()
        .filter(|cartridge| manifest.under(cartridge).next().is_some())
        .map(str::to_string)
        .collect()
}

/// One PROPFIND per cartridge: if its folder is missing or empty on the sandbox, the whole
/// cartridge drifted - forget it. A listing that fails is taken as present, so a transient error
/// never wipes the manifest into resending thousands of files.
async fn cheap(ctx: &Ctx, files: &[LocalFile], manifest: &mut Manifest) -> usize {
    let cartridges = claimed_cartridges(files, manifest);
    if cartridges.is_empty() {
        return 0;
    }
    let checked: Vec<(String, bool)> = stream::iter(cartridges)
        .map(|cartridge| async move {
            let populated = ctx
                .dav
                .list(&ctx.dav.file_url(&cartridge))
                .await
                .map(|entries| !entries.is_empty())
                .unwrap_or(true);
            (cartridge, populated)
        })
        .buffer_unordered(ctx.jobs)
        .collect()
        .await;

    let mut forgotten = 0;
    for (cartridge, populated) in checked {
        if !populated {
            forgotten += manifest.under(&cartridge).count();
            manifest.forget_prefix(&cartridge);
        }
    }
    forgotten
}

/// One PROPFIND per folder the manifest tracks: forget any file the sandbox no longer has, so the
/// delta re-queues it. Only files that are *gone* are forgotten, never ones whose content merely
/// differs - a differing remote file may be another writer's work, which is `guard`'s to hold, not
/// ours to clobber unseen. Only in-scope cartridges are checked.
async fn deep_reconcile(ctx: &Ctx, files: &[LocalFile], manifest: &mut Manifest) -> Result<usize> {
    let scope = scanned_cartridges(files);
    let paths: Vec<String> = manifest
        .files
        .keys()
        .filter(|key| {
            key.split('/')
                .next()
                .is_some_and(|cartridge| scope.contains(cartridge))
        })
        .cloned()
        .collect();
    if paths.is_empty() {
        return Ok(0);
    }

    let listings = guard::list_parents(ctx, paths.iter().map(String::as_str)).await?;
    let missing: Vec<String> = paths
        .into_iter()
        .filter(|path| guard::remote_of(&listings, path).is_none())
        .collect();

    for path in &missing {
        manifest.forget(path);
    }
    Ok(missing.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Entry;
    use sfcc_core::testing::MockDav;
    use std::path::PathBuf;

    fn local(relative: &str) -> LocalFile {
        LocalFile {
            relative: relative.to_string(),
            absolute: PathBuf::from("."),
            size: 0,
            modified_millis: 0,
        }
    }

    fn synced(manifest: &mut Manifest, relative: &str, size: u64) {
        manifest.record(
            relative.to_string(),
            Entry {
                size,
                ..Entry::default()
            },
        );
    }

    async fn context(mock: &MockDav) -> Ctx {
        Ctx::new(mock.config(), 4).expect("a context for the mock sandbox")
    }

    #[tokio::test]
    async fn cheap_forgets_a_cartridge_the_sandbox_lost() {
        let mock = MockDav::start().await;
        let ctx = context(&mock).await;
        ctx.dav
            .put("here/cartridge/a.js", b"kept".to_vec())
            .await
            .unwrap();

        let files = vec![local("here/cartridge/a.js"), local("gone/cartridge/b.js")];
        let mut manifest = Manifest::default();
        synced(&mut manifest, "here/cartridge/a.js", 4);
        synced(&mut manifest, "gone/cartridge/b.js", 9);

        let forgotten = cheap(&ctx, &files, &mut manifest).await;
        assert_eq!(forgotten, 1);
        assert!(manifest.files.contains_key("here/cartridge/a.js"));
        assert!(!manifest.files.contains_key("gone/cartridge/b.js"));
    }

    #[tokio::test]
    async fn cheap_leaves_a_populated_cartridge_alone() {
        let mock = MockDav::start().await;
        let ctx = context(&mock).await;
        ctx.dav
            .put("here/cartridge/a.js", b"kept".to_vec())
            .await
            .unwrap();

        let files = vec![local("here/cartridge/a.js")];
        let mut manifest = Manifest::default();
        synced(&mut manifest, "here/cartridge/a.js", 4);

        assert_eq!(cheap(&ctx, &files, &mut manifest).await, 0);
        assert!(manifest.files.contains_key("here/cartridge/a.js"));
    }

    #[tokio::test]
    async fn deep_forgets_a_missing_file_but_leaves_a_differing_one_to_guard() {
        let mock = MockDav::start().await;
        let ctx = context(&mock).await;
        ctx.dav
            .put("cart/cartridge/same.js", b"1234".to_vec())
            .await
            .unwrap();
        // Present but a different size: another writer's work, which guard holds - not ours to drop.
        ctx.dav
            .put("cart/cartridge/differs.js", b"now-longer".to_vec())
            .await
            .unwrap();

        let files = vec![
            local("cart/cartridge/same.js"),
            local("cart/cartridge/differs.js"),
            local("cart/cartridge/missing.js"),
        ];
        let mut manifest = Manifest::default();
        synced(&mut manifest, "cart/cartridge/same.js", 4);
        synced(&mut manifest, "cart/cartridge/differs.js", 4);
        synced(&mut manifest, "cart/cartridge/missing.js", 4);

        let forgotten = deep_reconcile(&ctx, &files, &mut manifest).await.unwrap();
        assert_eq!(forgotten, 1);
        assert!(manifest.files.contains_key("cart/cartridge/same.js"));
        assert!(manifest.files.contains_key("cart/cartridge/differs.js"));
        assert!(!manifest.files.contains_key("cart/cartridge/missing.js"));
    }
}
