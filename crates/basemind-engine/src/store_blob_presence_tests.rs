use super::*;
use crate::store_blob_layout::{blob_path, displaced_blob_path, locate_blob};

const FM: &str = ".fm.msgpack";
const CHUNK: &str = ".chunk.msgpack";

fn hash(prefix: &str, n: usize) -> String {
    format!("{prefix}{n:062}")
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn put(dir: &Path, hash_hex: &str, suffix: &str) {
    write(&blob_path(dir, hash_hex, suffix), b"x");
}

#[test]
fn a_listed_blob_costs_no_filesystem_probe_after_the_first_listing() {
    let tmp = tempfile::tempdir().unwrap();
    let hashes: Vec<String> = (0..20).map(|n| hash("ab", n)).collect();
    for h in &hashes {
        put(tmp.path(), h, FM);
    }
    let cache = BlobPresence::new(tmp.path());

    for _ in 0..3 {
        for h in &hashes {
            assert!(cache.contains(h, FM));
        }
    }

    assert_eq!(cache.listings_read(), 1, "one bucket, listed once");
    assert_eq!(cache.filesystem_probes(), 0, "every answer came from the listing");
}

#[test]
fn a_blob_created_after_the_listing_is_still_found_and_then_listed() {
    let tmp = tempfile::tempdir().unwrap();
    let first = hash("ab", 1);
    let later = hash("ab", 2);
    put(tmp.path(), &first, FM);
    let cache = BlobPresence::new(tmp.path());
    assert!(cache.contains(&first, FM));

    put(tmp.path(), &later, FM);

    assert!(
        cache.contains(&later, FM),
        "a miss in the listing falls back to the filesystem"
    );
    assert_eq!(cache.filesystem_probes(), 1);
    assert!(cache.contains(&later, FM));
    assert_eq!(cache.filesystem_probes(), 1, "the found blob joined the listing");
    assert_eq!(cache.listings_read(), 1);
}

#[test]
fn a_blob_that_exists_nowhere_is_absent() {
    let tmp = tempfile::tempdir().unwrap();
    put(tmp.path(), &hash("ab", 1), FM);
    let cache = BlobPresence::new(tmp.path());

    assert!(!cache.contains(&hash("ab", 2), FM));
    assert!(!cache.contains(&hash("cd", 1), FM), "a bucket that does not exist");
    assert!(!cache.contains(&hash("ab", 1), CHUNK), "another tier of a present hash");
}

#[test]
fn a_blob_written_by_this_process_is_present_without_a_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let existing = hash("ab", 1);
    let written = hash("ab", 2);
    put(tmp.path(), &existing, FM);
    let cache = BlobPresence::new(tmp.path());
    assert!(cache.contains(&existing, FM));

    let path = blob_path(tmp.path(), &written, FM);
    write(&path, b"x");
    cache.note_written(&path);

    assert!(cache.contains(&written, FM));
    assert_eq!(cache.filesystem_probes(), 0);
}

#[test]
fn a_deleted_blob_is_not_present_after_invalidation() {
    let tmp = tempfile::tempdir().unwrap();
    let h = hash("ab", 1);
    put(tmp.path(), &h, FM);
    let cache = BlobPresence::new(tmp.path());
    assert!(cache.contains(&h, FM));

    std::fs::remove_file(blob_path(tmp.path(), &h, FM)).unwrap();
    cache.invalidate();

    assert!(!cache.contains(&h, FM));
    assert_eq!(cache.listings_read(), 2, "the bucket was listed again");
}

#[test]
fn a_sweep_guard_and_a_dir_invalidation_reach_the_shared_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let h = hash("ab", 1);
    put(tmp.path(), &h, FM);
    let cache = BlobPresence::shared(tmp.path());
    assert!(Arc::ptr_eq(&cache, &BlobPresence::shared(tmp.path())));

    for forget in [invalidate_dir as fn(&Path), |dir: &Path| drop(InvalidateOnDrop(dir))] {
        assert!(cache.contains(&h, FM));
        std::fs::remove_file(blob_path(tmp.path(), &h, FM)).unwrap();
        forget(tmp.path());
        assert!(!cache.contains(&h, FM));
        put(tmp.path(), &h, FM);
        forget(tmp.path());
    }
}

