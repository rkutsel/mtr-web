//! File ownership for files the agent creates on behalf of another user.
//!
//! `mtr-agent enroll` is normally run as root, but the service runs as a
//! different user (the systemd unit uses `DynamicUser=yes`). When the data
//! directory already belongs to that user, every file and directory that
//! enroll creates must belong to it too. Otherwise the service cannot read
//! its own private key, and systemd does not repair it because the top level
//! directory already has the right owner.
//!
//! The rule: when the process runs as root and the nearest existing
//! directory of the data directory has another owner, hand every created
//! path to that owner. A process that is not root leaves ownership alone.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A numeric user and group id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
}

/// Owner of `path`, following symbolic links.
#[cfg(unix)]
pub fn owner_of(path: &Path) -> io::Result<Owner> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path)?;
    Ok(Owner {
        uid: m.uid(),
        gid: m.gid(),
    })
}

#[cfg(not(unix))]
pub fn owner_of(_path: &Path) -> io::Result<Owner> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "file owners are not available on this platform",
    ))
}

/// The effective user id of this process, when the platform exposes it.
#[cfg(target_os = "linux")]
pub fn current_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_effective_uid(&status)
}

#[cfg(not(target_os = "linux"))]
pub fn current_uid() -> Option<u32> {
    None
}

/// Parses the effective uid out of `/proc/<pid>/status` (`Uid: real eff saved fs`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_effective_uid(status: &str) -> Option<u32> {
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(2)?.parse().ok()
}

/// The owner a root process must give to new files, or `None` when nothing
/// has to change. `process` is the owner of a file the process just created,
/// `anchor` the owner of the data directory.
pub fn handoff_target(process: Owner, anchor: Owner) -> Option<Owner> {
    (process.uid == 0 && process != anchor).then_some(anchor)
}

type ChownFn = dyn Fn(&Path, Owner) -> io::Result<()> + Send + Sync;

#[cfg(unix)]
fn real_chown(path: &Path, to: Owner) -> io::Result<()> {
    std::os::unix::fs::lchown(path, Some(to.uid), Some(to.gid))
}

#[cfg(not(unix))]
fn real_chown(_path: &Path, _to: Owner) -> io::Result<()> {
    Ok(())
}

/// What the data directory looks like before it is created.
#[derive(Debug, Clone)]
pub struct DataDirPlan {
    /// Owner of the nearest directory that exists already (the data
    /// directory itself when it exists).
    pub anchor: Option<Owner>,
    /// Directories that creating the data directory will add, outermost first.
    pub to_create: Vec<PathBuf>,
}

impl DataDirPlan {
    /// Inspects `root` without creating anything.
    pub fn before(root: &Path) -> DataDirPlan {
        let mut to_create = Vec::new();
        let mut anchor = None;
        for p in root.ancestors() {
            let probe = if p.as_os_str().is_empty() {
                Path::new(".")
            } else {
                p
            };
            match std::fs::metadata(probe) {
                Ok(m) if m.is_dir() => {
                    anchor = owner_of(probe).ok();
                    break;
                }
                _ => to_create.push(p.to_path_buf()),
            }
        }
        to_create.reverse();
        DataDirPlan { anchor, to_create }
    }
}

/// The decision to hand created paths to another owner, and how to do it.
#[derive(Clone)]
pub struct Ownership {
    target: Option<Owner>,
    chown: Arc<ChownFn>,
}

impl std::fmt::Debug for Ownership {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ownership")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl Ownership {
    /// Leaves ownership alone.
    pub fn none() -> Ownership {
        Ownership {
            target: None,
            chown: Arc::new(real_chown),
        }
    }

    /// Hands paths to `target` using `chown` (a seam for tests).
    #[cfg(test)]
    pub fn with_chown(
        target: Option<Owner>,
        chown: impl Fn(&Path, Owner) -> io::Result<()> + Send + Sync + 'static,
    ) -> Ownership {
        Ownership {
            target,
            chown: Arc::new(chown),
        }
    }

    /// Decides from the owner of `probe`, a path this process just created
    /// (so it carries the process's own ids), and the data directory plan.
    pub fn detect(plan: &DataDirPlan, probe: &Path) -> Ownership {
        let target = match (plan.anchor, owner_of(probe)) {
            (Some(anchor), Ok(process)) => handoff_target(process, anchor),
            _ => None,
        };
        Ownership {
            target,
            ..Ownership::none()
        }
    }

    /// The owner paths are handed to, if any.
    pub fn target(&self) -> Option<Owner> {
        self.target
    }

    /// Hands `path` to the target owner. Does nothing when there is none.
    /// A symbolic link is not followed.
    ///
    /// # Errors
    /// Fails when the ownership change is refused.
    pub fn apply(&self, path: &Path) -> io::Result<()> {
        match self.target {
            Some(to) => (self.chown)(path, to),
            None => Ok(()),
        }
    }

