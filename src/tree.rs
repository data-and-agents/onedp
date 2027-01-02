use crate::Result;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rustix::fs::{fstat, open, openat, statat, AtFlags, Dir, FileType, Mode, OFlags, Stat, CWD};
use rustix::io::Errno;
use serde::Serialize;
use std::{
    fs::File,
    io::Read,
    os::fd::{AsFd, OwnedFd},
    path::Path,
};

pub(crate) const STATE: &str = ".onedp";
pub(crate) const CONFIG: &str = "onedp.json";
const MAX_IGNORE_FILE: u64 = 1 << 20;
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const REGULAR: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

#[derive(Default)]
pub(crate) struct Filter {
    pub exclude: Vec<String>,
    pub include: Vec<String>,
    pub allow_secrets: bool,
}

#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Include,
    Exclude,
    Prune,
    Refuse,
}

#[derive(Serialize)]
pub(crate) struct Entry {
    pub path: String,
    pub action: Action,
    pub reason: &'static str,
    pub size: Option<u64>,
    pub likely_secret: bool,
}

enum Decision {
    Track(&'static str),
    Ignore(&'static str),
}

struct Matchers {
    git_exclude: Option<Gitignore>,
    config_exclude: Option<Gitignore>,
    config_include: Option<Gitignore>,
    gitignore: Vec<Gitignore>,
    onedpignore: Vec<Gitignore>,
}

impl Matchers {
    fn new(root: &OwnedFd, filter: &Filter) -> Result<Self> {
        Ok(Self {
            git_exclude: load_git_exclude(root)?,
            config_exclude: build_patterns("", &filter.exclude, true)?,
            config_include: build_patterns("", &filter.include, true)?,
            gitignore: Vec::new(),
            onedpignore: Vec::new(),
        })
    }

    fn decide(&self, path: &str, is_dir: bool) -> Decision {
        use Decision::{Ignore, Track};
        let rel = Path::new(path);
        if let Some(m) = &self.config_include {
            if m.matched(rel, is_dir).is_ignore() {
                return Track("config_include");
            }
        }
        for (rules, ignored, negated) in [
            (
                self.config_exclude.as_slice(),
                "config_exclude",
                "config_exclude_negation",
            ),
            (
                self.onedpignore.as_slice(),
                "onedpignore",
                "onedpignore_negation",
            ),
            (self.gitignore.as_slice(), "gitignore", "gitignore_negation"),
            (
                self.git_exclude.as_slice(),
                "git_info_exclude",
                "git_info_exclude_negation",
            ),
        ] {
            for rule in rules.iter().rev() {
                let matched = rule.matched(rel, is_dir);
                if matched.is_ignore() {
                    return Ignore(ignored);
                }
                if matched.is_whitelist() {
                    return Track(negated);
                }
            }
        }
        Track("default")
    }
}

pub(crate) fn directory(path: &Path) -> Result<OwnedFd> {
    Ok(open(path, DIRECTORY, Mode::empty())?)
}

pub(crate) fn reserved(name: &str) -> bool {
    reserved_bytes(name.as_bytes())
}

fn reserved_bytes(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(STATE.as_bytes()) || name.eq_ignore_ascii_case(b".git")
}

pub(crate) fn valid_path(path: &str) -> bool {
    path.split('/')
        .all(|name| !name.is_empty() && name != "." && name != ".." && !reserved(name))
}

pub(crate) fn marked(path: &Path) -> Result<bool> {
    marked_at(CWD, path)
}

pub(crate) fn legacy(path: &Path) -> Result<bool> {
    legacy_at(CWD, path)
}

pub(crate) fn visit(
    root: &Path,
    filter: &Filter,
    mut visit_file: impl FnMut(&str, File, bool) -> Result<()>,
) -> Result<()> {
    scan(root, filter, |entry, opened| {
        if entry.action == Action::Refuse {
            return Err(crate::AppError::refused(
                crate::ErrorReason::LikelySecret,
                format!(
                    "refusing to snapshot likely secret {:?}; remove it from capture or explicitly pass --allow-secret",
                    entry.path
                ),
                Some(if entry.reason == "config_include" {
                    "Inspect the winning include in onedp.json or move the file outside the pipeline.".into()
                } else {
                    "Run onedp preview to list refused files and exclude them in .onedpignore or move them outside the pipeline.".into()
                }),
            )
            .into());
        }
        if let Some((file, executable)) = opened {
            visit_file(&entry.path, file, executable)?;
        }
        Ok(())
    })
}

pub(crate) fn scan(
    root: &Path,
    filter: &Filter,
    mut report: impl FnMut(Entry, Option<(File, bool)>) -> Result<()>,
) -> Result<()> {
    let dir = directory(root)?;
    let mut matchers = Matchers::new(&dir, filter)?;
    walk(&dir, "", 0, filter, &mut matchers, &mut report)
}

fn walk(
    dir: &OwnedFd,
    prefix: &str,
    depth: usize,
    filter: &Filter,
    matchers: &mut Matchers,
    report: &mut impl FnMut(Entry, Option<(File, bool)>) -> Result<()>,
) -> Result<()> {
    if depth > 64 {
        return Err(format!("directory nesting exceeds 64 levels at {prefix:?}").into());
    }
    let pushed_git = if let Some(m) = load_ignore_file(dir, ".gitignore", prefix)? {
        matchers.gitignore.push(m);
        true
    } else {
        false
    };
    let pushed_onedp = if let Some(m) = load_ignore_file(dir, ".onedpignore", prefix)? {
        matchers.onedpignore.push(m);
        true
    } else {
        false
    };

    let result = walk_entries(dir, prefix, depth, filter, matchers, report);

    if pushed_onedp {
        matchers.onedpignore.pop();
    }
    if pushed_git {
        matchers.gitignore.pop();
    }
    result
}

fn walk_entries(
    dir: &OwnedFd,
    prefix: &str,
    depth: usize,
    filter: &Filter,
    matchers: &mut Matchers,
    report: &mut impl FnMut(Entry, Option<(File, bool)>) -> Result<()>,
) -> Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let observed = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let kind = FileType::from_raw_mode(observed.st_mode);
        let is_dir = kind == FileType::Directory;
        let regular = kind == FileType::RegularFile;
        let name_str = match name.to_str() {
            Ok(name) => name,
            Err(_) if !is_dir && !regular => continue,
            Err(_) => return Err("pipeline file names must be UTF-8".into()),
        };
        let path = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        let decision = if reserved(name_str) {
            Decision::Ignore("reserved")
        } else if kind == FileType::Symlink {
            Decision::Ignore("symlink")
        } else if !regular && !is_dir {
            Decision::Ignore("non_regular")
        } else {
            matchers.decide(&path, is_dir)
        };
        let mut opened = None;
        let mut size = regular.then_some(observed.st_size as u64);
        let mut likely_secret = false;
        let (action, reason) = match decision {
            Decision::Ignore(reason) if is_dir => (Action::Prune, reason),
            Decision::Ignore(reason) => (Action::Exclude, reason),
            Decision::Track(_) if is_dir => {
                let child = openat(dir, name, DIRECTORY, Mode::empty())?;
                verify_open(&child, &observed, &path)?;
                let relative = Path::new(".");
                if !marked_at(&child, relative)? && !legacy_at(&child, relative)? {
                    walk(&child, &path, depth + 1, filter, matchers, report)?;
                    continue;
                }
                (Action::Prune, "nested_pipeline")
            }
            Decision::Track(reason) => {
                likely_secret = is_likely_secret(&path);
                if likely_secret && !filter.allow_secrets {
                    (Action::Refuse, reason)
                } else {
                    let child = openat(dir, name, REGULAR, Mode::empty())?;
                    let current = verify_open(&child, &observed, &path)?;
                    size = Some(current.st_size as u64);
                    opened = Some((File::from(child), current.st_mode & 0o111 != 0));
                    (Action::Include, reason)
                }
            }
        };
        report(
            Entry {
                path,
                action,
                reason,
                size,
                likely_secret,
            },
            opened,
        )?;
    }
    Ok(())
}