#[test]
fn an_expired_listing_is_read_again() {
    let tmp = tempfile::tempdir().unwrap();
    let h = hash("ab", 1);
    put(tmp.path(), &h, FM);
    let cache = BlobPresence::new(tmp.path());
    assert!(cache.contains(&h, FM));
    for listing in cache.listings.write().unwrap().values_mut() {
        listing.taken = Instant::now().checked_sub(LISTING_TTL * 2).unwrap();
    }

    std::fs::remove_file(blob_path(tmp.path(), &h, FM)).unwrap();

    assert!(!cache.contains(&h, FM), "a stale listing is not trusted");
    assert_eq!(cache.listings_read(), 2);
}

#[test]
fn the_cache_holds_a_bounded_number_of_listings() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = BlobPresence::new(tmp.path());
    for n in 0..MAX_LISTINGS + 10 {
        let bucket = tmp.path().join(format!("b{n}"));
        std::fs::create_dir_all(&bucket).unwrap();
        cache.is_listed(&bucket, "none");
    }
    assert!(cache.listings.read().unwrap().len() <= MAX_LISTINGS);
}

/// A blob only the other layout holds is found, moved into place, and then listed.
#[test]
fn a_blob_of_the_other_layout_is_found_and_moved_into_place() {
    let tmp = tempfile::tempdir().unwrap();
    let h = hash("ab", 1);
    write(&displaced_blob_path(tmp.path(), &h, FM), b"x");
    let cache = BlobPresence::new(tmp.path());

    assert!(cache.contains(&h, FM));

    assert!(blob_path(tmp.path(), &h, FM).is_file(), "moved into place");
    assert!(cache.contains(&h, FM));
    assert_eq!(cache.filesystem_probes(), 1);
}

/// The cached answer equals the uncached `locate_blob(..).exists()` for present, absent, other-tier
/// and displaced blobs alike.
#[test]
fn the_cached_answer_equals_the_uncached_one() {
    let tmp = tempfile::tempdir().unwrap();
    for n in 0..6 {
        put(tmp.path(), &hash("ab", n), FM);
        put(tmp.path(), &hash("cd", n), CHUNK);
    }
    write(&displaced_blob_path(tmp.path(), &hash("ef", 1), FM), b"x");
    let cache = BlobPresence::new(tmp.path());

    for prefix in ["ab", "cd", "ef", "00"] {
        for n in 0..8 {
            for suffix in [FM, CHUNK] {
                let h = hash(prefix, n);
                let uncached = locate_blob(tmp.path(), &h, suffix).exists();
                assert_eq!(cache.contains(&h, suffix), uncached, "{prefix}/{n}{suffix}");
            }
        }
    }
}

/// A namespace of one layout makes one probe for an absent blob, not one per layout.
#[test]
fn an_absent_blob_costs_one_probe_when_the_namespace_has_one_layout() {
    let tmp = tempfile::tempdir().unwrap();
    put(tmp.path(), &hash("ab", 1), FM);
    let cache = BlobPresence::new(tmp.path());
    let absent = hash("ab", 2);

    let (found, calls) = crate::fs_call_stats::isolated::measure(|| cache.contains(&absent, FM));

    assert!(!found);
    assert_eq!(calls.presence_probes, 1);
}

/// A blob already in the store is still detected after the in-memory listing was taken without it.
#[test]
fn a_blob_already_present_is_detected_with_one_probe() {
    let tmp = tempfile::tempdir().unwrap();
    put(tmp.path(), &hash("ab", 1), FM);
    let cache = BlobPresence::new(tmp.path());
    assert!(cache.contains(&hash("ab", 1), FM));
    let late = hash("ab", 2);
    put(tmp.path(), &late, FM);

    let (found, calls) = crate::fs_call_stats::isolated::measure(|| cache.contains(&late, FM));

    assert!(found);
    assert_eq!(calls.presence_probes, 1);
}