    /// Like [`Ownership::apply`], but a refusal only logs a warning: the
    /// enrollment token is spent by then, so losing the identity over an
    /// ownership problem would be worse.
    pub fn apply_or_warn(&self, path: &Path) {
        if let (Some(to), Err(e)) = (self.target, self.apply(path)) {
            tracing::warn!(
                path = %path.display(),
                uid = to.uid,
                gid = to.gid,
                error = %e,
                "cannot give a new file to the owner of the data directory; the service user \
                 may not be able to read it (fix with `chown -R {}:{} <data dir>`)",
                to.uid,
                to.gid
            );
        }
    }
}

/// What is known about a path the process may not access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeniedInfo {
    /// The path that can be inspected: the file itself, or its nearest
    /// ancestor that can be examined when a directory in between is closed.
    pub blamed: PathBuf,
    /// Owner of `blamed`.
    pub owner: Option<Owner>,
    /// Permission bits of `blamed`.
    pub mode: Option<u32>,
    /// Effective uid of this process.
    pub current_uid: Option<u32>,
}

impl DeniedInfo {
    /// Looks at `path`, or at the nearest ancestor that can be examined.
    pub fn inspect(path: &Path) -> DeniedInfo {
        let blamed = path
            .ancestors()
            .find(|p| !p.as_os_str().is_empty() && std::fs::metadata(p).is_ok())
            .unwrap_or(path)
            .to_path_buf();
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&blamed)
                .ok()
                .map(|m| m.permissions().mode() & 0o7777)
        };
        #[cfg(not(unix))]
        let mode = None;
        DeniedInfo {
            owner: owner_of(&blamed).ok(),
            mode,
            blamed,
            current_uid: current_uid(),
        }
    }
}

/// True when `e` or one of its causes is an I/O permission-denied error.
pub fn is_permission_denied(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<io::Error>()
            .is_some_and(|io| io.kind() == io::ErrorKind::PermissionDenied)
    })
}