pub(crate) fn is_likely_secret(rel_path: &str) -> bool {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let lower = name.to_ascii_lowercase();
    if lower == ".env"
        || (lower.starts_with(".env.")
            && !matches!(
                lower.as_str(),
                ".env.example" | ".env.sample" | ".env.template"
            ))
    {
        return true;
    }
    if matches!(
        lower.as_str(),
        ".npmrc" | ".pypirc" | ".netrc" | "credentials.json"
    ) {
        return true;
    }
    if (lower.contains("service-account") || lower.contains("service_account"))
        && lower.ends_with(".json")
    {
        return true;
    }
    if !lower.ends_with(".pub")
        && (matches!(
            lower.as_str(),
            "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
        ) || lower.starts_with("id_rsa.")
            || lower.starts_with("id_ed25519.")
            || lower.starts_with("id_ecdsa.")
            || lower.starts_with("id_dsa."))
    {
        return true;
    }
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some("pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx")
    )
}

fn git_metadata(dir: &OwnedFd, name: &str) -> Result<Option<String>> {
    let fd = match openat(dir, name, REGULAR, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if FileType::from_raw_mode(fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(format!("git metadata {name:?} must be a regular file").into());
    }
    let mut text = String::new();
    File::from(fd)
        .take(MAX_IGNORE_FILE + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_IGNORE_FILE {
        return Err(format!("git metadata {name:?} exceeds 1 MiB").into());
    }
    text.truncate(text.trim_end_matches(['\r', '\n']).len());
    Ok(Some(text))
}

fn load_git_exclude(root: &OwnedFd) -> Result<Option<Gitignore>> {
    let git_dir = if kind_at(root, Path::new(".git"))? == Some(FileType::RegularFile) {
        let text = git_metadata(root, ".git")?.ok_or("missing .git file")?;
        let target = text
            .strip_prefix("gitdir: ")
            .filter(|path| !path.is_empty())
            .ok_or("invalid .git file: expected 'gitdir: <path>'")?;
        let dir = openat(root, target, DIRECTORY, Mode::empty())?;
        match git_metadata(&dir, "commondir")? {
            Some(common) if !common.is_empty() => {
                openat(&dir, common.as_str(), DIRECTORY, Mode::empty())?
            }
            Some(_) => return Err("invalid git commondir file".into()),
            None => dir,
        }
    } else {
        match openat(root, ".git", DIRECTORY, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    };
    let info_dir = match openat(&git_dir, "info", DIRECTORY, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    load_ignore_file(&info_dir, "exclude", "")
}

fn ignore_too_large(name: &str) -> Box<dyn std::error::Error> {
    crate::AppError::error(
        crate::ErrorReason::SizeLimit,
        format!("ignore file {name:?} exceeds 1 MiB"),
        None,
    )
    .into()
}

fn load_ignore_file(dir: &OwnedFd, name: &str, anchor: &str) -> Result<Option<Gitignore>> {
    let fd = match openat(dir, name, REGULAR, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT | Errno::LOOP | Errno::ISDIR) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    if stat.st_size as u64 > MAX_IGNORE_FILE {
        return Err(ignore_too_large(name));
    }
    let mut bytes = Vec::new();
    File::from(fd)
        .take(MAX_IGNORE_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_IGNORE_FILE {
        return Err(ignore_too_large(name));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        crate::AppError::error(
            crate::ErrorReason::InvalidConfig,
            "stream did not contain valid UTF-8",
            None,
        )
    })?;
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    build_patterns(anchor, &lines, true)
}

fn build_patterns(
    anchor: &str,
    patterns: &[String],
    from_config: bool,
) -> Result<Option<Gitignore>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GitignoreBuilder::new(anchor);
    for line in patterns {
        builder.add_line(None, line).map_err(|_| {
            if from_config {
                crate::AppError::error(
                    crate::ErrorReason::InvalidConfig,
                    "invalid capture pattern in ignore rules or onedp.json",
                    None,
                )
                .into()
            } else {
                Box::<dyn std::error::Error>::from(
                    "invalid capture pattern in ignore rules or onedp.json",
                )
            }
        })?;
    }
    Ok(Some(builder.build().map_err(|_| {
        if from_config {
            Box::<dyn std::error::Error>::from(crate::AppError::error(
                crate::ErrorReason::InvalidConfig,
                "could not compile capture patterns",
                None,
            ))
        } else {
            "could not compile capture patterns".into()
        }
    })?))
}

fn verify_open(fd: impl AsFd, observed: &Stat, path: &str) -> Result<Stat> {
    let current = fstat(fd)?;
    if observed.st_dev != current.st_dev
        || observed.st_ino != current.st_ino
        || FileType::from_raw_mode(observed.st_mode) != FileType::from_raw_mode(current.st_mode)
    {
        return Err(format!("file changed during traversal: {path:?}").into());
    }
    Ok(current)
}

fn kind_at(dir: impl AsFd, path: &Path) -> Result<Option<FileType>> {
    match statat(dir, path, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(FileType::from_raw_mode(stat.st_mode))),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn marked_at(dir: impl AsFd, path: &Path) -> Result<bool> {
    Ok(kind_at(dir, &path.join(STATE))?.is_some())
}

fn legacy_at(dir: impl AsFd, path: &Path) -> Result<bool> {
    Ok(
        kind_at(&dir, &path.join("catalog.sqlite3"))? == Some(FileType::RegularFile)
            && kind_at(&dir, &path.join("objects"))? == Some(FileType::Directory),
    )
}

/// Open a pipeline-relative regular file without following symlinks in any component.
/// Returns None when the path is missing, not a regular file, or inside a nested pipeline.
pub(crate) fn open_working_file(root: &Path, path: &str) -> Result<Option<File>> {
    if !valid_path(path) {
        return Err("invalid logical path".into());
    }
    let mut dir = directory(root)?;
    let mut parts = path.split('/').peekable();
    while let Some(name) = parts.next() {
        let last = parts.peek().is_none();
        if last {
            let observed = match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(Errno::NOENT) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            if FileType::from_raw_mode(observed.st_mode) != FileType::RegularFile {
                return Ok(None);
            }
            let fd = match openat(&dir, name, REGULAR, Mode::empty()) {
                Ok(fd) => fd,
                Err(Errno::NOENT) | Err(Errno::LOOP) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            return Ok(Some(File::from(fd)));
        }
        let observed = match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if FileType::from_raw_mode(observed.st_mode) != FileType::Directory {
            return Ok(None);
        }
        let child = match openat(&dir, name, DIRECTORY, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) | Err(Errno::LOOP) | Err(Errno::NOTDIR) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if marked_at(&child, Path::new("."))? || legacy_at(&child, Path::new("."))? {
            return Ok(None);
        }
        dir = child;
    }
    Ok(None)
}
