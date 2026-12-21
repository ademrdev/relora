//! Guarded file handling for `SqliteTestDb`: exclusive
//! reservation, symlink refusal, identity-checked deletion.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};

/// Identity of a reserved/existing database file, captured
/// at setup so cleanup and failure paths delete only that
/// file. On Unix this is device + inode; elsewhere it is a
/// marker and the regular-file/non-symlink checks carry the
/// guarantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileIdentity {
    #[cfg(unix)]
    pub(super) dev: u64,
    #[cfg(unix)]
    pub(super) ino: u64,
}

impl FileIdentity {
    fn of(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            Self {}
        }
    }

    pub(super) fn matches(&self, metadata: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            metadata.dev() == self.dev && metadata.ino() == self.ino
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            true
        }
    }
}

/// Every sidecar SQLite may create beside a database
/// file: the WAL pair plus the rollback `-journal`
/// (audit3 medium — a planted `-journal` is followed,
/// written through, and deleted by SQLite just like a
/// planted `-wal`, in rollback-journal mode or during
/// hot-journal recovery).
pub(super) const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// The sidecar path for `path` (or `path` itself for an
/// empty suffix), built on the raw filename bytes so
/// non-UTF8 paths stay exact.
pub(super) fn sidecar_path(path: &std::path::Path, suffix: &str) -> PathBuf {
    if suffix.is_empty() {
        return path.to_path_buf();
    }
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Reserves `path` with `O_EXCL` create: succeeds only when
/// the file did not exist in any form (regular file, symlink,
/// directory), closing the check-then-open race.
pub(super) fn reserve_new_file(path: &std::path::Path) -> std::io::Result<FileIdentity> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let metadata = file.metadata()?;
    Ok(FileIdentity::of(&metadata))
}

/// Identity of an existing caller-supplied file, refusing
/// symlinks and non-files even under `allow_unsafe`.
pub(super) fn existing_file_identity(path: &std::path::Path) -> Result<FileIdentity> {
    let metadata = path.symlink_metadata().map_err(|err| Error::Setup {
        operation: "stat sqlite test database file",
        source: Box::new(err),
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::UnsafeDatabase {
            database: stem_label(path),
        });
    }
    Ok(FileIdentity::of(&metadata))
}

/// Reserves every sidecar with `O_EXCL` alongside a
/// created database file, capturing their identities.
/// SQLite adopts the empty files as its WAL sidecars
/// (same inodes) and deletes the empty `-journal` on
/// open, so cleanup can later tell the sidecars setup
/// created from a regular file planted at a sidecar path
/// afterwards — which it must never delete (audit2
/// medium, audit3 medium for `-journal`). A pre-planted
/// sidecar (symlink or otherwise) fails the reservation
/// with `AlreadyExists` and is left untouched.
pub(super) fn reserve_sidecars(
    path: &std::path::Path,
) -> std::io::Result<[Option<FileIdentity>; 3]> {
    let mut identities = [None, None, None];
    for (slot, suffix) in identities.iter_mut().zip(SIDECAR_SUFFIXES) {
        match reserve_new_file(&sidecar_path(path, suffix)) {
            Ok(identity) => *slot = Some(identity),
            Err(err) => {
                // Roll back the sidecar reserved so far;
                // the pre-existing one is never touched.
                remove_sidecars(path, &identities);
                return Err(err);
            }
        }
    }
    Ok(identities)
}