/// The message for a permission-denied error on `path` inside the data
/// directory `root`. Re-enrolling cannot fix it, so it says what does.
pub fn denied_message(path: &Path, root: &Path, info: &DeniedInfo) -> String {
    use std::fmt::Write as _;
    let mut out = format!("cannot read {}: permission denied.", path.display());
    let subject = if info.blamed == path {
        "The file".to_string()
    } else {
        format!("The directory {}", info.blamed.display())
    };
    match info.owner {
        Some(o) => {
            let _ = write!(out, " {subject} is owned by uid {} gid {}", o.uid, o.gid);
            if let Some(m) = info.mode {
                let _ = write!(out, " with mode {m:o}");
            }
        }
        None => {
            let _ = write!(out, " {subject} has an unknown owner");
        }
    }
    match info.current_uid {
        Some(u) => {
            let _ = write!(out, ", and this process runs as uid {u}.");
        }
        None => out.push('.'),
    }
    let user = info
        .current_uid
        .map_or_else(|| "<service user>".to_string(), |u| u.to_string());
    let _ = write!(
        out,
        " Re-enrolling with `enroll --force` as this user cannot fix that. \
         Either run the agent as the user that owns the data directory (with the systemd unit: \
         `systemctl restart mtr-agent`), or, as root, give the directory to the user that runs \
         the agent: `chown -R {user} {}`.",
        root.display()
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const ROOT: Owner = Owner { uid: 0, gid: 0 };
    const SVC: Owner = Owner {
        uid: 61234,
        gid: 61234,
    };

    #[test]
    fn root_hands_files_to_a_different_data_dir_owner() {
        assert_eq!(handoff_target(ROOT, SVC), Some(SVC));
        let other_group = Owner { uid: 0, gid: 7 };
        assert_eq!(handoff_target(ROOT, other_group), Some(other_group));
    }

    #[test]
    fn nothing_changes_when_owners_match_or_process_is_not_root() {
        assert_eq!(handoff_target(ROOT, ROOT), None);
        assert_eq!(handoff_target(SVC, SVC), None);
        // not root: never try, whoever owns the directory
        assert_eq!(handoff_target(SVC, ROOT), None);
        let other = Owner {
            uid: 1000,
            gid: 1000,
        };
        assert_eq!(handoff_target(other, SVC), None);
    }

    #[test]
    fn effective_uid_is_parsed_from_proc_status() {
        let s = "Name:\tmtr-agent\nUmask:\t0022\nUid:\t0\t64321\t64321\t64321\nGid:\t0\t0\t0\t0\n";
        assert_eq!(parse_effective_uid(s), Some(64321));
        assert_eq!(parse_effective_uid("Name:\tx\n"), None);
    }

    #[test]
    fn plan_finds_the_nearest_existing_directory_and_the_dirs_to_create() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("a").join("b");
        let plan = DataDirPlan::before(&root);
        assert_eq!(plan.anchor, owner_of(tmp.path()).ok());
        assert_eq!(plan.to_create, vec![tmp.path().join("a"), root.clone()]);
        std::fs::create_dir_all(&root).expect("mkdir");
        let plan = DataDirPlan::before(&root);
        assert_eq!(plan.anchor, owner_of(&root).ok());
        assert!(plan.to_create.is_empty());
    }

    #[test]
    fn plan_follows_a_symlinked_data_dir() {
        // /var/lib/mtr-agent is a symlink to /var/lib/private/mtr-agent under systemd.
        let tmp = tempfile::tempdir().expect("tmp");
        let real = tmp.path().join("private");
        std::fs::create_dir(&real).expect("mkdir");
        let link = tmp.path().join("state");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let plan = DataDirPlan::before(&link);
        assert_eq!(plan.anchor, owner_of(&real).ok());
        assert!(plan.to_create.is_empty());
    }

    #[test]
    fn detect_is_inactive_for_a_non_root_test_process() {
        // The files of this process belong to it, so the data dir owner is the same.
        let tmp = tempfile::tempdir().expect("tmp");
        let plan = DataDirPlan::before(tmp.path());
        let probe = tmp.path().join("probe");
        std::fs::write(&probe, "x").expect("write");
        assert!(Ownership::detect(&plan, &probe).target().is_none());
    }

    #[test]
    fn apply_calls_the_seam_only_with_a_target() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let rec = Arc::clone(&calls);
        let own = Ownership::with_chown(Some(SVC), move |p, o| {
            rec.lock().unwrap().push((p.to_path_buf(), o));
            Ok(())
        });
        own.apply(Path::new("/x/y")).expect("apply");
        assert_eq!(*calls.lock().unwrap(), vec![(PathBuf::from("/x/y"), SVC)]);

        let rec = Arc::clone(&calls);
        let none = Ownership::with_chown(None, move |p, o| {
            rec.lock().unwrap().push((p.to_path_buf(), o));
            Ok(())
        });
        none.apply(Path::new("/z")).expect("apply");
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn real_chown_to_the_current_owner_works_without_root() {
        let tmp = tempfile::tempdir().expect("tmp");
        let f = tmp.path().join("f");
        std::fs::write(&f, "x").expect("write");
        let me = owner_of(&f).expect("owner");
        let own = Ownership {
            target: Some(me),
            chown: Arc::new(real_chown),
        };
        own.apply(&f).expect("chown to self");
        assert_eq!(owner_of(&f).expect("owner"), me);
    }

    fn info(blamed: &str, owner: Option<Owner>, mode: Option<u32>, uid: Option<u32>) -> DeniedInfo {
        DeniedInfo {
            blamed: PathBuf::from(blamed),
            owner,
            mode,
            current_uid: uid,
        }
    }

    #[test]
    fn denied_message_names_file_owner_uid_and_the_fix() {
        let path = Path::new("/var/lib/mtr-agent/identity/key.pem");
        let i = info(
            "/var/lib/mtr-agent/identity/key.pem",
            Some(ROOT),
            Some(0o600),
            Some(64321),
        );
        let m = denied_message(path, Path::new("/var/lib/mtr-agent"), &i);
        assert!(m.contains("/var/lib/mtr-agent/identity/key.pem"), "{m}");
        assert!(m.contains("owned by uid 0 gid 0 with mode 600"), "{m}");
        assert!(m.contains("runs as uid 64321"), "{m}");
        assert!(m.contains("cannot fix"), "{m}");
        assert!(m.contains("systemctl restart mtr-agent"), "{m}");
        assert!(m.contains("chown -R 64321 /var/lib/mtr-agent"), "{m}");
        assert!(!m.contains("incomplete"), "{m}");
    }

    #[test]
    fn denied_message_blames_the_directory_that_blocks_access() {
        let path = Path::new("/var/lib/mtr-agent/identity/server.json");
        let i = info("/var/lib/mtr-agent", Some(SVC), Some(0o700), None);
        let m = denied_message(path, Path::new("/var/lib/mtr-agent"), &i);
        assert!(
            m.contains("The directory /var/lib/mtr-agent is owned by uid 61234 gid 61234"),
            "{m}"
        );
        assert!(!m.contains("runs as"), "{m}");
        assert!(
            m.contains("chown -R <service user> /var/lib/mtr-agent"),
            "{m}"
        );
    }

    #[test]
    fn denied_message_copes_with_an_unknown_owner() {
        let path = Path::new("/d/identity/key.pem");
        let m = denied_message(
            path,
            Path::new("/d"),
            &info("/d/identity/key.pem", None, None, Some(5)),
        );
        assert!(m.contains("unknown owner") && m.contains("uid 5"), "{m}");
    }

    #[test]
    fn permission_denied_is_found_through_context() {
        use anyhow::Context as _;
        let denied: anyhow::Result<()> =
            Err(io::Error::from(io::ErrorKind::PermissionDenied)).context("creating database");
        assert!(is_permission_denied(&denied.unwrap_err()));
        let missing: anyhow::Result<()> =
            Err(io::Error::from(io::ErrorKind::NotFound)).context("creating database");
        assert!(!is_permission_denied(&missing.unwrap_err()));
    }

    #[test]
    fn inspect_walks_up_to_an_examinable_ancestor() {
        let tmp = tempfile::tempdir().expect("tmp");
        let missing = tmp.path().join("no").join("such").join("file");
        let i = DeniedInfo::inspect(&missing);
        assert_eq!(i.blamed, tmp.path());
        assert_eq!(i.owner, owner_of(tmp.path()).ok());
    }
}