/// Sidecars beside an existing caller-supplied file:
/// present ones are vetted (a symlinked or non-file
/// sidecar is refused even under `allow_unsafe` — SQLite
/// would follow a `-wal`/`-journal` symlink on open and
/// write through it into the target, audit2/audit3
/// medium) and absent ones are reserved with `O_EXCL`,
/// so every sidecar has a captured identity before
/// connecting. Reserving the absent ones closes the
/// plant race between vetting and connecting and means
/// a sidecar swapped in after setup — including one
/// that was absent at setup, whose `None` identity
/// cleanup previously waved through to be deleted by
/// SQLite's last-connection close — mismatches its
/// captured identity and is preserved instead. Returns
/// the identities and which sidecars setup itself
/// reserved (only those may be removed again, and only
/// while still empty; a pre-existing sidecar is never
/// deleted). On error, sidecars reserved so far are
/// rolled back.
pub(super) fn vet_or_reserve_sidecars(
    path: &std::path::Path,
) -> Result<([Option<FileIdentity>; 3], [bool; 3])> {
    let mut identities = [None, None, None];
    let mut reserved = [false, false, false];
    for ((slot, was_reserved), suffix) in identities
        .iter_mut()
        .zip(reserved.iter_mut())
        .zip(SIDECAR_SUFFIXES)
    {
        let candidate = sidecar_path(path, suffix);
        match candidate.symlink_metadata() {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    remove_reserved_sidecars(path, &identities, reserved);
                    return Err(Error::UnsafeDatabase {
                        database: stem_label(path),
                    });
                }
                *slot = Some(FileIdentity::of(&metadata));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                match reserve_new_file(&candidate) {
                    Ok(identity) => {
                        *slot = Some(identity);
                        *was_reserved = true;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        // Planted between the stat and the
                        // reservation: refuse, untouched.
                        remove_reserved_sidecars(path, &identities, reserved);
                        return Err(Error::UnsafeDatabase {
                            database: stem_label(path),
                        });
                    }
                    Err(err) => {
                        remove_reserved_sidecars(path, &identities, reserved);
                        return Err(Error::Setup {
                            operation: "reserve sqlite test database sidecar",
                            source: Box::new(err),
                        });
                    }
                }
            }
            Err(err) => {
                remove_reserved_sidecars(path, &identities, reserved);
                return Err(Error::Setup {
                    operation: "stat sqlite test database sidecar",
                    source: Box::new(err),
                });
            }
        }
    }
    Ok((identities, reserved))
}

/// Re-captures sidecar identities once the keepalive
/// connection is open, so they describe the sidecars
/// SQLite actually left in place: the empty reserved
/// `-journal` (and a recovered hot journal) is deleted
/// on open, and its slot becomes `None` — any `-journal`
/// present at cleanup afterwards is then unknown
/// (planted or hot) and preserved, never mistaken for
/// the reserved file through inode reuse. A sidecar
/// that is absent, symlinked, or not a regular file at
/// this point likewise becomes `None`.
pub(super) fn refresh_sidecar_identities(
    path: &std::path::Path,
    identities: &mut [Option<FileIdentity>; 3],
    reserved: &mut [bool; 3],
) {
    for ((slot, was_reserved), suffix) in identities
        .iter_mut()
        .zip(reserved.iter_mut())
        .zip(SIDECAR_SUFFIXES)
    {
        match sidecar_path(path, suffix).symlink_metadata() {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                *slot = Some(FileIdentity::of(&metadata));
            }
            _ => {
                *slot = None;
                *was_reserved = false;
            }
        }
    }
}

/// Removes sidecars setup itself reserved (beside an
/// existing file), each only when it is still the
/// reserved regular file. With `empty_only`, a reserved
/// sidecar SQLite has since written to is left in place
/// — it may hold uncheckpointed data for the existing
/// database — while an untouched empty reservation is
/// cleaned up.
pub(super) fn remove_reserved_sidecars(
    path: &std::path::Path,
    identities: &[Option<FileIdentity>; 3],
    reserved: [bool; 3],
) {
    remove_reserved_sidecars_inner(path, identities, reserved, false);
}

/// [`remove_reserved_sidecars`] restricted to still-empty
/// reservations; see there.
pub(super) fn remove_empty_reserved_sidecars(
    path: &std::path::Path,
    identities: &[Option<FileIdentity>; 3],
    reserved: [bool; 3],
) {
    remove_reserved_sidecars_inner(path, identities, reserved, true);
}

fn remove_reserved_sidecars_inner(
    path: &std::path::Path,
    identities: &[Option<FileIdentity>; 3],
    reserved: [bool; 3],
    empty_only: bool,
) {
    for ((identity, was_reserved), suffix) in
        identities.iter().zip(reserved.iter()).zip(SIDECAR_SUFFIXES)
    {
        let (Some(identity), true) = (identity, was_reserved) else {
            continue;
        };
        let candidate = sidecar_path(path, suffix);
        if let Ok(metadata) = candidate.symlink_metadata()
            && metadata.is_file()
            && !metadata.file_type().is_symlink()
            && identity.matches(&metadata)
            && (!empty_only || metadata.len() == 0)
        {
            let _ = std::fs::remove_file(&candidate);
        }
    }
}

/// Removes reserved sidecars after a failed setup, each
/// only when it is still the reserved regular file.
pub(super) fn remove_sidecars(path: &std::path::Path, identities: &[Option<FileIdentity>; 3]) {
    for (identity, suffix) in identities.iter().zip(SIDECAR_SUFFIXES) {
        let Some(identity) = identity else {
            continue;
        };
        let candidate = sidecar_path(path, suffix);
        if let Ok(metadata) = candidate.symlink_metadata()
            && metadata.is_file()
            && !metadata.file_type().is_symlink()
            && identity.matches(&metadata)
        {
            let _ = std::fs::remove_file(&candidate);
        }
    }
}

/// Removes a reserved file (and its reserved sidecars)
/// after a failed setup, only when each is still the
/// reserved regular file.
pub(super) fn remove_reserved(
    path: &std::path::Path,
    identity: FileIdentity,
    sidecars: &[Option<FileIdentity>; 3],
) {
    remove_sidecars(path, sidecars);
    if let Ok(metadata) = path.symlink_metadata()
        && metadata.is_file()
        && !metadata.file_type().is_symlink()
        && identity.matches(&metadata)
    {
        let _ = std::fs::remove_file(path);
    }
}

/// A vacant sibling path to preserve a swapped-in sidecar
/// under while the pool closes (SQLite deletes the `-wal`
/// name on last-connection close; a planted file must be
/// moved out of the way first and restored after, never
/// deleted).
pub(super) fn preserved_sidecar_path(path: &std::path::Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = sidecar_path(
            path,
            &format!(".relora-preserved-{}-{n}", std::process::id()),
        );
        if candidate.symlink_metadata().is_err() {
            return candidate;
        }
    }
}

/// Reserves a randomized temp file. The random name makes
/// pre-planting a symlink/sidecar impractical, and `O_EXCL`
/// reservation makes even a guessed name safe: collisions
/// retry with a fresh name instead of opening the plant.
pub(super) fn reserve_temp_file() -> Result<(PathBuf, FileIdentity)> {
    for _ in 0..100 {
        let path = unique_temp_path();
        match reserve_new_file(&path) {
            Ok(identity) => return Ok((path, identity)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(Error::Setup {
                    operation: "reserve sqlite test database temp file",
                    source: Box::new(err),
                });
            }
        }
    }
    Err(Error::Setup {
        operation: "reserve sqlite test database temp file",
        source: Box::new(std::io::Error::other(
            "could not reserve a unique temp file after 100 attempts",
        )),
    })
}

/// File-stem label for guard errors (lossy: non-UTF8 stems
/// still produce a readable label, never a panic).
pub(super) fn stem_label(path: &std::path::Path) -> Option<String> {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

/// Refuses caller-supplied paths without a `test` token in
/// the file stem. Existence is *not* checked here: the
/// `O_EXCL` reservation in setup decides that atomically.
pub(super) fn check_path_guard(path: &std::path::Path) -> Result<()> {
    let stem = path
        .file_stem()
        .map_or(&[][..], |stem| stem.as_encoded_bytes());
    if !has_test_token(stem) {
        return Err(Error::UnsafeDatabase {
            database: stem_label(path),
        });
    }
    Ok(())
}

/// Whether a file stem (raw bytes, so non-UTF8 names work)
/// carries a `test` token: a `_`/`-`-separated segment equal
/// to `test` (ASCII case-insensitive), or a `test_` prefix /
/// `_test` suffix.
pub(super) fn has_test_token(stem: &[u8]) -> bool {
    let lower: Vec<u8> = stem.iter().map(u8::to_ascii_lowercase).collect();
    lower.starts_with(b"test_")
        || lower.ends_with(b"_test")
        || lower
            .split(|byte| *byte == b'_' || *byte == b'-')
            .any(|segment| segment == b"test")
}

pub(super) fn unique_temp_path() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    // RandomState keys are randomly generated per instance;
    // hashing the counter with one yields an unpredictable
    // name component without a rand dependency.
    let random = {
        use std::hash::{BuildHasher as _, Hasher as _};
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(n);
        hasher.write_u32(std::process::id());
        hasher.finish()
    };
    std::env::temp_dir().join(format!(
        "relora-test-sqlite-{}-{n}-{random:016x}.db",
        std::process::id()
    ))
}
